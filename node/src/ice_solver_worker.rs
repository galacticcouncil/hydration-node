//! Node-side ICE solver worker.
//!
//! On each new best block it asks the runtime for a side-effect-free
//! `SolverInput` (valid intents + SCALE-encoded simulator snapshot + ED map +
//! fee + active `SolverMode`), runs the solver generation the chain selected
//! natively, dry-runs the resulting `submit_solution`, and submits it as a bare
//! unsigned extrinsic into the local pool. Mirrors the PEPL
//! `liquidation_worker`, but the solve is stateless per block, so it uses
//! `spawn_blocking` + an `AtomicBool` busy-guard (overlapping solves are dropped)
//! instead of a persistent thread pool.

use crate::ice_dry_run::{select_solution, Holds, SEARCH_BUDGET};
use amm_simulator::HydrationSimulator;
use codec::{Decode, Encode};
use cumulus_primitives_core::BlockT;
use frame_support::__private::sp_tracing::tracing;
use futures::StreamExt;
use hydradx_runtime::{
	HydraUncheckedExtrinsic, HydrationSimulators, OriginCaller, RuntimeCall, RuntimeEvent, SimulatorPriceDenom,
	SmartRouteFinder, LRNA,
};
use hydradx_traits::amm::{SimulatorConfig, SimulatorSet};
use ice_solver::common::split::Tolerance;
use ice_solver::{passthrough, v4, IceSolver, SolverOptions, SplitConfig};
use ice_support::IntentId;
use pallet_ice_runtime_api::{IceSolverApi, Solution, SolverInput, SolverMode};
use pallet_omnipool::types::Tradability;
use pepl_worker::DryRun;
use primitives::{AssetId, Balance};
use sc_client_api::{Backend, BlockchainEvents, StorageKey, StorageProvider};
use sc_network_sync::SyncingService;
use sc_service::SpawnTaskHandle;
use sc_transaction_pool_api::TransactionPool;
use sp_api::{ApiExt, Core, ProvideRuntimeApi};
use sp_blockchain::HeaderBackend;
use sp_consensus::SyncOracle;
use sp_runtime::traits::{Header as HeaderT, One};
use sp_runtime::transaction_validity::TransactionSource;
use sp_runtime::TransactionOutcome;
use std::cell::{LazyCell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use xcm_runtime_apis::dry_run::DryRunApi;

const LOG_TARGET: &str = "ice-solver-worker";

/// CLI configuration for the ICE solver worker (tri-state, like PEPL).
#[derive(Clone, Debug, clap::Parser)]
pub struct IceSolverWorkerConfig {
	/// Enable/disable the ICE solver worker. Defaults to enabled on validators.
	#[clap(long)]
	pub ice_solver_worker: Option<bool>,

	/// Allow one AMM transfer to be split across several routes. Default on;
	/// `--ice-solver-split=false` falls back to single-route trades.
	#[clap(long, default_value_t = true, action = clap::ArgAction::Set)]
	pub ice_solver_split: bool,

	/// Haircut on simulated AMM outputs, `key=ppm[+units],...` over a flat 1 bps
	/// per route; keys `route`, `omnipool`, `stableswap`, `xyk`, `lbp`, `aave`,
	/// `hsm`, `uniswapv3`. E.g. `route=0,omnipool=100,stableswap=0+2`.
	#[clap(long, value_parser = Tolerance::parse)]
	pub ice_solver_tolerance: Option<Tolerance>,

	/// Dry-run every solution and submit only one that executes. Default on.
	#[clap(long, default_value_t = true, action = clap::ArgAction::Set)]
	pub ice_solver_dry_run: bool,
}

impl IceSolverWorkerConfig {
	pub fn solver_options(&self) -> SolverOptions {
		let split = if self.ice_solver_split {
			SplitConfig::default()
		} else {
			SplitConfig::disabled()
		};
		SolverOptions {
			split,
			tolerance: self.ice_solver_tolerance.unwrap_or_default(),
			..SolverOptions::default()
		}
	}
}

thread_local! {
	/// Per-solve ED map seeded from the shipped `SolverInput`. Blocking-pool
	/// threads are reused, so it is cleared and re-seeded on every solve.
	static ED_TL: RefCell<BTreeMap<AssetId, Balance>> = const { RefCell::new(BTreeMap::new()) };
}

/// Node-side simulator config: reuses the runtime's simulators/route discovery
/// and overrides only `existential_deposit` to read the per-solve thread-local.
/// The simulators' `DataProvider`s are never invoked node-side — the node decodes
/// the shipped snapshot instead of calling `initial_state`.
pub struct NodeSimulatorConfig;
impl SimulatorConfig for NodeSimulatorConfig {
	type Simulators = HydrationSimulators;
	type RouteDiscovery = SmartRouteFinder<HydrationSimulators>;
	type PriceDenominator = SimulatorPriceDenom;

	fn existential_deposit(asset_id: AssetId) -> Balance {
		// Fallback 0 matches the runtime's `AssetRegistry::existential_deposit(..).unwrap_or(0)`.
		ED_TL.with(|m| m.borrow().get(&asset_id).copied().unwrap_or(0))
	}
}

/// Per-stage wall-clock timings (milliseconds) for a single solved block.
#[derive(Clone, Copy, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct StageTimings {
	pub intents: u32,
	pub state_query_ms: u128,
	pub decode_ms: u128,
	pub solve_ms: u128,
	pub dry_run_ms: u128,
	pub submit_ms: u128,
	pub total_ms: u128,
}

/// Shared state surfaced over the status RPC.
#[derive(Default)]
pub struct IceSolverTaskData {
	pub running: Arc<AtomicBool>,
	pub last_solved_block: Arc<Mutex<Option<u32>>>,
	pub last_timings: Arc<Mutex<Option<StageTimings>>>,
}
impl IceSolverTaskData {
	pub fn new() -> Self {
		Self::default()
	}
}

/// Clears the busy flag on drop so a panicking or early-returning solve never
/// wedges the worker.
struct BusyGuard(Arc<AtomicBool>);
impl Drop for BusyGuard {
	fn drop(&mut self) {
		self.0.store(false, Ordering::SeqCst);
	}
}

type SimulatorsState = <HydrationSimulators as SimulatorSet>::State;

/// Static dispatch over the solver generation the chain selected — keeps the
/// mode match to one line per generation.
fn solve<S: IceSolver<HydrationSimulator<NodeSimulatorConfig>>>(
	input: SolverInput,
	state: SimulatorsState,
	options: &SolverOptions,
) -> Option<Solution> {
	let min_outs = input.min_amount_out.into_iter().collect();
	S::solve_with_options(input.intents, min_outs, state, input.fee, options).ok()
}

/// A decoded `SolverInput`, solvable several times over different subsets of its intents.
/// The solves must stay on the thread that built it: the EDs live in `ED_TL`.
struct Prepared {
	input: SolverInput,
	state: SimulatorsState,
}

impl Prepared {
	/// `None` when the chain disabled solving or the snapshot fails to decode.
	fn new(
		mut input: SolverInput,
		hub_sells_allowed: bool,
		read_storage: impl Fn(&[u8]) -> Option<Vec<u8>>,
	) -> Option<Self> {
		// Before the decode: nothing this block produces can be accepted, so the
		// snapshot decode and the solve are both pure waste.
		if matches!(input.mode, SolverMode::Disabled) {
			tracing::debug!(target: LOG_TARGET, "solver disabled on chain, skipping solve");
			return None;
		}

		let encoded = std::mem::take(&mut input.state);
		let mut state: SimulatorsState = match Decode::decode(&mut &encoded[..]) {
			Ok(state) => state,
			Err(e) => {
				// Distinct from a clean empty solution: a decode failure means the node's
				// snapshot type drifted from the runtime's (binary lags a runtime upgrade).
				tracing::error!(target: LOG_TARGET, "failed to decode shipped snapshot: {e:?}");
				return None;
			}
		};
		let omnipool = Arc::make_mut(&mut state.0);
		omnipool.hub_sells_disabled = !hub_sells_allowed;
		omnipool.fill_slip_fee_levels::<hydradx_runtime::Runtime>(&read_storage);
		omnipool.fill_protocol_fee_consumed::<hydradx_runtime::Runtime>(&read_storage);
		Arc::make_mut(&mut state.1).fill_asset_tradability::<hydradx_runtime::Runtime>(&read_storage);
		// Reseed every solve — blocking-pool threads are reused.
		ED_TL.with(|m| {
			let mut m = m.borrow_mut();
			m.clear();
			m.extend(input.existential_deposits.iter().copied());
		});
		Some(Self { input, state })
	}

	/// `None` when the solve fails or resolves no intents.
	///
	/// `built_at` is the block the input state was read at; it is stamped into the
	/// solution so consecutive solutions never share an extrinsic hash.
	fn solve(&self, ids: &BTreeSet<IntentId>, built_at: u32, options: &SolverOptions) -> Option<Solution> {
		let mut input = self.input.clone();
		input.intents.retain(|intent| ids.contains(&intent.id));
		let state = self.state.clone();
		let mut solution = match input.mode {
			SolverMode::V4 => solve::<v4::Solver<HydrationSimulator<NodeSimulatorConfig>>>(input, state, options),
			SolverMode::Passthrough => {
				solve::<passthrough::Solver<HydrationSimulator<NodeSimulatorConfig>>>(input, state, options)
			}
			SolverMode::Disabled => None,
		}?;
		if solution.resolved_intents.is_empty() {
			return None;
		}
		solution.built_at = built_at;
		Some(solution)
	}
}

fn submit_call(solution: Solution) -> RuntimeCall {
	RuntimeCall::ICE(pallet_ice::Call::submit_solution { solution })
}

fn to_extrinsic(solution: Solution) -> Option<sp_runtime::OpaqueExtrinsic> {
	let xt = HydraUncheckedExtrinsic::new_bare(submit_call(solution));
	sp_runtime::OpaqueExtrinsic::decode(&mut &xt.encode()[..]).ok()
}

/// Unset reads as the pallet's default, `SELL`.
fn hub_sells_allowed(hub_asset_tradability: Option<&[u8]>) -> bool {
	hub_asset_tradability
		.is_none_or(|mut raw| Tradability::decode(&mut raw).is_ok_and(|t| t.contains(Tradability::SELL)))
}

/// The shipped snapshot does not carry `Omnipool::HubAssetTradability`, so while it
/// disallows selling H2O one H2O leg, even mid-route, would make the whole solution revert.
fn read_hub_sells_allowed<B, BE, C>(client: &C, hash: B::Hash, block_no: u32) -> bool
where
	B: BlockT,
	BE: Backend<B>,
	C: StorageProvider<B, BE>,
{
	let key = StorageKey(
		[
			sp_core::twox_128(b"Omnipool"),
			sp_core::twox_128(b"HubAssetTradability"),
		]
		.concat(),
	);
	match client.storage(hash, &key) {
		Ok(value) => hub_sells_allowed(value.as_ref().map(|v| &v.0[..])),
		Err(e) => {
			tracing::error!(target: LOG_TARGET, "reading Omnipool::HubAssetTradability failed at block {block_no}: {e:?}");
			false
		}
	}
}

pub struct IceSolverTask<B, C, P, BE>(PhantomData<(B, C, P, BE)>);

impl<B, C, P, BE> IceSolverTask<B, C, P, BE>
where
	B: BlockT,
	C: ProvideRuntimeApi<B> + BlockchainEvents<B> + HeaderBackend<B> + StorageProvider<B, BE> + Send + Sync + 'static,
	BE: Backend<B> + 'static,
	C::Api: Core<B> + IceSolverApi<B> + DryRunApi<B, RuntimeCall, RuntimeEvent, OriginCaller>,
	P: TransactionPool<Block = B> + 'static,
	<B as BlockT>::Extrinsic: frame_support::traits::IsType<hydradx_runtime::opaque::UncheckedExtrinsic>,
	<<B as BlockT>::Header as HeaderT>::Number: sp_runtime::traits::UniqueSaturatedInto<u32>,
{
	/// Runs one solve per new best block, dropping any solve that overlaps a
	/// still-running one.
	pub async fn run(
		client: Arc<C>,
		config: IceSolverWorkerConfig,
		transaction_pool: Arc<P>,
		sync_service: Arc<SyncingService<B>>,
		spawner: SpawnTaskHandle,
		task_data: Arc<IceSolverTaskData>,
	) {
		let options = config.solver_options();
		let dry_run_enabled = config.ice_solver_dry_run;
		let holds = Arc::new(Mutex::new(Holds::default()));
		tracing::info!(
			target: LOG_TARGET,
			"starting, route splitting enabled={}, tolerance={:?}, dry run enabled={dry_run_enabled}",
			options.split.max_legs > 1,
			options.tolerance,
		);

		let mut block_stream = client.import_notification_stream();
		while let Some(notification) = block_stream.next().await {
			if !notification.is_new_best {
				continue;
			}
			// Skip while catching up: solving historical blocks is wasted work and the
			// solutions are stale. The OCW this replaced was likewise skipped during
			// major sync.
			if sync_service.is_major_syncing() {
				continue;
			}
			let hash = notification.hash;
			let block_no: u32 =
				sp_runtime::traits::UniqueSaturatedInto::unique_saturated_into(*notification.header.number());

			// Busy-guard: skip if a previous solve is still running. The guard is
			// constructed here (right after the CAS) and moved into the task, so the
			// flag is cleared even if the task is dropped before its first poll.
			if task_data
				.running
				.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
				.is_err()
			{
				tracing::debug!(target: LOG_TARGET, "previous solve still running, skipping block {block_no}");
				continue;
			}
			let guard = BusyGuard(task_data.running.clone());

			let client = client.clone();
			let transaction_pool = transaction_pool.clone();
			let task_data = task_data.clone();
			let holds = holds.clone();
			spawner.spawn_blocking("ice-solver-worker-solve", Some(LOG_TARGET), async move {
				let _guard = guard;
				let total = Instant::now();

				let t_state = Instant::now();
				let (input, hub_sells_allowed) = {
					// Drop the ApiRef before the submit await (it is not Send).
					let api = client.runtime_api();
					// Skip blocks whose runtime predates IceSolverApi (e.g. before the
					// upgrade enacts, or while syncing historical blocks) — avoids an
					// error log every such block.
					if !matches!(api.has_api::<dyn IceSolverApi<B>>(hash), Ok(true)) {
						tracing::debug!(target: LOG_TARGET, "IceSolverApi unavailable at block {block_no}, skipping");
						return;
					}
					match api.solver_input(hash) {
						Ok(Some(mut input)) => {
							let hub_sells_allowed = read_hub_sells_allowed(&*client, hash, block_no);
							if !hub_sells_allowed {
								let before = input.intents.len();
								input.intents.retain(|intent| intent.data.asset_in() != LRNA::get());
								let dropped = before - input.intents.len();
								if dropped > 0 {
									tracing::info!(target: LOG_TARGET, "held back {dropped} intent(s) selling H2O at block {block_no}: hub asset selling is off");
								}
							}
							(input, hub_sells_allowed)
						}
						Ok(None) => return, // idle block, no valid intents
						Err(e) => {
							tracing::error!(target: LOG_TARGET, "solver_input failed at block {block_no}: {e:?}");
							return;
						}
					}
				};
				let state_query_ms = t_state.elapsed().as_millis();
				let intents = input.intents.len() as u32;

				// A failed read counts as unset, so the solve still runs: full slip fee, no
				// stableswap restriction.
				let read_storage = |key: &[u8]| {
					client
						.storage(hash, &StorageKey(key.to_vec()))
						.inspect_err(|e| tracing::error!(target: LOG_TARGET, "storage read failed at block {block_no}, key 0x{}: {e:?}", hex::encode(key)))
						.ok()
						.flatten()
						.map(|data| data.0)
				};
				let t_decode = Instant::now();
				let Some(prepared) = Prepared::new(input, hub_sells_allowed, read_storage) else {
					return;
				};
				let decode_ms = t_decode.elapsed().as_millis();

				let mut solve_time = Duration::ZERO;
				let mut dry_run_time = Duration::ZERO;
				let ids: Vec<IntentId> = prepared.input.intents.iter().map(|intent| intent.id).collect();
				let next_header = <B::Header as HeaderT>::new(
					*notification.header.number() + One::one(),
					Default::default(),
					Default::default(),
					hash,
					Default::default(),
				);
				// Dropped before the submit await: neither the `ApiRef` nor the lock guard is `Send`.
				let solution = {
					// The solution executes in the next block, and dynamic fees depend on the block number.
					let next_block = LazyCell::new(|| {
						let api = client.runtime_api();
						if let Err(e) = api.initialize_block(hash, &next_header) {
							tracing::warn!(target: LOG_TARGET, "next block not initialized, dry run uses the state of block {block_no}: {e:?}");
						}
						api
					});
					select_solution(
						block_no,
						&ids,
						&mut holds.lock().unwrap_or_else(PoisonError::into_inner),
						SEARCH_BUDGET,
						|ids| {
							let t = Instant::now();
							let solution = prepared.solve(ids, block_no, &options);
							solve_time += t.elapsed();
							solution
						},
						|solution| {
							if !dry_run_enabled {
								return DryRun::WouldSucceed;
							}
							let t = Instant::now();
							// Rolled back, or the next dry run would start from the state this one left.
							let result = next_block.execute_in_transaction(|api| {
								TransactionOutcome::Rollback(pepl_worker::dry_run_liquidation(
									api,
									hash,
									submit_call(solution.clone()),
								))
							});
							dry_run_time += t.elapsed();
							result
						},
					)
				};
				let solve_ms = solve_time.as_millis();
				let dry_run_ms = dry_run_time.as_millis();
				let Some(opaque_tx) = solution.and_then(to_extrinsic) else {
					tracing::debug!(target: LOG_TARGET, "no solution for block {block_no}: solve_ms={solve_ms} dry_run_ms={dry_run_ms}");
					return;
				};

				let t_submit = Instant::now();
				let submit_result = transaction_pool
					.submit_one(hash, TransactionSource::Local, opaque_tx.into())
					.await;
				let submit_ms = t_submit.elapsed().as_millis();
				let total_ms = total.elapsed().as_millis();

				match submit_result {
					Ok(_) => tracing::info!(
						target: LOG_TARGET,
						"submitted solution: block={block_no} intents={intents} state_query_ms={state_query_ms} decode_ms={decode_ms} solve_ms={solve_ms} dry_run_ms={dry_run_ms} submit_ms={submit_ms} total_ms={total_ms}"
					),
					Err(e) => tracing::error!(target: LOG_TARGET, "submit_one failed at block {block_no}: {e:?}"),
				}

				let timings = StageTimings {
					intents,
					state_query_ms,
					decode_ms,
					solve_ms,
					dry_run_ms,
					submit_ms,
					total_ms,
				};
				if let Ok(mut slot) = task_data.last_solved_block.lock() {
					*slot = Some(block_no);
				}
				if let Ok(mut slot) = task_data.last_timings.lock() {
					*slot = Some(timings);
				}
			});
		}
	}
}

pub mod rpc {
	use super::{IceSolverTaskData, StageTimings};
	use jsonrpsee::{
		core::{async_trait, RpcResult},
		proc_macros::rpc,
	};
	use std::sync::atomic::Ordering;
	use std::sync::Arc;

	#[rpc(client, server)]
	pub trait IceSolverWorkerApi {
		#[method(name = "ice_solver_isRunning")]
		async fn is_running(&self) -> RpcResult<bool>;

		#[method(name = "ice_solver_lastSolvedBlock")]
		async fn last_solved_block(&self) -> RpcResult<Option<u32>>;

		#[method(name = "ice_solver_lastSolveTimings")]
		async fn last_solve_timings(&self) -> RpcResult<Option<StageTimings>>;
	}

	pub struct IceSolverWorker {
		pub task_data: Arc<IceSolverTaskData>,
	}

	impl IceSolverWorker {
		pub fn new(task_data: Arc<IceSolverTaskData>) -> Self {
			Self { task_data }
		}
	}

	#[async_trait]
	impl IceSolverWorkerApiServer for IceSolverWorker {
		async fn is_running(&self) -> RpcResult<bool> {
			Ok(self.task_data.running.load(Ordering::SeqCst))
		}

		async fn last_solved_block(&self) -> RpcResult<Option<u32>> {
			Ok(self.task_data.last_solved_block.lock().ok().and_then(|b| *b))
		}

		async fn last_solve_timings(&self) -> RpcResult<Option<StageTimings>> {
			Ok(self.task_data.last_timings.lock().ok().and_then(|t| *t))
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use clap::Parser;
	use ice_solver::common::split::HopTolerance;
	use sp_runtime::Permill;

	fn input_with(mode: SolverMode, state: Vec<u8>) -> SolverInput {
		SolverInput {
			intents: Vec::new(),
			state,
			existential_deposits: Vec::new(),
			min_amount_out: Vec::new(),
			fee: Permill::zero(),
			mode,
		}
	}

	fn build_extrinsic(
		input: SolverInput,
		built_at: u32,
		read_storage: impl Fn(&[u8]) -> Option<Vec<u8>>,
	) -> Option<sp_runtime::OpaqueExtrinsic> {
		let ids = input.intents.iter().map(|intent| intent.id).collect();
		let prepared = Prepared::new(input, true, read_storage)?;
		to_extrinsic(prepared.solve(&ids, built_at, &SolverOptions::default())?)
	}

	#[test]
	fn build_extrinsic_should_return_none_when_state_cannot_be_decoded() {
		let input = input_with(SolverMode::V4, vec![0xff, 0xff, 0xff]);
		assert!(build_extrinsic(input, 1, |_| None).is_none());
	}

	#[test]
	fn build_extrinsic_should_return_none_when_mode_is_disabled() {
		// Same undecodable state as the test above: reaching the decode at all
		// would have to log an error, so `None` here proves the mode check runs first.
		let input = input_with(SolverMode::Disabled, vec![0xff, 0xff, 0xff]);
		assert!(build_extrinsic(input, 1, |_| None).is_none());
	}

	fn snapshot_with_assets(assets: &[AssetId]) -> amm_simulator::omnipool::OmnipoolSnapshot {
		amm_simulator::omnipool::OmnipoolSnapshot {
			assets: assets.iter().map(|id| (*id, Default::default())).collect(),
			..Default::default()
		}
	}

	fn level_key(asset_id: AssetId) -> Vec<u8> {
		pallet_omnipool::SlipFeeLevel::<hydradx_runtime::Runtime>::hashed_key_for(asset_id)
	}

	fn levels(level_in: u8, level_out: u8) -> pallet_omnipool::types::SlipFeeLevels {
		pallet_omnipool::types::SlipFeeLevels { level_in, level_out }
	}

	#[test]
	fn fill_slip_fee_levels_should_read_both_levels_when_storage_has_a_value() {
		let mut snapshot = snapshot_with_assets(&[5, 15]);
		let key = level_key(15);
		snapshot.fill_slip_fee_levels::<hydradx_runtime::Runtime>(|k| (k == key).then(|| vec![200, 10]));
		assert_eq!(snapshot.slip_fee_levels, BTreeMap::from([(15, levels(200, 10))]));
	}

	#[test]
	fn fill_slip_fee_levels_should_skip_asset_when_storage_has_no_value() {
		let mut snapshot = snapshot_with_assets(&[5, 15]);
		snapshot.fill_slip_fee_levels::<hydradx_runtime::Runtime>(|_| None);
		assert!(snapshot.slip_fee_levels.is_empty());
	}

	#[test]
	fn fill_slip_fee_levels_should_read_both_levels_when_values_are_above_full() {
		let mut snapshot = snapshot_with_assets(&[5, 15]);
		let key = level_key(15);
		snapshot.fill_slip_fee_levels::<hydradx_runtime::Runtime>(|k| (k == key).then(|| vec![255, 101]));
		assert_eq!(snapshot.slip_fee_levels, BTreeMap::from([(15, levels(255, 101))]));
	}

	// A runtime that predates per-direction levels stores one byte; the asset then prices at the default.
	#[test]
	fn fill_slip_fee_levels_should_skip_asset_when_value_is_a_single_byte() {
		let mut snapshot = snapshot_with_assets(&[5, 15]);
		let key = level_key(15);
		snapshot.fill_slip_fee_levels::<hydradx_runtime::Runtime>(|k| (k == key).then(|| vec![50]));
		assert!(snapshot.slip_fee_levels.is_empty());
	}

	const APYUSD_SELLERS: [u128; 4] = [
		33144046370632449282816344080435,
		33144089314652652878652506128445,
		33144115877964119020406833168453,
		33144129048939387649026686992456,
	];

	/// `IceSolverApi_solver_input` at mainnet block 17915657, where
	/// `Stableswap::AssetTradability(146, 46)` was `BUY | REMOVE_LIQUIDITY`.
	fn apyusd_sell_disabled_input() -> SolverInput {
		let fixture = include_str!("../../ice/solver-bench/tests/fixtures/mainnet_17915657_apyusd_sell_disabled.hex");
		let bytes = hex::decode(fixture.trim()).expect("fixture is hex");
		Option::<SolverInput>::decode(&mut &bytes[..])
			.expect("fixture decodes")
			.expect("fixture holds an input")
	}

	fn apyusd_tradability(key: &[u8]) -> Option<Vec<u8>> {
		let apyusd_in_pool_146 = hex::decode(
			"58972220a05bbe4c157921de509b5316ac9cb06b4d9903a0e21485d4124268386d0f8cdefa33f6dc9c046e4d1c1dec65920000002da4f3c07ffd328074ef96b9354ff00e2e000000",
		)
		.expect("key is hex");
		(key == apyusd_in_pool_146).then(|| vec![0x0a])
	}

	fn resolved_ids(extrinsic: sp_runtime::OpaqueExtrinsic) -> Vec<u128> {
		let extrinsic = HydraUncheckedExtrinsic::decode(&mut &extrinsic.encode()[..]).expect("built extrinsic decodes");
		let RuntimeCall::ICE(pallet_ice::Call::submit_solution { solution }) = extrinsic.0.function else {
			panic!("expected submit_solution");
		};
		let mut ids: Vec<u128> = solution.resolved_intents.iter().map(|r| r.id).collect();
		ids.sort_unstable();
		ids
	}

	#[test]
	fn build_extrinsic_should_leave_out_apyusd_sellers_when_storage_disables_the_sell() {
		let extrinsic =
			build_extrinsic(apyusd_sell_disabled_input(), 17_915_657, apyusd_tradability).expect("a solution is built");

		assert_eq!(
			resolved_ids(extrinsic),
			vec![
				33141371998570131019442159631737,
				33142603208056586689755217936140,
				33143229438124400981613477904240,
				33143229880846258750642716688241,
				33143251906258682759847346192243,
				33143961478716222071459807248380,
				33144135357725860857693339664458,
				33144162142398255883962286096465,
				33144164688048938055880409104466,
			]
		);
	}

	#[test]
	fn build_extrinsic_should_still_solve_when_tradability_cannot_be_read() {
		let extrinsic =
			build_extrinsic(apyusd_sell_disabled_input(), 17_915_657, |_| None).expect("a solution is built");

		let resolved = resolved_ids(extrinsic);
		assert!(APYUSD_SELLERS.iter().all(|id| resolved.contains(id)));
	}

	#[test]
	fn prepared_solve_should_resolve_only_the_requested_intent() {
		let prepared = Prepared::new(apyusd_sell_disabled_input(), true, |_| None).expect("fixture prepares");
		let all: BTreeSet<IntentId> = prepared.input.intents.iter().map(|intent| intent.id).collect();
		let solve = |ids: &BTreeSet<IntentId>| {
			let solution = prepared
				.solve(ids, 1, &SolverOptions::default())
				.expect("a solution is built");
			solution.resolved_intents.iter().map(|r| r.id).collect::<BTreeSet<_>>()
		};
		let one = BTreeSet::from([APYUSD_SELLERS[0]]);
		assert_eq!(solve(&one), one);
		assert_eq!(solve(&all).len(), 13);
	}

	#[test]
	fn dry_run_should_be_on_when_the_flag_is_absent() {
		let config = IceSolverWorkerConfig::try_parse_from(["hydradx"]).expect("flags should parse");
		assert!(config.ice_solver_dry_run);
	}

	#[test]
	fn dry_run_should_be_off_when_the_flag_is_false() {
		let config = IceSolverWorkerConfig::try_parse_from(["hydradx", "--ice-solver-dry-run=false"])
			.expect("flags should parse");
		assert!(!config.ice_solver_dry_run);
	}

	#[test]
	fn solver_options_should_split_when_the_flag_is_absent() {
		let config = IceSolverWorkerConfig::try_parse_from(["hydradx"]).expect("flags should parse");
		assert_eq!(config.solver_options().split, SplitConfig::default());
	}

	#[test]
	fn solver_options_should_not_split_when_the_flag_is_false() {
		let config =
			IceSolverWorkerConfig::try_parse_from(["hydradx", "--ice-solver-split=false"]).expect("flags should parse");
		assert_eq!(config.solver_options().split, SplitConfig::disabled());
	}

	#[test]
	fn solver_options_should_keep_the_default_tolerance_when_the_flag_is_absent() {
		let config = IceSolverWorkerConfig::try_parse_from(["hydradx"]).expect("flags should parse");
		assert_eq!(config.solver_options().tolerance, Tolerance::default());
	}

	#[test]
	fn solver_options_should_set_venue_tolerances_when_the_flag_is_given() {
		let config = IceSolverWorkerConfig::try_parse_from([
			"hydradx",
			"--ice-solver-tolerance",
			"route=0,omnipool=100,stableswap=0+2",
		])
		.expect("flags should parse");
		let t = config.solver_options().tolerance;
		assert_eq!(t.route_ppm, 0);
		assert_eq!(t.omnipool, HopTolerance { ppm: 100, units: 0 });
		assert_eq!(t.stableswap, HopTolerance { ppm: 0, units: 2 });
		assert_eq!(t.aave, Tolerance::default().aave);
	}

	#[test]
	fn ice_solver_tolerance_should_fail_when_the_venue_is_unknown() {
		assert!(IceSolverWorkerConfig::try_parse_from(["hydradx", "--ice-solver-tolerance", "curve=5"]).is_err());
	}

	#[test]
	fn hub_sells_allowed_should_be_true_when_hub_asset_tradability_is_unset() {
		assert!(hub_sells_allowed(None));
	}

	#[test]
	fn hub_sells_allowed_should_be_true_when_hub_asset_tradability_allows_sell() {
		assert!(hub_sells_allowed(Some(&Tradability::SELL.encode())));
	}

	#[test]
	fn hub_sells_allowed_should_be_false_when_hub_asset_tradability_lacks_sell() {
		assert!(!hub_sells_allowed(Some(&Tradability::BUY.encode())));
	}

	#[test]
	fn busy_guard_should_clear_flag_on_drop() {
		let flag = Arc::new(AtomicBool::new(false));
		assert_eq!(
			flag.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst),
			Ok(false)
		);
		{
			let _guard = BusyGuard(flag.clone());
			assert!(flag.load(Ordering::SeqCst));
		}
		assert!(!flag.load(Ordering::SeqCst));
	}

	#[test]
	fn busy_guard_should_reject_overlapping_acquire() {
		let flag = Arc::new(AtomicBool::new(false));
		let _guard = BusyGuard(flag.clone());
		// first acquire succeeds
		assert_eq!(
			flag.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst),
			Ok(false)
		);
		// overlapping acquire while still set fails
		assert_eq!(
			flag.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst),
			Err(true)
		);
	}
}
