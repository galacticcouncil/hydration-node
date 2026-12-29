//! `cerebroGuard_*` RPCs. All unsafe: release and drop change what this node authors, and a
//! public status/held endpoint would advertise which transactions it is excluding.

use super::{lock, shadow, GuardMode, Readiness, Shared};
use cerebro_core::lending::{Action, QuoteState};
use hydradx_runtime::opaque::Block;
use jsonrpsee::{
	core::{async_trait, RpcResult},
	proc_macros::rpc,
	types::ErrorObjectOwned,
	Extensions,
};
use sc_rpc_api::check_if_safe;
use sc_transaction_pool_api::{InPoolTransaction, TransactionPool, TxInvalidityReportMap};
use serde::Serialize;
use sp_blockchain::HeaderBackend;
use sp_core::{H160, H256};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

pub const DEFAULT_RELEASE_TTL: u32 = 10;
const HELD_NOTE: &str = "excluded from this node's proposals only";

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GuardStatus {
	pub mode: String,
	pub effective_mode: String,
	pub ready: bool,
	pub not_ready_reason: Option<String>,
	pub node_spec_version: u32,
	pub chain_spec_version: u32,
	pub counters: BTreeMap<String, u64>,
	pub stage_ms: BTreeMap<String, [f64; 3]>,
	pub stops: u64,
	pub budget_exhausted: u64,
	pub events_resync: u64,
	pub cache_refresh_failures: u64,
	pub held: u32,
	pub released: u32,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HeldTx {
	pub hash: H256,
	pub signer: Option<String>,
	pub first_seen_block: u32,
	pub first_seen_unix_ms: u64,
	pub net_usd: f64,
	pub pool_leak_usd: f64,
	pub assets: Vec<u32>,
	pub pools: Vec<String>,
	pub note: &'static str,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseResult {
	pub hash: H256,
	pub until_block: u32,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DropResult {
	pub removed: Vec<H256>,
	pub ban_seconds: u64,
}

/// What the RPC needs from the transaction pool and chain.
#[async_trait]
pub trait PoolControl: Send + Sync {
	fn best(&self) -> (H256, u32);
	/// Remove `hash` (and its dependents) from the pool; returns what was removed.
	async fn remove(&self, at: H256, hash: H256) -> Vec<H256>;
}

pub struct NodePool<C, P> {
	pub client: Arc<C>,
	pub pool: Arc<P>,
}

#[async_trait]
impl<C, P> PoolControl for NodePool<C, P>
where
	C: HeaderBackend<Block> + Send + Sync,
	P: TransactionPool<Block = Block, Hash = H256> + Send + Sync,
{
	fn best(&self) -> (H256, u32) {
		let info = self.client.info();
		(info.best_hash, info.best_number)
	}

	async fn remove(&self, at: H256, hash: H256) -> Vec<H256> {
		self.pool
			.report_invalid(Some(at), TxInvalidityReportMap::from_iter([(hash, None)]))
			.await
			.into_iter()
			.map(|tx| *tx.hash())
			.collect()
	}
}

#[rpc(server)]
pub trait CerebroGuardRpc {
	#[method(name = "cerebroGuard_status", with_extensions)]
	async fn status(&self) -> RpcResult<GuardStatus>;

	#[method(name = "cerebroGuard_held", with_extensions)]
	async fn held(&self) -> RpcResult<Vec<HeldTx>>;

	#[method(name = "cerebroGuard_release", with_extensions)]
	async fn release(&self, hash: H256, ttl_blocks: Option<u32>, reason: String) -> RpcResult<ReleaseResult>;

	#[method(name = "cerebroGuard_drop", with_extensions)]
	async fn drop_tx(&self, hash: H256, reason: String) -> RpcResult<DropResult>;

	/// What the lending rules watch and remember.
	#[method(name = "cerebroGuard_lending", with_extensions)]
	async fn lending(&self) -> RpcResult<serde_json::Value>;

	/// A price from outside the chain for a reserve the guard asked about. False when it didn't.
	#[method(name = "cerebroGuard_outsidePrice", with_extensions)]
	async fn outside_price(&self, reserve: H160, price: f64) -> RpcResult<bool>;

	/// Put an account under watch. Returns the last block of the watch.
	#[method(name = "cerebroGuard_watch", with_extensions)]
	async fn watch(&self, account: H256, blocks: Option<u32>) -> RpcResult<u32>;

	/// Ask for the health of these accounts by every witness; the answers go to the audit log at
	/// the next imported block. Returns how many are queued.
	#[method(name = "cerebroGuard_probe", with_extensions)]
	async fn probe(&self, users: Vec<H160>) -> RpcResult<usize>;
}

pub struct CerebroGuardRpcImpl {
	shared: Arc<Shared>,
	pool: Arc<dyn PoolControl>,
}

impl CerebroGuardRpcImpl {
	pub fn new(shared: Arc<Shared>, pool: Arc<dyn PoolControl>) -> Self {
		Self { shared, pool }
	}

	pub fn status(&self) -> GuardStatus {
		let state = lock(&self.shared.state).clone();
		let downgraded = self.shared.is_downgraded(&state);
		let stats = lock(&self.shared.stats);
		let (held, released) = {
			let book = lock(&self.shared.holds);
			(book.held_count() as u32, book.released_count() as u32)
		};
		let mode = self.shared.config.mode;
		let effective_mode = if mode == GuardMode::Off {
			"off"
		} else if downgraded || mode == GuardMode::Shadow {
			"shadow"
		} else {
			"hold"
		};
		GuardStatus {
			mode: mode.as_str().into(),
			effective_mode: effective_mode.into(),
			ready: state.readiness == Readiness::Ready,
			not_ready_reason: match state.readiness {
				Readiness::Ready => None,
				Readiness::NotReady(r) | Readiness::Unsupported(r) => Some(r),
			},
			node_spec_version: hydradx_runtime::VERSION.spec_version,
			chain_spec_version: state.chain_spec_version,
			counters: stats.counters.clone(),
			stage_ms: stats.stage_ms(),
			stops: stats.stops,
			budget_exhausted: stats.budget_exhausted,
			events_resync: stats.events_resync,
			cache_refresh_failures: stats.cache_refresh_failures,
			held,
			released,
		}
	}

	pub fn held(&self) -> Vec<HeldTx> {
		let book = lock(&self.shared.holds);
		let mut out: Vec<HeldTx> = book
			.held()
			.map(|(hash, h)| HeldTx {
				hash: *hash,
				signer: h.signer.map(|s| shadow::hex(&s)),
				first_seen_block: h.first_seen_block,
				first_seen_unix_ms: h.first_seen_unix_ms,
				net_usd: h.net_usd,
				pool_leak_usd: h.pool_leak_usd,
				assets: h.assets.clone(),
				pools: h.pools.clone(),
				note: HELD_NOTE,
			})
			.collect();
		out.sort_by_key(|h| (h.first_seen_block, h.hash));
		out
	}

	pub fn release(
		&self,
		hash: H256,
		ttl_blocks: Option<u32>,
		reason: String,
	) -> Result<ReleaseResult, ErrorObjectOwned> {
		let (_, best) = self.pool.best();
		let ttl = ttl_blocks.unwrap_or(DEFAULT_RELEASE_TTL);
		let until = lock(&self.shared.holds)
			.release(hash, best, ttl)
			.map_err(|_| unknown(hash))?;
		self.shared.audit(shadow::audit(
			"release",
			&hash,
			best,
			reason,
			serde_json::json!({ "ttlBlocks": ttl, "untilBlock": until }),
		));
		self.shared.update_gauges();
		Ok(ReleaseResult {
			hash,
			until_block: until,
		})
	}

	pub async fn drop_tx(&self, hash: H256, reason: String) -> Result<DropResult, ErrorObjectOwned> {
		if !lock(&self.shared.holds).forget(&hash) {
			return Err(unknown(hash));
		}
		let (best_hash, best) = self.pool.best();
		let removed = self.pool.remove(best_hash, hash).await;
		self.shared.audit(shadow::audit(
			"drop",
			&hash,
			best,
			reason,
			serde_json::json!({ "removed": removed, "banSeconds": self.shared.config.ban_seconds }),
		));
		self.shared.update_gauges();
		Ok(DropResult {
			removed,
			ban_seconds: self.shared.config.ban_seconds,
		})
	}
}

impl CerebroGuardRpcImpl {
	pub fn lending(&self) -> serde_json::Value {
		let cfg = &self.shared.config.lending;
		let caches = self.shared.caches.get();
		let market = caches.as_ref().and_then(|c| c.market.as_ref());
		let (_, best) = self.pool.best();
		let deferred = lock(&self.shared.deferrals).len();
		let automatic = lock(&self.shared.outside_auto).clone();
		let w = lock(&self.shared.watch);
		let since = best.saturating_sub(cfg.screen.history_window);
		let feed = (cfg.screen.ceilings.outside != Action::Off).then_some(self.shared.config.outside.feed.as_str());
		let (now, windows) = (Instant::now(), &cfg.screen.windows);
		let quote = |reserve: &[u8; 20]| {
			let state = w.quotes.state(reserve, now, windows);
			let source = if w.outside.contains_key(reserve) {
				Some("manual")
			} else {
				feed.filter(|_| state == QuoteState::Fresh)
			};
			let quote = w
				.quotes
				.get(reserve)
				.map(|q| {
					serde_json::json!({
						"id": q.id,
						"usd": q.usd,
						"state": state.as_str(),
						"ageSecs": q.age_secs(now),
						"providerTime": q.observed_at,
						"receivedBlock": q.received_block,
						"lastFetchOk": q.failures == 0,
						"failures": q.failures,
					})
				})
				.or_else(|| {
					w.quotes.unpriced(reserve).map(|(id, failures)| {
						serde_json::json!({ "id": id, "state": state.as_str(), "lastFetchOk": false, "failures": failures })
					})
				});
			(quote, source)
		};
		serde_json::json!({
			"ceilings": format!("{:?}", cfg.screen.ceilings),
			"sampledAt": w.sampled_at,
			"deferred": deferred,
			"wanted": w.wanted.iter().map(|(k, v)| (shadow::hex(k), *v)).collect::<BTreeMap<_, _>>(),
			"outside": w.outside.iter().map(|(k, v)| (shadow::hex(k), *v)).collect::<BTreeMap<_, _>>(),
			"feed": feed,
			"feedSwitchedOff": w.quotes.is_off(),
			"automatic": automatic.iter().map(|(k, v)| (shadow::hex(k), v.clone())).collect::<BTreeMap<_, _>>(),
			"flagged": w.flagged.iter().map(|(k, v)| (shadow::hex(k), *v)).collect::<BTreeMap<_, _>>(),
			"reserves": market.map(|m| m.reserves.iter().map(|r| {
				let (quote, source) = quote(&r.asset.0);
				serde_json::json!({
					"reserve": shadow::hex(r.asset.as_bytes()),
					"asset": r.asset_id,
					"decimals": r.decimals,
					"threshold": r.threshold,
					"source": shadow::hex(r.source.as_bytes()),
					"oracle": w.history.last(&r.asset.0),
					"hist": w.history.range(&r.asset.0, since).map(|(lo, hi)| [lo, hi]),
					"pool": w.pool.get(&r.asset.0),
					"basis": w.basis.get(&r.asset.0),
					"quote": quote,
					"outsideSource": source,
				})
			}).collect::<Vec<_>>()),
			"roots": market.map(|m| m.roots.iter().map(|(c, k)| serde_json::json!({
				"contract": shadow::hex(c),
				"kind": format!("{k:?}"),
			})).collect::<Vec<_>>()),
		})
	}

	pub fn outside_price(&self, reserve: H160, price: f64) -> bool {
		let (_, best) = self.pool.best();
		let mut w = lock(&self.shared.watch);
		let wanted = w.wanted.contains_key(&reserve.0) && price.is_finite() && price > 0.0;
		if wanted {
			// ponytail: the price stays for as long as the reserve is wanted, however old it gets;
			// keep the block it arrived at and drop it after a few once a real fetcher exists.
			w.outside.insert(reserve.0, price);
		}
		drop(w);
		self.shared.audit(shadow::audit(
			"outside_price",
			&H256::zero(),
			best,
			format!("{} at {price}", shadow::hex(reserve.as_bytes())),
			serde_json::json!({ "accepted": wanted }),
		));
		wanted
	}

	pub fn watch(&self, account: H256, blocks: Option<u32>) -> u32 {
		let (_, best) = self.pool.best();
		let until = best.saturating_add(blocks.unwrap_or(self.shared.config.lending.screen.watch_blocks));
		lock(&self.shared.watch).flagged.insert(account.0, until);
		self.shared.audit(shadow::audit(
			"watch",
			&H256::zero(),
			best,
			format!("{} by operator", shadow::hex(account.as_bytes())),
			serde_json::json!({ "untilBlock": until }),
		));
		until
	}
}

fn unknown(hash: H256) -> ErrorObjectOwned {
	ErrorObjectOwned::owned(
		jsonrpsee::types::error::INVALID_PARAMS_CODE,
		format!("{hash:?} is not held or released by this node"),
		None::<()>,
	)
}

#[async_trait]
impl CerebroGuardRpcServer for CerebroGuardRpcImpl {
	async fn status(&self, ext: &Extensions) -> RpcResult<GuardStatus> {
		check_if_safe(ext)?;
		Ok(CerebroGuardRpcImpl::status(self))
	}

	async fn held(&self, ext: &Extensions) -> RpcResult<Vec<HeldTx>> {
		check_if_safe(ext)?;
		Ok(CerebroGuardRpcImpl::held(self))
	}

	async fn release(
		&self,
		ext: &Extensions,
		hash: H256,
		ttl_blocks: Option<u32>,
		reason: String,
	) -> RpcResult<ReleaseResult> {
		check_if_safe(ext)?;
		CerebroGuardRpcImpl::release(self, hash, ttl_blocks, reason)
	}

	async fn drop_tx(&self, ext: &Extensions, hash: H256, reason: String) -> RpcResult<DropResult> {
		check_if_safe(ext)?;
		CerebroGuardRpcImpl::drop_tx(self, hash, reason).await
	}

	async fn lending(&self, ext: &Extensions) -> RpcResult<serde_json::Value> {
		check_if_safe(ext)?;
		Ok(CerebroGuardRpcImpl::lending(self))
	}

	async fn outside_price(&self, ext: &Extensions, reserve: H160, price: f64) -> RpcResult<bool> {
		check_if_safe(ext)?;
		Ok(CerebroGuardRpcImpl::outside_price(self, reserve, price))
	}

	async fn watch(&self, ext: &Extensions, account: H256, blocks: Option<u32>) -> RpcResult<u32> {
		check_if_safe(ext)?;
		Ok(CerebroGuardRpcImpl::watch(self, account, blocks))
	}

	async fn probe(&self, ext: &Extensions, users: Vec<H160>) -> RpcResult<usize> {
		check_if_safe(ext)?;
		let mut queue = lock(&self.shared.probes);
		queue.extend(users);
		Ok(queue.len())
	}
}

#[cfg(test)]
mod tests {
	use super::super::hold::Held;
	use super::super::{GuardConfig, Shared};
	use super::*;
	use cerebro_core::value::Usd6;
	use cerebro_hydration::guard::Thresholds;
	use std::sync::Mutex;

	struct FakePool {
		removed: Mutex<Vec<H256>>,
	}

	#[async_trait]
	impl PoolControl for FakePool {
		fn best(&self) -> (H256, u32) {
			(H256::repeat_byte(0xbb), 200)
		}
		async fn remove(&self, _at: H256, hash: H256) -> Vec<H256> {
			self.removed.lock().unwrap().push(hash);
			vec![hash]
		}
	}

	fn rpc(mode: GuardMode) -> (CerebroGuardRpcImpl, Arc<Shared>) {
		rpc_with(mode, super::super::lending::LendingConfig::off())
	}

	fn rpc_with(mode: GuardMode, lending: super::super::lending::LendingConfig) -> (CerebroGuardRpcImpl, Arc<Shared>) {
		let shared = Arc::new(Shared::new(
			GuardConfig {
				mode,
				monitor: false,
				thresholds: Thresholds {
					min_usd: Usd6::from_dollars(50.0),
					min_pool_leak: Usd6::from_dollars(100.0),
					min_block_usd: Usd6::from_dollars(200.0),
					min_block_pool_leak: Usd6::from_dollars(500.0),
					pool_leak_epsilon_bps: 1,
				},
				finalize_reserve: None,
				block_budget: None,
				cache_refresh: 300,
				ban_seconds: 5,
				lending,
				outside: Default::default(),
			},
			None,
			None,
		));
		let pool = Arc::new(FakePool {
			removed: Mutex::new(vec![]),
		});
		(CerebroGuardRpcImpl::new(shared.clone(), pool), shared)
	}

	fn held(block: u32) -> Held {
		Held {
			signer: Some([4; 32]),
			first_seen_block: block,
			first_seen_unix_ms: 7,
			net_usd: 61.0,
			pool_leak_usd: 0.0,
			assets: vec![5],
			pools: vec![],
			summary: "signer net $61.00".into(),
		}
	}

	#[test]
	fn release_should_use_default_ttl_when_none_is_given() {
		let (rpc, shared) = rpc(GuardMode::Hold);
		let hash = H256::repeat_byte(1);
		lock(&shared.holds).hold(hash, held(190));

		let res = rpc.release(hash, None, "reviewed".into()).unwrap();

		assert_eq!(res, ReleaseResult { hash, until_block: 210 });
		assert!(lock(&shared.holds).is_released(&hash, 210));
	}

	#[test]
	fn release_should_fail_when_hash_is_not_held() {
		let (rpc, _) = rpc(GuardMode::Hold);

		let err = rpc.release(H256::repeat_byte(9), Some(5), "x".into()).unwrap_err();

		assert_eq!(err.code(), jsonrpsee::types::error::INVALID_PARAMS_CODE);
	}

	#[test]
	fn drop_should_return_removed_txs_and_ban_duration_when_tx_is_held() {
		let (rpc, shared) = rpc(GuardMode::Hold);
		let hash = H256::repeat_byte(1);
		lock(&shared.holds).hold(hash, held(190));

		let res = futures::executor::block_on(rpc.drop_tx(hash, "spam".into())).unwrap();

		assert_eq!(
			res,
			DropResult {
				removed: vec![hash],
				ban_seconds: 5
			}
		);
		assert!(!lock(&shared.holds).is_held(&hash));
	}

	#[test]
	fn drop_should_fail_when_hash_is_unknown() {
		let (rpc, _) = rpc(GuardMode::Hold);

		assert!(futures::executor::block_on(rpc.drop_tx(H256::repeat_byte(3), "x".into())).is_err());
	}

	#[test]
	fn held_should_state_local_exclusion_when_listing() {
		let (rpc, shared) = rpc(GuardMode::Hold);
		lock(&shared.holds).hold(H256::repeat_byte(2), held(191));
		lock(&shared.holds).hold(H256::repeat_byte(1), held(190));

		let listed = rpc.held();

		assert_eq!(
			listed.iter().map(|h| h.first_seen_block).collect::<Vec<_>>(),
			vec![190, 191]
		);
		assert!(listed
			.iter()
			.all(|h| h.note == "excluded from this node's proposals only"));
	}

	#[test]
	fn status_should_report_downgrade_when_hold_runs_unsupported() {
		let (rpc, shared) = rpc(GuardMode::Hold);
		*lock(&shared.state) = super::super::RuntimeState {
			readiness: Readiness::Unsupported("runtime version: unavailable".into()),
			chain_spec_version: 452,
			effective: super::super::Effective::Unsupported,
		};

		let status = rpc.status();

		assert_eq!(status.mode, "hold");
		assert_eq!(status.effective_mode, "shadow");
		assert!(!status.ready);
		assert_eq!(status.not_ready_reason.as_deref(), Some("runtime version: unavailable"));
		assert_eq!(status.chain_spec_version, 452);
	}

	#[test]
	fn manual_rpc_should_work_as_before_when_rule_is_off() {
		let (rpc, shared) = rpc(GuardMode::Hold);
		let reserve = H160::repeat_byte(1);
		lock(&shared.watch).wanted.insert(reserve.0, 300);

		let accepted = rpc.outside_price(reserve, 702.5);
		let unwanted = rpc.outside_price(H160::repeat_byte(2), 1.0);

		assert!(accepted && !unwanted);
		assert_eq!(lock(&shared.watch).outside.get(&reserve.0), Some(&702.5));
		let lending = rpc.lending();
		assert_eq!(lending["feed"], serde_json::Value::Null);
		assert_eq!(lending["outside"][format!("0x{}", "01".repeat(20))], 702.5);
	}

	#[test]
	fn lending_should_show_quote_state_and_source_per_reserve() {
		use cerebro_hydration::mm::{Market, Reserve};
		use cerebro_hydration::quotes::{Fetched, Receipt};

		let mut lending = super::super::lending::LendingConfig::off();
		lending.screen.ceilings.outside = Action::Hold;
		let (rpc, shared) = rpc_with(GuardMode::Hold, lending);
		let reserve = |n: u8| Reserve {
			asset: H160::repeat_byte(n),
			asset_id: Some(u32::from(n)),
			atoken: H160::zero(),
			decimals: 18,
			threshold: 0.8,
			source: H160::zero(),
		};
		let market = Market {
			reserves: vec![reserve(1), reserve(2), reserve(3), reserve(4), reserve(5)],
			..Default::default()
		};
		shared
			.caches
			.apply(Ok(super::super::cache::Caches {
				protocol: Default::default(),
				contracts: Default::default(),
				atoken_of: Default::default(),
				market: Some(market),
				origins: Default::default(),
				loaded_at: 0,
			}))
			.unwrap();
		let receipt = Receipt {
			at: Instant::now(),
			utc: 1_797_622_282,
			block: 7,
		};
		{
			let windows = shared.config.lending.screen.windows;
			let mut w = lock(&shared.watch);
			let price = |usd, observed_at| Fetched::Price { usd, observed_at };
			w.quotes.record(
				[1; 20],
				"polkadot",
				price(0.583, Some(1_797_622_277)),
				receipt,
				&windows,
			);
			w.quotes
				.record([2; 20], "tether", price(0.999, None), receipt, &windows);
			w.outside.insert([2; 20], 1.0);
			w.quotes
				.record([4; 20], "usd-coin", price(1.0, None), receipt, &windows);
			w.quotes.record([5; 20], "spdr", Fetched::Failed, receipt, &windows);
			w.quotes.record([5; 20], "spdr", Fetched::Missing, receipt, &windows);
		}

		let reserves = rpc.lending()["reserves"].clone();

		assert_eq!(rpc.lending()["feed"], "coingecko");
		let fresh = &reserves[0];
		assert_eq!(fresh["outsideSource"], "coingecko");
		assert_eq!(
			(
				&fresh["quote"]["id"],
				&fresh["quote"]["state"],
				&fresh["quote"]["usd"],
				&fresh["quote"]["providerTime"],
				&fresh["quote"]["receivedBlock"],
				&fresh["quote"]["lastFetchOk"],
				&fresh["quote"]["failures"],
			),
			(
				&serde_json::json!("polkadot"),
				&serde_json::json!("fresh"),
				&serde_json::json!(0.583),
				&serde_json::json!(1_797_622_277u64),
				&serde_json::json!(7),
				&serde_json::json!(true),
				&serde_json::json!(0),
			)
		);
		assert!(fresh["quote"]["ageSecs"].as_u64().is_some_and(|a| a >= 5), "{fresh}");
		assert_eq!(reserves[1]["outsideSource"], "manual");
		assert_eq!(reserves[1]["quote"]["state"], "degraded");
		assert_eq!(
			(&reserves[2]["outsideSource"], &reserves[2]["quote"]),
			(&serde_json::Value::Null, &serde_json::Value::Null)
		);
		// A degraded quote never stands in for the outside price of the other rules.
		assert_eq!(
			(&reserves[3]["outsideSource"], &reserves[3]["quote"]["state"]),
			(&serde_json::Value::Null, &serde_json::json!("degraded"))
		);
		assert_eq!(
			reserves[4]["quote"],
			serde_json::json!({ "id": "spdr", "state": "missing", "lastFetchOk": false, "failures": 2 })
		);
	}

	#[test]
	fn lending_should_list_ids_found_for_reserves_the_map_lacks() {
		let mut lending = super::super::lending::LendingConfig::off();
		lending.screen.ceilings.outside = Action::Hold;
		let (rpc, shared) = rpc_with(GuardMode::Hold, lending);
		super::super::lock(&shared.outside_auto).insert([19; 20], "wrapped-bitcoin".into());

		assert_eq!(
			rpc.lending()["automatic"],
			serde_json::json!({ "0x1313131313131313131313131313131313131313": "wrapped-bitcoin" })
		);
	}
}
