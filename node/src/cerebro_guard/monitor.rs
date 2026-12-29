//! Record-only run of the guard on a node that does not author blocks. Each block that becomes
//! best is rebuilt on its parent, and the pool's ready transactions are built on the best block,
//! both through a guard session; what is built is thrown away.

use super::{CerebroGuard, LOG_TARGET};
use codec::{Compact, Decode, Encode};
use fp_rpc::EthereumRuntimeRPCApi;
use frame_support::traits::{GetCallMetadata, IsInherent, PalletInfoAccess};
use hydradx_runtime::opaque::Block;
use sc_basic_authorship::{GuardContext, GuardSession};
use sc_block_builder::{BlockBuilderApi, BlockBuilderBuilder};
use sc_client_api::BlockBackend;
use sc_transaction_pool_api::{InPoolTransaction, TransactionPool};
use sp_api::{CallApiAt, ProofRecorder, ProvideRuntimeApi};
use sp_blockchain::HeaderBackend;
use sp_core::H256;
use sp_runtime::traits::Header as _;
use sp_runtime::{Digest, DigestItem, OpaqueExtrinsic};
use sp_trie::proof_size_extension::ProofSizeExt;
use std::time::{Duration, Instant};

/// Far more than a proposal has, so that nothing is left unjudged for lack of time.
const SESSION_TIME: Duration = Duration::from_secs(60);

// ponytail: every arrival judges the ready set again, up to this many; remember judged hashes if
// pool floods ever matter here.
const MAX_READY: usize = 256;

fn decoded(xt: &OpaqueExtrinsic) -> Option<hydradx_runtime::HydraUncheckedExtrinsic> {
	Decode::decode(&mut &xt.encode()[..]).ok()
}

/// The chain's arguments of `set_validation_data` are not this node's when their SDKs differ, so
/// that inherent is told by its header when it does not decode.
fn is_inherent(xt: &OpaqueExtrinsic) -> bool {
	if let Some(ext) = decoded(xt) {
		return <hydradx_runtime::Runtime as IsInherent<_>>::is_inherent(&ext);
	}
	let bytes = xt.encode();
	let mut input = &bytes[..];
	let parachain_system = <hydradx_runtime::ParachainSystem as PalletInfoAccess>::index();
	Compact::<u32>::decode(&mut input).is_ok()
		&& matches!(input, [version, pallet, 0, ..]
			if version & 0b1100_0000 == 0 && usize::from(*pallet) == parachain_system)
}

fn inherent_count(body: &[OpaqueExtrinsic]) -> usize {
	body.iter().take_while(|xt| is_inherent(xt)).count()
}

fn call_name(xt: &OpaqueExtrinsic) -> String {
	decoded(xt).map_or_else(
		|| "undecodable".into(),
		|ext| {
			let call = ext.0.function.get_call_metadata();
			format!("{}.{}", call.pallet_name, call.function_name)
		},
	)
}

/// What the block's author handed to the proposer; the rest of a sealed header's digest was added
/// by the runtime and by sealing.
fn proposal_digest(sealed: &Digest) -> Digest {
	Digest {
		logs: sealed
			.logs
			.iter()
			.filter(|item| matches!(item, DigestItem::PreRuntime(..)))
			.cloned()
			.collect(),
	}
}

struct Build {
	source: &'static str,
	parent: H256,
	parent_number: u32,
	digest: Digest,
	inherents: Vec<OpaqueExtrinsic>,
	txs: Vec<(H256, OpaqueExtrinsic)>,
}

fn judge<C>(guard: &CerebroGuard<C>, build: Build)
where
	C: ProvideRuntimeApi<Block> + CallApiAt<Block>,
	C::Api: BlockBuilderApi<Block> + EthereumRuntimeRPCApi<Block>,
{
	let Build {
		source,
		parent,
		parent_number,
		digest,
		inherents,
		txs,
	} = build;
	if txs.is_empty() {
		return;
	}
	let number = parent_number.saturating_add(1);
	let builder = || {
		let recorder = ProofRecorder::<Block>::default();
		let mut bb = BlockBuilderBuilder::new(&*guard.client)
			.on_parent_block(parent)
			.with_parent_block_number(parent_number)
			.with_proof_recorder(recorder.clone())
			.with_extra_extensions(ProofSizeExt::new(recorder))
			.with_inherent_digests(digest.clone())
			.build()?;
		for xt in &inherents {
			bb.push(xt.clone())?;
		}
		Ok::<_, sp_blockchain::Error>(bb)
	};
	// The second block takes the same transactions without the guard, for the time they cost alone.
	let (mut bb, mut plain) = match (builder(), builder()) {
		(Ok(bb), Ok(plain)) => (bb, plain),
		(Err(e), _) | (_, Err(e)) => {
			log::warn!(target: LOG_TARGET, "monitor {source} #{number}: no block to build on {parent:?}: {e}");
			return;
		}
	};
	let mut session = guard.session(GuardContext {
		parent_hash: parent,
		parent_number,
		deadline: Instant::now() + SESSION_TIME,
	});
	session.monitor = Some(source);
	for (hash, xt) in txs {
		let call = call_name(&xt);
		let started = Instant::now();
		let outcome = session.apply(&mut bb, xt.clone(), &hash);
		let guarded = started.elapsed().as_micros();
		// Runs second, on storage the guarded run has just read: the guard's share is not understated.
		let started = Instant::now();
		let alone = plain.push(xt).map_or(0, |()| started.elapsed().as_micros());
		match outcome {
			Ok(outcome) => log::info!(
				target: LOG_TARGET,
				"monitor {source} #{number} {hash:?} {call}: {outcome:?} in {guarded} us, alone {alone} us",
			),
			Err(e) => log::warn!(target: LOG_TARGET, "monitor {source} #{number} {hash:?} {call}: not applied: {e}"),
		}
	}
}

/// Judge an imported block's transactions as its author's guard would have: on the block's
/// parent, after the block's own inherents, in the block's order.
pub fn replay<C, P>(guard: &CerebroGuard<C>, pool: &P, hash: H256)
where
	C: ProvideRuntimeApi<Block> + CallApiAt<Block> + HeaderBackend<Block> + BlockBackend<Block>,
	C::Api: BlockBuilderApi<Block> + EthereumRuntimeRPCApi<Block>,
	P: TransactionPool<Block = Block, Hash = H256>,
{
	let (Ok(Some(header)), Ok(Some(mut inherents))) = (guard.client.header(hash), guard.client.block_body(hash)) else {
		log::warn!(target: LOG_TARGET, "monitor block {hash:?}: header or body not found");
		return;
	};
	let txs = inherents
		.split_off(inherent_count(&inherents))
		.into_iter()
		.map(|xt| (pool.hash_of(&xt), xt))
		.collect();
	judge(
		guard,
		Build {
			source: "block",
			parent: *header.parent_hash(),
			parent_number: header.number().saturating_sub(1),
			digest: proposal_digest(header.digest()),
			inherents,
			txs,
		},
	);
}

/// Judge the pool's ready transactions on the best block. No inherent is applied, so the block's
/// time is still its parent's.
pub fn pending<C, P>(guard: &CerebroGuard<C>, pool: &P)
where
	C: ProvideRuntimeApi<Block> + CallApiAt<Block> + HeaderBackend<Block>,
	C::Api: BlockBuilderApi<Block> + EthereumRuntimeRPCApi<Block>,
	P: TransactionPool<Block = Block, Hash = H256>,
{
	let best = guard.client.info();
	let txs = pool
		.ready()
		.take(MAX_READY)
		.map(|tx| (*tx.hash(), (**tx.data()).clone()))
		.collect();
	judge(
		guard,
		Build {
			source: "pool",
			parent: best.best_hash,
			parent_number: best.best_number,
			digest: Digest::default(),
			inherents: vec![],
			txs,
		},
	);
}

#[cfg(test)]
mod tests {
	use super::*;
	use hydradx_runtime::RuntimeCall;

	fn bare(call: RuntimeCall) -> OpaqueExtrinsic {
		OpaqueExtrinsic::from_bytes(&hydradx_runtime::HydraUncheckedExtrinsic::new_bare(call).encode()).unwrap()
	}

	type TimestampCall =
		<hydradx_runtime::Timestamp as frame_support::dispatch::Callable<hydradx_runtime::Runtime>>::RuntimeCall;

	fn timestamp() -> OpaqueExtrinsic {
		bare(RuntimeCall::Timestamp(TimestampCall::set { now: 1 }))
	}

	fn unsigned_call() -> OpaqueExtrinsic {
		bare(RuntimeCall::Liquidation(pallet_liquidation::Call::liquidate {
			collateral_asset: 5,
			debt_asset: 10,
			user: Default::default(),
			debt_to_cover: 1,
			route: Default::default(),
		}))
	}

	#[test]
	fn inherent_count_should_stop_at_first_transaction_when_block_has_both() {
		let body = vec![timestamp(), unsigned_call(), timestamp()];

		assert_eq!(inherent_count(&body), 1);
	}

	#[test]
	fn inherent_count_should_be_zero_when_first_extrinsic_does_not_decode() {
		let body = vec![
			OpaqueExtrinsic::from_bytes(&vec![0xffu8, 0x00, 0x01].encode()).unwrap(),
			timestamp(),
		];

		assert_eq!(inherent_count(&body), 0);
	}

	#[test]
	fn inherent_count_should_count_validation_data_when_its_arguments_do_not_decode() {
		let parachain_system = <hydradx_runtime::ParachainSystem as PalletInfoAccess>::index() as u8;
		let validation_data =
			OpaqueExtrinsic::from_bytes(&vec![5u8, parachain_system, 0, 0xff, 0xff].encode()).unwrap();
		let body = vec![timestamp(), validation_data, unsigned_call()];

		assert_eq!(inherent_count(&body), 2);
	}

	#[test]
	fn call_name_should_be_pallet_and_function_when_extrinsic_decodes() {
		assert_eq!(call_name(&unsigned_call()), "Liquidation.liquidate");
	}

	#[test]
	fn call_name_should_be_undecodable_when_extrinsic_does_not_decode() {
		let garbage = OpaqueExtrinsic::from_bytes(&vec![0xffu8, 0x00, 0x01].encode()).unwrap();

		assert_eq!(call_name(&garbage), "undecodable");
	}

	#[test]
	fn proposal_digest_should_keep_only_pre_runtime_items_when_header_is_sealed() {
		let slot = DigestItem::PreRuntime(*b"aura", vec![7]);
		let sealed = Digest {
			logs: vec![
				slot.clone(),
				DigestItem::Consensus(*b"RPSR", vec![1]),
				DigestItem::Seal(*b"aura", vec![2]),
			],
		};

		assert_eq!(proposal_digest(&sealed), Digest { logs: vec![slot] });
	}
}
