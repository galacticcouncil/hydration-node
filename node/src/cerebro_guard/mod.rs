//! Block guard: every pool transaction this node puts into a block it authors is executed at its
//! real position and judged by cerebro from the state it leaves behind. In `hold` mode a flagged
//! transaction is rolled back and kept in the pool; in `shadow` mode it is only recorded.

pub mod cache;
pub mod events;
pub mod hold;
pub mod lending;
pub mod monitor;
pub mod outside;
pub mod rpc;
pub mod shadow;
pub mod transport;

use crate::synthetic_logs::metadata_events::EventLayout;
use cache::{CacheSlot, Caches};
use cerebro_core::lending::{Action, Deferrals};
use cerebro_core::model::Trade;
use cerebro_core::value::Usd6;
use cerebro_hydration::decode::{map_records, RawDebtLeg};
use cerebro_hydration::guard::{
	self as judge, candidate_of, is_candidate, plan, read_oracle, read_point, with_state, Accumulators, Candidate,
	GuardCtx, InconclusiveReason, Judgement, PointView, ReadPlan, Thresholds, Verdict, POST, PRE,
};
use cerebro_hydration::mm::{self, Watch};
use cerebro_hydration::pricing::Prices;
use cerebro_hydration::state::{self, Change};
use cerebro_hydration::{permit, xcm, Prefetch, Transport};
use codec::{Decode, Encode};
use events::{EventsError, EventsReader, Mark, RawStorage};
use fp_rpc::EthereumRuntimeRPCApi;
use hold::{Held, HoldBook, Removal};
use hydradx_runtime::opaque::Block;
use lending::{LendCtx, LendingCli, LendingConfig, Lent};
use sc_basic_authorship::{ExtrinsicGuard, GuardContext, GuardOutcome, GuardSession};
use sc_block_builder::{BlockBuilder, BlockBuilderApi};
use shadow::{JsonlWriter, RecordCtx, StageMicros};
use sp_api::{CallApiAt, CallApiAtParams, ProvideRuntimeApi};
use sp_core::H256;
use std::collections::{BTreeMap, VecDeque};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use substrate_prometheus_endpoint::{
	register, Counter, CounterVec, Gauge, HistogramOpts, HistogramVec, Opts, PrometheusError, Registry, U64,
};

pub const LOG_TARGET: &str = "cerebro-guard";

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum GuardMode {
	Off,
	Shadow,
	Hold,
}

impl GuardMode {
	pub fn as_str(self) -> &'static str {
		match self {
			GuardMode::Off => "off",
			GuardMode::Shadow => "shadow",
			GuardMode::Hold => "hold",
		}
	}
}

#[derive(Debug, Clone, clap::Args)]
pub struct CerebroGuardCli {
	/// Judge every pool transaction before it goes into a block this node authors. `hold` keeps
	/// transactions that leak pool value out of this node's blocks; `shadow` only records verdicts.
	#[arg(long = "cerebro-guard", value_enum, default_value_t = GuardMode::Hold)]
	pub cerebro_guard: GuardMode,

	/// Pool value-per-share loss (USD) above which a single transaction is held.
	#[arg(long, default_value_t = 0.0)]
	pub cerebro_guard_min_pool_leak_usd: f64,

	/// Pool loss (USD) accumulated over one block above which a transaction is held.
	#[arg(long, default_value_t = 0.0)]
	pub cerebro_guard_min_block_pool_leak_usd: f64,

	/// Value-per-share drops up to this many basis points are treated as rounding. 0: none are.
	#[arg(long, default_value_t = 0)]
	pub cerebro_guard_pool_leak_epsilon_bps: i64,

	/// Time kept free before the proposer deadline for finalizing the block. Defaults to 25% of
	/// the proposal time.
	#[arg(long)]
	pub cerebro_guard_finalize_reserve_ms: Option<u64>,

	/// Most time the guard may spend per proposal. When it runs out, hold mode ends the block and
	/// shadow mode pushes the remaining transactions unchecked. Unlimited by default.
	#[arg(long)]
	pub cerebro_guard_block_budget_ms: Option<u64>,

	/// Imported blocks between refreshes of the guard's protocol-account and registry caches.
	#[arg(long, default_value_t = 300)]
	pub cerebro_guard_cache_refresh: u32,

	/// On a node that does not author blocks, run the guard record-only over every block that
	/// becomes best and every transaction that becomes ready in the pool.
	#[arg(long)]
	pub cerebro_guard_monitor: bool,

	#[command(flatten)]
	pub lending: LendingCli,
}

#[derive(Debug, Clone)]
pub struct GuardConfig {
	pub mode: GuardMode,
	pub monitor: bool,
	pub thresholds: Thresholds,
	pub finalize_reserve: Option<Duration>,
	pub block_budget: Option<Duration>,
	pub cache_refresh: u32,
	pub ban_seconds: u64,
	pub lending: LendingConfig,
	pub outside: outside::OutsideConfig,
}

impl GuardConfig {
	pub fn from_cli(cli: &CerebroGuardCli, ban_seconds: u64) -> Result<Self, String> {
		let outside = lending::outside_config(&cli.lending)?;
		Ok(Self {
			mode: cli.cerebro_guard,
			monitor: cli.cerebro_guard_monitor,
			thresholds: Thresholds {
				// Signer gain never holds: profitable arbitrage and liquidations look the same.
				min_usd: Usd6(i128::MAX),
				min_pool_leak: Usd6::from_dollars(cli.cerebro_guard_min_pool_leak_usd),
				min_block_usd: Usd6(i128::MAX),
				min_block_pool_leak: Usd6::from_dollars(cli.cerebro_guard_min_block_pool_leak_usd),
				pool_leak_epsilon_bps: cli.cerebro_guard_pool_leak_epsilon_bps,
			},
			finalize_reserve: cli.cerebro_guard_finalize_reserve_ms.map(Duration::from_millis),
			block_budget: cli.cerebro_guard_block_budget_ms.map(Duration::from_millis),
			cache_refresh: cli.cerebro_guard_cache_refresh,
			ban_seconds,
			lending: LendingConfig::from_cli(&cli.lending),
			outside,
		})
	}
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Readiness {
	Ready,
	/// The guard has not loaded its caches yet.
	NotReady(String),
	/// The runtime version at the parent block could not be read.
	Unsupported(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effective {
	Run {
		enforce: bool,
	},
	/// Push everything unchecked and record it as `UnsupportedRuntime`.
	Unsupported,
}

/// Whenever the guard can't judge, blocks are authored as if it weren't there.
pub fn effective(mode: GuardMode, readiness: &Readiness) -> Effective {
	match readiness {
		Readiness::Ready => Effective::Run {
			enforce: mode == GuardMode::Hold,
		},
		_ => Effective::Unsupported,
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
	Pass1,
	Pre,
	Judge,
	Repush,
	/// The lending screen; part of pass 1's time.
	Lend,
	/// The observer of imported blocks; off the proposal path.
	Observe,
}

impl Stage {
	const ALL: [Stage; 6] = [
		Stage::Pass1,
		Stage::Pre,
		Stage::Judge,
		Stage::Repush,
		Stage::Lend,
		Stage::Observe,
	];

	fn as_str(self) -> &'static str {
		match self {
			Stage::Pass1 => "pass1",
			Stage::Pre => "pre",
			Stage::Judge => "judge",
			Stage::Repush => "repush",
			Stage::Lend => "lend",
			Stage::Observe => "observe",
		}
	}

	/// Assumed worst case until enough samples exist.
	fn seed(self) -> Duration {
		match self {
			Stage::Pass1 => Duration::from_millis(25),
			Stage::Pre => Duration::from_millis(25),
			Stage::Judge => Duration::from_millis(5),
			Stage::Repush => Duration::from_millis(15),
			Stage::Lend | Stage::Observe => Duration::ZERO,
		}
	}
}

const STAGE_WINDOW: usize = 2048;
const STAGE_MIN_SAMPLES: usize = 64;

#[derive(Debug, Default)]
pub struct StageStats {
	micros: VecDeque<u64>,
}

impl StageStats {
	pub fn push(&mut self, d: Duration) {
		if self.micros.len() == STAGE_WINDOW {
			self.micros.pop_front();
		}
		self.micros.push_back(d.as_micros() as u64);
	}

	pub fn quantile(&self, q: f64) -> Option<u64> {
		if self.micros.is_empty() {
			return None;
		}
		let mut sorted: Vec<u64> = self.micros.iter().copied().collect();
		sorted.sort_unstable();
		let idx = ((sorted.len() - 1) as f64 * q).ceil() as usize;
		Some(sorted[idx.min(sorted.len() - 1)])
	}

	/// Running p99.9, or `seed` while there are too few samples to trust.
	pub fn worst_case(&self, seed: Duration) -> Duration {
		if self.micros.len() < STAGE_MIN_SAMPLES {
			return seed;
		}
		self.quantile(0.999).map(Duration::from_micros).unwrap_or(seed)
	}
}

/// The guard's time budget for one proposal. Execution can't be interrupted, so it is checked
/// before each stage against that stage's worst case.
#[derive(Debug, Clone)]
pub struct Budget {
	cutoff: Instant,
	cap: Option<Duration>,
	spent: Duration,
	exhaustion_counted: bool,
}

impl Budget {
	pub fn new(now: Instant, deadline: Instant, finalize_reserve: Option<Duration>, cap: Option<Duration>) -> Self {
		let total = deadline.saturating_duration_since(now);
		let reserve = finalize_reserve.unwrap_or(total / 4);
		Self {
			cutoff: deadline.checked_sub(reserve).unwrap_or(now).max(now),
			cap,
			spent: Duration::ZERO,
			exhaustion_counted: false,
		}
	}

	pub fn fits(&self, now: Instant, worst: Duration) -> bool {
		now + worst < self.cutoff
	}

	pub fn exhausted(&self) -> bool {
		self.cap.is_some_and(|cap| self.spent >= cap)
	}

	pub fn spend(&mut self, d: Duration) {
		self.spent = self.spent.saturating_add(d);
	}

	/// True the first time it is called after the cap was reached.
	pub fn newly_exhausted(&mut self) -> bool {
		let first = self.exhausted() && !self.exhaustion_counted;
		self.exhaustion_counted |= first;
		first
	}
}

#[derive(Debug, Default)]
pub struct Stats {
	pub counters: BTreeMap<String, u64>,
	pub stages: [StageStats; 6],
	pub stops: u64,
	pub budget_exhausted: u64,
	pub events_resync: u64,
	pub cache_refresh_failures: u64,
}

impl Stats {
	fn stage(&mut self, s: Stage) -> &mut StageStats {
		&mut self.stages[s as usize]
	}

	pub fn worst_case(&self, s: Stage) -> Duration {
		self.stages[s as usize].worst_case(s.seed())
	}

	/// `stage → [p50, p99, max]` in milliseconds.
	pub fn stage_ms(&self) -> BTreeMap<String, [f64; 3]> {
		Stage::ALL
			.iter()
			.map(|s| {
				let st = &self.stages[*s as usize];
				let ms = |q| st.quantile(q).map(|us| us as f64 / 1000.0).unwrap_or_default();
				(s.as_str().to_string(), [ms(0.5), ms(0.99), ms(1.0)])
			})
			.collect()
	}
}

pub struct Metrics {
	checked: CounterVec<U64>,
	stage: HistogramVec,
	stops: Counter<U64>,
	budget_exhausted: Counter<U64>,
	events_resync: Counter<U64>,
	held: Gauge<U64>,
	released: Gauge<U64>,
	ready: Gauge<U64>,
	downgraded: Gauge<U64>,
	cache_refresh_failures: Counter<U64>,
}

impl Metrics {
	pub fn register(registry: &Registry) -> Result<Self, PrometheusError> {
		let counter = |name: &str, help: &str| register(Counter::new(format!("cerebro_guard_{name}"), help)?, registry);
		let gauge = |name: &str, help: &str| register(Gauge::new(format!("cerebro_guard_{name}"), help)?, registry);
		Ok(Self {
			checked: register(
				CounterVec::new(
					Opts::new(
						"cerebro_guard_checked_total",
						"Transactions judged, by verdict and reason",
					),
					&["verdict", "reason"],
				)?,
				registry,
			)?,
			stage: register(
				HistogramVec::new(
					HistogramOpts::new("cerebro_guard_stage_seconds", "Time per guard stage")
						.buckets(vec![0.0005, 0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25]),
					&["stage"],
				)?,
				registry,
			)?,
			stops: counter("stops_total", "Proposals the guard stopped early to keep the slot")?,
			budget_exhausted: counter("budget_exhausted_total", "Proposals whose guard budget ran out")?,
			events_resync: counter("events_resync_total", "Event bookkeeping fallbacks to a full decode")?,
			held: gauge("held", "Transactions currently held")?,
			released: gauge("released", "Transactions currently released")?,
			ready: gauge("ready", "1 when the guard is ready")?,
			downgraded: gauge("downgraded", "1 when hold mode runs as shadow")?,
			cache_refresh_failures: counter("cache_refresh_failures_total", "Failed cache refreshes")?,
		})
	}
}

#[derive(Debug, Clone)]
pub struct RuntimeState {
	pub readiness: Readiness,
	pub chain_spec_version: u32,
	pub effective: Effective,
}

pub struct Shared {
	pub config: GuardConfig,
	pub caches: CacheSlot,
	pub holds: Mutex<HoldBook>,
	pub deferrals: Mutex<Deferrals>,
	pub watch: Mutex<Watch>,
	/// Accounts whose health the observer reports at the next imported block.
	pub probes: Mutex<Vec<sp_core::H160>>,
	pub stats: Mutex<Stats>,
	pub state: Mutex<RuntimeState>,
	pub best: AtomicU32,
	/// Wakes the outside-price task for a refetch.
	pub refetch: tokio::sync::Notify,
	/// Ids the outside-price task found for reserves its map lacks. Never locked with the watch held.
	pub outside_auto: Mutex<outside::Map>,
	metrics: Option<Metrics>,
	shadow: Option<JsonlWriter>,
	audit: Option<JsonlWriter>,
	/// Outside-price rounds and comparisons, kept out of the audit log and its warnings.
	outside: Option<JsonlWriter>,
	/// The event layout of the chain's runtime, by its spec version.
	layout: Mutex<Option<(u32, Option<Arc<EventLayout>>)>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
	m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
	pub fn new(config: GuardConfig, base_path: Option<&Path>, registry: Option<&Registry>) -> Self {
		let open = |name: &str| {
			let path = base_path?.join("cerebro-guard").join(name);
			JsonlWriter::open(&path)
				.map_err(|e| log::error!(target: LOG_TARGET, "cannot open {}: {e}", path.display()))
				.ok()
		};
		let metrics = registry.and_then(|r| {
			Metrics::register(r)
				.map_err(|e| log::error!(target: LOG_TARGET, "metrics registration failed: {e}"))
				.ok()
		});
		Self {
			state: Mutex::new(RuntimeState {
				readiness: Readiness::NotReady("starting".into()),
				chain_spec_version: 0,
				effective: effective(config.mode, &Readiness::NotReady(String::new())),
			}),
			config,
			caches: CacheSlot::default(),
			holds: Mutex::new(HoldBook::default()),
			deferrals: Mutex::new(Deferrals::default()),
			watch: Mutex::new(Watch::default()),
			probes: Mutex::new(Vec::new()),
			stats: Mutex::new(Stats::default()),
			best: AtomicU32::new(0),
			refetch: tokio::sync::Notify::new(),
			outside_auto: Mutex::new(outside::Map::new()),
			metrics,
			shadow: open("shadow.jsonl"),
			audit: open("audit.jsonl"),
			outside: open("outside.jsonl"),
			layout: Mutex::new(None),
		}
	}

	/// How the chain encodes its events at `at`, read from its metadata once per spec version. The
	/// runtime is built on another SDK than this node, so their event types differ. `None` when the
	/// metadata cannot be read: events are then decoded with this node's types.
	fn event_layout<C: CallApiAt<Block>>(&self, client: &C, at: H256, spec: u32) -> Option<Arc<EventLayout>> {
		let mut slot = lock(&self.layout);
		if let Some((known, layout)) = &*slot {
			if *known == spec {
				return layout.clone();
			}
		}
		let layout = client
			.call_api_at(CallApiAtParams {
				at,
				function: "Metadata_metadata",
				arguments: Vec::new(),
				overlayed_changes: &Default::default(),
				call_context: sp_core::traits::CallContext::Offchain,
				recorder: &None,
				extensions: &Default::default(),
			})
			.map_err(|e| e.to_string())
			.and_then(|raw| Vec::<u8>::decode(&mut &raw[..]).map_err(|e| e.to_string()))
			.and_then(|metadata| EventLayout::new(&metadata).map_err(|e| format!("{e:?}")));
		match &layout {
			Ok(layout) => {
				let foreign: Vec<_> = layout.unrepresentable().into_iter().map(|m| m.name).collect();
				let level = if foreign.is_empty() {
					log::Level::Info
				} else {
					log::Level::Warn
				};
				log::log!(
					target: LOG_TARGET,
					level,
					"events of runtime {spec} are read by its metadata; {} of them this node cannot hold and \
					 judges as carrying nothing: {}",
					foreign.len(),
					foreign.join(", "),
				);
			}
			Err(e) => log::error!(
				target: LOG_TARGET,
				"event layout of runtime {spec} cannot be read ({e}); events are decoded with this node's types",
			),
		}
		let layout = layout.ok().map(Arc::new);
		*slot = Some((spec, layout.clone()));
		layout
	}

	/// Ask the outside-price task to fetch now. Never waits.
	pub fn signal_refetch(&self) {
		self.bump("outside:refetch:signalled".into());
		self.refetch.notify_one();
	}

	pub fn outside_record(&self, record: &serde_json::Value) {
		if let Some(w) = &self.outside {
			w.write(record);
		}
	}

	fn count(&self, verdict: Verdict) {
		*lock(&self.stats)
			.counters
			.entry(format!("{}:{}", verdict.kind(), verdict.reason()))
			.or_default() += 1;
		if let Some(m) = &self.metrics {
			m.checked.with_label_values(&[verdict.kind(), verdict.reason()]).inc();
		}
	}

	pub fn bump(&self, key: String) {
		*lock(&self.stats).counters.entry(key).or_default() += 1;
	}

	fn observe(&self, stage: Stage, d: Duration) {
		lock(&self.stats).stage(stage).push(d);
		if let Some(m) = &self.metrics {
			m.stage.with_label_values(&[stage.as_str()]).observe(d.as_secs_f64());
		}
	}

	fn worst_case(&self, stage: Stage) -> Duration {
		lock(&self.stats).worst_case(stage)
	}

	fn count_stop(&self) {
		lock(&self.stats).stops += 1;
		if let Some(m) = &self.metrics {
			m.stops.inc();
		}
	}

	fn count_budget_exhausted(&self) {
		lock(&self.stats).budget_exhausted += 1;
		if let Some(m) = &self.metrics {
			m.budget_exhausted.inc();
		}
	}

	fn count_resync(&self) {
		lock(&self.stats).events_resync += 1;
		if let Some(m) = &self.metrics {
			m.events_resync.inc();
		}
	}

	pub fn count_cache_failure(&self) {
		lock(&self.stats).cache_refresh_failures += 1;
		if let Some(m) = &self.metrics {
			m.cache_refresh_failures.inc();
		}
	}

	pub fn audit(&self, record: shadow::AuditRecord) {
		log::warn!(
			target: LOG_TARGET,
			"{} {} at #{}: {}",
			record.action, record.tx, record.block, record.reason
		);
		if let Some(w) = &self.audit {
			w.write(&record);
		}
	}

	fn shadow(&self, record: shadow::ShadowRecord) {
		if let Some(w) = &self.shadow {
			w.write(&record);
		}
	}

	pub fn update_gauges(&self) {
		let Some(m) = &self.metrics else { return };
		let (held, released) = {
			let book = lock(&self.holds);
			(book.held_count(), book.released_count())
		};
		m.held.set(held as u64);
		m.released.set(released as u64);
		let state = lock(&self.state);
		m.ready.set(u64::from(state.readiness == Readiness::Ready));
		m.downgraded.set(u64::from(self.is_downgraded(&state)));
	}

	pub fn is_downgraded(&self, state: &RuntimeState) -> bool {
		self.config.mode == GuardMode::Hold && state.effective == Effective::Unsupported
	}

	/// Apply a cache refresh result.
	pub fn refresh(&self, result: Result<Caches, String>) {
		if let Err(e) = self.caches.apply(result) {
			log::warn!(target: LOG_TARGET, "cache refresh failed, keeping the previous caches: {e}");
			self.count_cache_failure();
		}
	}

	/// Prune holds and releases at a new best block.
	pub fn prune(&self, best: u32, in_pool: impl Fn(&H256) -> bool) {
		self.best.store(best, Ordering::Relaxed);
		let removals = lock(&self.holds).prune(best, &in_pool);
		let linger = self.config.lending.defer_max_blocks.saturating_add(DEFERRAL_LINGER);
		lock(&self.deferrals).retain(best, linger, |h| in_pool(&H256(*h)));
		for r in removals {
			let (action, hash) = match r {
				Removal::Pruned(h) => ("prune", h),
				Removal::Expired(h) => ("expire", h),
			};
			self.audit(shadow::audit(
				action,
				&hash,
				best,
				"left the pool".into(),
				serde_json::Value::Null,
			));
		}
		self.update_gauges();
	}
}

/// The guard installed into the proposer.
pub struct CerebroGuard<C> {
	client: Arc<C>,
	shared: Arc<Shared>,
}

impl<C> CerebroGuard<C> {
	pub fn new(client: Arc<C>, shared: Arc<Shared>) -> Self {
		Self { client, shared }
	}
}

impl<C: CallApiAt<Block>> CerebroGuard<C> {
	fn readiness(&self, parent: H256) -> (Readiness, u32) {
		let version = match self
			.client
			.runtime_version_at(parent, sp_core::traits::CallContext::Onchain)
		{
			Ok(v) => v,
			Err(e) => return (Readiness::Unsupported(format!("runtime version: {e}")), 0),
		};
		let node = hydradx_runtime::VERSION.spec_version;
		if version.spec_version != node && lock(&self.shared.state).chain_spec_version != version.spec_version {
			log::warn!(
				target: LOG_TARGET,
				"spec_version mismatch: node built for {node}, chain runs {}; guard keeps running",
				version.spec_version,
			);
		}
		if self.shared.caches.get().is_none() {
			return (Readiness::NotReady("caches not loaded".into()), version.spec_version);
		}
		(Readiness::Ready, version.spec_version)
	}

	fn session(&self, ctx: GuardContext<Block>) -> Session<'_> {
		let (readiness, chain_spec_version) = self.readiness(ctx.parent_hash);
		let eff = effective(self.shared.config.mode, &readiness);
		match &readiness {
			Readiness::Ready => {}
			Readiness::NotReady(r) | Readiness::Unsupported(r) => log::error!(
				target: LOG_TARGET,
				"not ready at {:?} (mode {}, running as {:?}): {r}",
				ctx.parent_hash, self.shared.config.mode.as_str(), eff,
			),
		}
		*lock(&self.shared.state) = RuntimeState {
			readiness,
			chain_spec_version,
			effective: eff,
		};
		self.shared.update_gauges();
		let layout = self
			.shared
			.event_layout(&*self.client, ctx.parent_hash, chain_spec_version);
		let mut session = Session::new(&self.shared, ctx, eff);
		session.events = EventsReader::with_layout(layout);
		session
	}
}

impl<C> ExtrinsicGuard<Block, C, H256> for CerebroGuard<C>
where
	C: ProvideRuntimeApi<Block> + CallApiAt<Block> + Send + Sync + 'static,
	C::Api: BlockBuilderApi<Block> + EthereumRuntimeRPCApi<Block>,
{
	fn start(&self, ctx: GuardContext<Block>) -> Box<dyn GuardSession<Block, C, H256> + Send + '_> {
		Box::new(self.session(ctx))
	}
}

/// Extrinsics pushed without judging. PEPL's liquidations are unsigned, accepted only from this
/// node's own worker and valid for one block, so a delayed one is a missed liquidation. A signed
/// `liquidate` is still judged: the call takes any origin.
fn always_include(xt: &[u8]) -> bool {
	use hydradx_runtime::{HydraUncheckedExtrinsic, RuntimeCall};
	use sp_runtime::generic::Preamble;

	let Ok(ext) = HydraUncheckedExtrinsic::decode(&mut &xt[..]) else {
		return false;
	};
	matches!(ext.0.preamble, Preamble::Bare(_))
		&& matches!(
			ext.0.function,
			RuntimeCall::Liquidation(
				pallet_liquidation::Call::liquidate { .. }
					| pallet_liquidation::Call::liquidate_with_pool { .. }
					| pallet_liquidation::Call::submit_liquidation { .. }
			)
		)
}

/// Blocks past its longest deferral that a transaction's deferral outlives the pool, to cover an
/// abandoned block that had included it.
const DEFERRAL_LINGER: u32 = 32;

/// Everything that belongs to one proposal. Dropped with it, so an abandoned proposal leaves
/// nothing behind but its committed holds.
pub struct Session<'a> {
	shared: &'a Shared,
	parent: H256,
	parent_number: u32,
	effective: Effective,
	caches: Option<Arc<Caches>>,
	events: EventsReader,
	acc: Accumulators,
	trades: Vec<Trade>,
	oracle: Prices,
	budget: Budget,
	/// The money-market oracle's answers at the block's current state, once known.
	prices: Option<Vec<Option<f64>>>,
	/// What the transactions kept so far add to the lending watch, for this block only.
	local: mm::Local,
	/// A transaction went in unscreened: the observer's sample of the parent no longer stands in
	/// for the block's current state.
	unscreened: bool,
	/// Where the monitor took the session's transactions from. Such a session records every
	/// judgement, not only the ones that hold.
	monitor: Option<&'static str>,
}

/// What pass 1 decided inside the extrinsic's own transaction.
enum Pass1 {
	/// Kept in the block straight away.
	Commit {
		mark: Option<Mark>,
		index: Option<u32>,
		judgement: Box<Judgement>,
		candidate: bool,
		resync: bool,
	},
	/// Rolled back; judged from `PRE` next.
	Candidate(Box<CandidateRead>),
}

struct CandidateRead {
	mark: Mark,
	cand: Candidate,
	plan: ReadPlan,
	post: PointView,
}

/// Trades of everything already in the block, when pass 1 decoded the whole events value.
type Rebuilt = Option<Vec<Trade>>;

fn trades_of(records: &[cerebro_hydration::decode::Record]) -> Vec<Trade> {
	map_records(records)
		.into_iter()
		.filter_map(|(_, e, _)| match e {
			cerebro_core::model::ChainEvent::Trade(t) => Some(t),
			_ => None,
		})
		.collect()
}

fn pass1<T: Transport + RawStorage>(
	t: &T,
	events: &mut EventsReader,
	changes: &[Change],
	xt: &[u8],
	cx: &GuardCtx,
	caches: &Caches,
	lend: Option<&LendCtx>,
) -> (Pass1, Rebuilt, Option<Lent>) {
	let applied = match events.read(t) {
		Ok(a) => a,
		Err(e) => {
			log::warn!(target: LOG_TARGET, "events read failed: {e:?}");
			let commit = Pass1::Commit {
				mark: None,
				index: None,
				judgement: Box::new(Judgement::without_detection(
					Verdict::Inconclusive(InconclusiveReason::DecodeFailure),
					None,
				)),
				candidate: false,
				resync: e == EventsError::Desync,
			};
			return (commit, None, None);
		}
	};
	let rebuilt = applied.earlier.as_deref().map(trades_of);
	let rebuilt_cx;
	let cx = match &rebuilt {
		Some(trades) => {
			rebuilt_cx = GuardCtx {
				committed_trades: trades,
				..*cx
			};
			&rebuilt_cx
		}
		None => cx,
	};
	let (out, lent) = pass1_judge(t, applied, changes, xt, cx, caches, lend);
	(out, rebuilt, lent)
}

fn pass1_judge<T: Transport + RawStorage>(
	t: &T,
	applied: events::Applied,
	changes: &[Change],
	xt: &[u8],
	cx: &GuardCtx,
	caches: &Caches,
	lend: Option<&LendCtx>,
) -> (Pass1, Option<Lent>) {
	let permit_actor = permit::permit_actor(t, H256(POST), xt);
	let decoded = map_records(&applied.records);
	let legs: Vec<RawDebtLeg> = decoded.iter().filter_map(|(_, _, leg)| leg.clone()).collect();
	let cand = with_state(
		candidate_of(
			decoded,
			applied.ext_index,
			&caches.protocol,
			&caches.contracts,
			permit_actor,
			xcm::is_xcm_transfer(xt),
		),
		state::decode(changes),
		&caches.protocol,
		&caches.contracts,
	);
	let lent = lend.and_then(|l| l.screen(t, &cand, &legs));
	if !is_candidate(&cand) {
		let commit = Pass1::Commit {
			mark: Some(applied.mark),
			index: Some(applied.ext_index),
			judgement: Box::new(Judgement::without_detection(
				Verdict::Allow(judge::AllowReason::Clean),
				cand.flows.signer,
			)),
			candidate: false,
			resync: false,
		};
		return (commit, lent);
	}
	let mut pf = Prefetch::new(t, POST);
	let out = match pf.settle(|p| {
		let plan = plan(p, POST, &cand, cx);
		let post = read_point(p, POST, &plan);
		(plan, post)
	}) {
		Ok((plan, post)) => Pass1::Candidate(Box::new(CandidateRead {
			mark: applied.mark,
			cand,
			plan,
			post,
		})),
		Err(e) => {
			log::warn!(target: LOG_TARGET, "post-state reads failed: {e}");
			Pass1::Commit {
				mark: Some(applied.mark),
				index: Some(applied.ext_index),
				judgement: Box::new(Judgement::without_detection(
					Verdict::Inconclusive(InconclusiveReason::DecodeFailure),
					cand.flows.signer,
				)),
				candidate: true,
				resync: false,
			}
		}
	};
	(out, lent)
}

impl<'a> Session<'a> {
	pub fn new(shared: &'a Shared, ctx: GuardContext<Block>, effective: Effective) -> Self {
		Self {
			shared,
			parent: ctx.parent_hash,
			parent_number: ctx.parent_number,
			effective,
			caches: shared.caches.get(),
			events: EventsReader::default(),
			acc: Accumulators::default(),
			trades: Vec::new(),
			oracle: Prices::empty(),
			budget: Budget::new(
				Instant::now(),
				ctx.deadline,
				shared.config.finalize_reserve,
				shared.config.block_budget,
			),
			prices: None,
			local: mm::Local::default(),
			unscreened: false,
			monitor: None,
		}
	}

	fn number(&self) -> u32 {
		self.parent_number.saturating_add(1)
	}

	fn mode_str(&self) -> &'static str {
		match (self.monitor, self.effective) {
			(Some(source), _) => source,
			(None, Effective::Run { enforce: true }) => "hold",
			_ => "shadow",
		}
	}

	fn record(
		&self,
		hash: &H256,
		index: Option<u32>,
		j: &Judgement,
		candidate: bool,
		stage_us: StageMicros,
		resync: bool,
	) {
		self.shared.count(j.verdict);
		// Everything else is only counted: the disk log must stay proportional to holds.
		if !j.verdict.blocks() && self.monitor.is_none() {
			return;
		}
		if j.verdict.blocks() {
			log::warn!(
				target: LOG_TARGET,
				"{} {hash:?} at #{}: signer net ${:.2}, pool leak ${:.2}",
				if self.mode_str() == "hold" { "HOLD" } else { "would hold" },
				self.number(),
				j.net.to_dollars(),
				j.pool_leak().to_dollars(),
			);
		}
		self.shared.shadow(shadow::shadow_record(
			RecordCtx {
				parent: self.parent,
				number: self.number(),
				index: index.unwrap_or(u32::MAX),
				tx: hash,
				mode: self.mode_str(),
				candidate,
				stage_us,
				events_resync: resync,
			},
			j,
		));
	}

	/// Push without judging. The events of what was pushed are unknown to the reader afterwards.
	fn push_unchecked<C>(
		&mut self,
		bb: &mut BlockBuilder<'_, Block, C>,
		xt: <Block as sp_runtime::traits::Block>::Extrinsic,
		reason: Option<InconclusiveReason>,
	) -> Result<GuardOutcome, sp_blockchain::Error>
	where
		C: ProvideRuntimeApi<Block> + CallApiAt<Block>,
		C::Api: BlockBuilderApi<Block>,
	{
		if !self.budget.fits(Instant::now(), self.shared.worst_case(Stage::Repush)) {
			self.shared.count_stop();
			return Ok(GuardOutcome::Stop);
		}
		bb.push(xt)?;
		self.events.invalidate();
		self.prices = None;
		self.unscreened = true;
		if let Some(r) = reason {
			self.shared.count(Verdict::Inconclusive(r));
		}
		Ok(GuardOutcome::Pushed)
	}

	fn held(&self, j: &Judgement) -> Held {
		Held {
			signer: j.signer,
			first_seen_block: self.number(),
			first_seen_unix_ms: shadow::unix_ms(),
			net_usd: j.net.to_dollars(),
			pool_leak_usd: j.pool_leak().to_dollars(),
			assets: j.gained.clone(),
			pools: j
				.pools
				.iter()
				.filter(|p| p.loss.is_positive())
				.map(|p| p.pool.key())
				.collect(),
			summary: format!(
				"signer net ${:.2} (block ${:.2}), pool leak ${:.2}",
				j.net.to_dollars(),
				j.block_signer.to_dollars(),
				j.pool_leak().to_dollars()
			),
		}
	}
}

impl<C> GuardSession<Block, C, H256> for Session<'_>
where
	C: ProvideRuntimeApi<Block> + CallApiAt<Block>,
	C::Api: BlockBuilderApi<Block> + EthereumRuntimeRPCApi<Block>,
{
	fn apply(
		&mut self,
		bb: &mut BlockBuilder<'_, Block, C>,
		xt: <Block as sp_runtime::traits::Block>::Extrinsic,
		hash: &H256,
	) -> Result<GuardOutcome, sp_blockchain::Error> {
		let enforce = match self.effective {
			Effective::Unsupported => return self.push_unchecked(bb, xt, Some(InconclusiveReason::UnsupportedRuntime)),
			Effective::Run { enforce } => enforce,
		};
		if always_include(&xt.encode()) {
			self.shared.count(Verdict::Allow(judge::AllowReason::Exempt));
			return self.push_unchecked(bb, xt, None);
		}
		{
			let book = lock(&self.shared.holds);
			if enforce && book.is_held(hash) {
				return Ok(GuardOutcome::Skipped);
			}
			if book.is_released(hash, self.parent_number) {
				drop(book);
				return self.push_unchecked(bb, xt, None);
			}
		}
		let age = {
			let deferrals = lock(&self.shared.deferrals);
			if enforce && deferrals.is_deferred(&hash.0, self.number()) {
				return Ok(GuardOutcome::Skipped);
			}
			deferrals.age(&hash.0, self.number())
		};
		let Some(caches) = self.caches.clone() else {
			return self.push_unchecked(bb, xt, Some(InconclusiveReason::UnsupportedRuntime));
		};
		if self.budget.exhausted() {
			if self.budget.newly_exhausted() {
				self.shared.count_budget_exhausted();
			}
			if enforce {
				self.shared.count_stop();
				return Ok(GuardOutcome::Stop);
			}
			return self.push_unchecked(bb, xt, Some(InconclusiveReason::Budget));
		}
		if !self.budget.fits(Instant::now(), self.shared.worst_case(Stage::Pass1)) {
			self.shared.count_stop();
			return Ok(GuardOutcome::Stop);
		}

		let started = Instant::now();
		let mut stage_us = StageMicros::default();
		let xt_bytes = xt.encode();
		let (parent, number) = (self.parent, self.number());
		let lending = &self.shared.config.lending.screen;
		let market = caches.market.as_ref().filter(|_| lending.any());
		if let Some(market) = market.filter(|_| lending.ceilings.price != Action::Off && self.prices.is_none()) {
			// The observer hasn't sampled the parent yet: a step it would have seen there must not
			// be pinned on this block's first transaction.
			if self.unscreened || lock(&self.shared.watch).sampled_at != self.parent_number {
				let iso = bb.isolated();
				let t = transport::ApiTransport::new(&iso, parent, number);
				self.prices = catch_unwind(AssertUnwindSafe(|| mm::oracle_prices(&t, market, H256(PRE)))).ok();
				self.shared.bump("lend:pre_read".into());
			}
		}
		let lend = market.map(|market| LendCtx {
			shared: self.shared,
			market,
			protocol: &caches.protocol,
			local: &self.local,
			number,
			before: self.prices.as_deref(),
			age,
		});
		let cx = GuardCtx {
			protocol: &caches.protocol,
			contracts: &caches.contracts,
			atoken_of: &caches.atoken_of,
			thresholds: self.shared.config.thresholds,
			committed_trades: &self.trades,
		};
		let events = &mut self.events;
		let mut decided = None;
		let mut rebuilt = None;
		let mut lent = None;
		let pushed = bb.push_with(xt.clone(), |iso| {
			let changes = iso.top_changes(&state::decoded);
			let t = transport::ApiTransport::new(iso, parent, number);
			let (out, trades, found) = catch_unwind(AssertUnwindSafe(|| match changes {
				Ok(changes) => pass1(
					&t,
					events,
					&transport::changes(changes),
					&xt_bytes,
					&cx,
					&caches,
					lend.as_ref(),
				),
				Err(e) => {
					log::warn!(target: LOG_TARGET, "storage changes read failed: {e:?}");
					let commit = Pass1::Commit {
						mark: None,
						index: None,
						judgement: Box::new(Judgement::without_detection(
							Verdict::Inconclusive(InconclusiveReason::DecodeFailure),
							None,
						)),
						candidate: false,
						resync: false,
					};
					(commit, None, None)
				}
			}))
			.unwrap_or_else(|_| {
				let panicked = Pass1::Commit {
					mark: None,
					index: None,
					judgement: Box::new(Judgement::without_detection(
						Verdict::Inconclusive(InconclusiveReason::GuardPanic),
						None,
					)),
					candidate: false,
					resync: false,
				};
				(panicked, None, None)
			});
			let blocked = enforce && found.as_ref().is_some_and(|l: &Lent| l.action >= Action::Defer);
			let keep = matches!(out, Pass1::Commit { .. }) && !blocked;
			decided = Some(out);
			rebuilt = trades;
			lent = found;
			keep
		});
		let pass1_took = started.elapsed();
		self.shared.observe(Stage::Pass1, pass1_took);
		stage_us.pass1 = pass1_took.as_micros() as u64;
		self.budget.spend(pass1_took);
		pushed?;
		if let Some(trades) = rebuilt {
			self.trades = trades;
		}
		let Some(decided) = decided else {
			return Err(sp_blockchain::Error::Application(
				"extrinsic guard: pass 1 made no decision".into(),
			));
		};
		if let (Some(lent), Some(market)) = (&lent, &caches.market) {
			self.shared.observe(Stage::Lend, lent.took);
			if self.lend_verdict(hash, lent, market, enforce) {
				return Ok(GuardOutcome::Skipped);
			}
		}
		let (post_prices, adds) = lent.map(|l| (l.prices, l.adds)).unzip();
		let post_prices = post_prices.flatten();

		let (mark, cand, plan, post) = match decided {
			Pass1::Commit {
				mark,
				index,
				judgement,
				candidate,
				resync,
			} => {
				match mark {
					Some(m) => self.events.commit(m),
					None => self.events.invalidate(),
				}
				if resync {
					self.shared.count_resync();
				}
				self.record(hash, index, &judgement, candidate, stage_us, resync);
				if post_prices.is_some() {
					self.prices = post_prices;
				}
				self.local.merge(adds.unwrap_or_default());
				return Ok(GuardOutcome::Pushed);
			}
			Pass1::Candidate(read) => {
				let CandidateRead { mark, cand, plan, post } = *read;
				(mark, cand, plan, post)
			}
		};

		let pre_and_judge = self.shared.worst_case(Stage::Pre) + self.shared.worst_case(Stage::Judge);
		let judgement = if self.budget.fits(Instant::now(), pre_and_judge) {
			let t0 = Instant::now();
			let read = {
				let iso = bb.isolated();
				let t = transport::ApiTransport::new(&iso, parent, number);
				catch_unwind(AssertUnwindSafe(|| {
					let mut pf = Prefetch::new(&t, PRE);
					pf.settle(|p| (read_point(p, PRE, &plan), read_oracle(p, PRE, &plan, &self.oracle)))
				}))
				.unwrap_or_else(|_| Err("panicked".into()))
			};
			let pre_took = t0.elapsed();
			self.shared.observe(Stage::Pre, pre_took);
			stage_us.pre = pre_took.as_micros() as u64;
			self.budget.spend(pre_took);
			match read {
				Ok((pre, oracle)) => {
					self.oracle.extend(oracle);
					let t1 = Instant::now();
					let cx = GuardCtx {
						protocol: &caches.protocol,
						contracts: &caches.contracts,
						atoken_of: &caches.atoken_of,
						thresholds: self.shared.config.thresholds,
						committed_trades: &self.trades,
					};
					let j = catch_unwind(AssertUnwindSafe(|| {
						judge::judge(&cand, &plan, &pre, &post, &self.oracle, &cx, &self.acc)
					}))
					.unwrap_or_else(|_| {
						Judgement::without_detection(
							Verdict::Inconclusive(InconclusiveReason::GuardPanic),
							cand.flows.signer,
						)
					});
					let judge_took = t1.elapsed();
					self.shared.observe(Stage::Judge, judge_took);
					stage_us.judge = judge_took.as_micros() as u64;
					self.budget.spend(judge_took);
					j
				}
				Err(e) => {
					log::warn!(target: LOG_TARGET, "pre-state reads failed: {e}");
					Judgement::without_detection(
						Verdict::Inconclusive(InconclusiveReason::DecodeFailure),
						cand.flows.signer,
					)
				}
			}
		} else if enforce {
			// Rolled back already: it stays in the pool and is judged in a later block.
			self.shared.count_stop();
			return Ok(GuardOutcome::Stop);
		} else {
			Judgement::without_detection(Verdict::Inconclusive(InconclusiveReason::Budget), cand.flows.signer)
		};
		if self.budget.newly_exhausted() {
			self.shared.count_budget_exhausted();
		}

		if let (Verdict::Inconclusive(InconclusiveReason::DecodeGap), Some(d)) = (judgement.verdict, &cand.delta) {
			log::warn!(
				target: LOG_TARGET,
				"decode gap in {hash:?}: unbalanced {:?}, undecodable {:?}",
				d.unbalanced_assets(),
				d.undecodable,
			);
		}
		if enforce && judgement.verdict.blocks() {
			let held = self.held(&judgement);
			let summary = held.summary.clone();
			lock(&self.shared.holds).hold(*hash, held);
			self.record(hash, Some(cand.ext_index), &judgement, true, stage_us, false);
			self.shared.audit(shadow::audit(
				"hold",
				hash,
				self.number(),
				summary,
				serde_json::json!({ "pools": judgement.pools.iter().map(|p| p.pool.key()).collect::<Vec<_>>() }),
			));
			self.shared.update_gauges();
			return Ok(GuardOutcome::Skipped);
		}
		if self.payout_verdict(hash, &judgement, age, enforce) {
			return Ok(GuardOutcome::Skipped);
		}

		if !self.budget.fits(Instant::now(), self.shared.worst_case(Stage::Repush)) {
			self.shared.count_stop();
			return Ok(GuardOutcome::Stop);
		}
		let t2 = Instant::now();
		let repushed = bb.push(xt);
		let repush_took = t2.elapsed();
		self.shared.observe(Stage::Repush, repush_took);
		stage_us.repush = repush_took.as_micros() as u64;
		self.budget.spend(repush_took);
		if let Err(e) = repushed {
			self.events.invalidate();
			return Err(e);
		}
		self.events.commit(mark);
		self.acc.commit(&judgement);
		if post_prices.is_some() {
			self.prices = post_prices;
		}
		self.local.merge(adds.unwrap_or_default());
		self.trades.extend(cand.flows.trades.iter().cloned());
		self.record(hash, Some(cand.ext_index), &judgement, true, stage_us, false);
		Ok(GuardOutcome::Pushed)
	}
}

/// Keep the shared caches fresh and prune holds as blocks are imported. Runs on a blocking
/// thread: a cache load is a few hundred storage reads and EVM calls. With the monitor on, the
/// same thread judges, so a block is judged before the observer has learned from it.
pub async fn run_maintenance<C, B, P>(client: Arc<C>, pool: Arc<P>, shared: Arc<Shared>)
where
	B: sc_client_api::Backend<Block>,
	C: sc_client_api::BlockchainEvents<Block>
		+ sc_client_api::StorageProvider<Block, B>
		+ sc_client_api::BlockBackend<Block>
		+ ProvideRuntimeApi<Block>
		+ CallApiAt<Block>
		+ sp_blockchain::HeaderBackend<Block>,
	C::Api: BlockBuilderApi<Block> + EthereumRuntimeRPCApi<Block>,
	P: sc_transaction_pool_api::TransactionPool<Block = Block, Hash = H256>,
{
	use futures::{FutureExt, StreamExt};

	let refresh = |hash: H256, number: u32| {
		let t = transport::ClientTransport::<C, B>::new(&client);
		shared.refresh(cache::load(&t, hash, number));
		if let Some(c) = shared.caches.get() {
			log::info!(
				target: LOG_TARGET,
				"caches loaded at #{number}: {} stable pools, {} xyk pools, {} erc20 contracts, {} aTokens, \
				 {} money-market reserves, {} watched contracts",
				c.protocol.stable_pools.len(), c.protocol.xyk_accounts.len(), c.contracts.len(), c.atoken_of.len(),
				c.market.as_ref().map_or(0, |m| m.reserves.len()),
				c.market.as_ref().map_or(0, |m| m.roots.len()),
			);
		}
	};
	let observe = |hash: H256, number: u32| {
		// ponytail: the block that enacts a runtime upgrade is read with the new runtime's layout;
		// key by the parent's version if that one block ever matters.
		let layout = client
			.runtime_version_at(hash, sp_core::traits::CallContext::Onchain)
			.ok()
			.and_then(|v| shared.event_layout(&*client, hash, v.spec_version));
		let t = transport::ClientTransport::<C, B>::new(&client).with_layout(layout);
		if catch_unwind(AssertUnwindSafe(|| lending::observe_block(&shared, &t, hash, number))).is_err() {
			log::error!(target: LOG_TARGET, "lending observer panicked at #{number}");
		}
	};
	let info = client.info();
	refresh(info.best_hash, info.best_number);
	observe(info.best_hash, info.best_number);

	let monitor = shared
		.config
		.monitor
		.then(|| CerebroGuard::new(client.clone(), shared.clone()));
	let step = |hash: H256, number: u32| {
		if let Some(guard) = &monitor {
			monitor::replay(guard, &*pool, hash);
		}
		observe(hash, number);
	};
	let mut arrivals = match &monitor {
		Some(_) => pool.import_notification_stream().boxed(),
		None => futures::stream::pending().boxed(),
	}
	.fuse();
	let mut imports = client.import_notification_stream();
	loop {
		futures::select! {
			n = imports.next() => {
				let Some(n) = n else { break };
				if !n.is_new_best {
					continue;
				}
				let number = *sp_runtime::traits::Header::number(&n.header);
				if shared.caches.due(number, shared.config.cache_refresh) {
					refresh(n.hash, number);
				}
				shared.prune(number, |h| pool.ready_transaction(h).is_some());
				// After a reorganisation the blocks under the new best one were never best when imported.
				for b in n.tree_route.iter().flat_map(|r| r.enacted()) {
					step(b.hash, b.number);
				}
				step(n.hash, number);
			},
			arrived = arrivals.next() => {
				let (Some(guard), Some(_)) = (&monitor, arrived) else { continue };
				while arrivals.next().now_or_never().flatten().is_some() {}
				monitor::pending(guard, &*pool);
			},
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	pub(super) fn config(mode: GuardMode) -> GuardConfig {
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
			ban_seconds: 1800,
			lending: LendingConfig::off(),
			outside: Default::default(),
		}
	}

	fn shared(mode: GuardMode) -> Shared {
		Shared::new(config(mode), None, None)
	}

	fn shared_outside(mode: GuardMode, outside: Action) -> Shared {
		let mut config = config(mode);
		config.lending.screen.ceilings.outside = outside;
		Shared::new(config, None, None)
	}

	fn recorded(name: &str, monitor: Option<&'static str>) -> String {
		let dir = std::env::temp_dir().join(format!("cerebro-guard-{name}-{}", std::process::id()));
		let shared = Shared::new(config(GuardMode::Shadow), Some(&dir), None);
		let mut session = Session::new(&shared, ctx(Duration::from_secs(2)), Effective::Run { enforce: false });
		session.monitor = monitor;
		let clean = Judgement::without_detection(Verdict::Allow(judge::AllowReason::Clean), None);

		session.record(
			&H256::repeat_byte(3),
			Some(2),
			&clean,
			false,
			StageMicros::default(),
			false,
		);

		let lines = std::fs::read_to_string(dir.join("cerebro-guard").join("shadow.jsonl")).unwrap();
		std::fs::remove_dir_all(&dir).unwrap();
		lines
	}

	#[test]
	fn session_should_record_clean_judgement_under_its_source_when_started_by_the_monitor() {
		let lines = recorded("monitor", Some("block"));
		let record: serde_json::Value = serde_json::from_str(lines.trim_end()).unwrap();

		assert_eq!(record["mode"], "block");
		assert_eq!(record["verdict"], "allow");
		assert_eq!(record["reason"], "clean");
		assert_eq!(record["number"], 100);
		assert_eq!(record["index"], 2);
		assert_eq!(record["would_hold"], false);
	}

	#[test]
	fn session_should_not_record_clean_judgement_when_proposing() {
		assert_eq!(recorded("proposal", None), "");
	}

	// Guards behaviour that predates the monitor: a record-only session names what it would do.
	#[test]
	fn lend_verdict_should_record_would_hold_and_keep_the_transaction_when_not_enforcing() {
		use cerebro_core::lending::{Action, Finding, Gain, GainSource, Zone};

		let dir = std::env::temp_dir().join(format!("cerebro-guard-would-hold-{}", std::process::id()));
		let shared = Shared::new(config(GuardMode::Shadow), Some(&dir), None);
		let session = Session::new(&shared, ctx(Duration::from_secs(2)), Effective::Run { enforce: false });
		let lent = lending::Lent {
			findings: vec![Finding::Gain {
				account: [7; 32],
				source: GainSource::Payout,
				gain: Gain {
					gain: 20_000.0,
					stake: 0.0,
				},
				zone: Zone::Alarming,
				position: None,
			}],
			prices: None,
			adds: Default::default(),
			action: Action::Hold,
			actor: Some([9; 32]),
			age: None,
			took: Duration::ZERO,
		};

		let kept_out = session.lend_verdict(&H256::repeat_byte(3), &lent, &Default::default(), false);

		let lines = std::fs::read_to_string(dir.join("cerebro-guard").join("audit.jsonl")).unwrap();
		std::fs::remove_dir_all(&dir).unwrap();
		let record: serde_json::Value = serde_json::from_str(lines.trim_end()).unwrap();
		assert!(!kept_out);
		assert_eq!(record["action"], "would_hold");
		assert_eq!(record["block"], 100);
		assert_eq!(lock(&shared.stats).counters["lend:would_hold:gain"], 1);
	}

	#[test]
	fn guard_config_should_enable_monitor_when_flag_is_set() {
		let off = <Cli as clap::Parser>::parse_from(["node"]);
		let on = <Cli as clap::Parser>::parse_from(["node", "--cerebro-guard-monitor"]);

		assert!(!GuardConfig::from_cli(&off.guard, 1800).unwrap().monitor);
		assert!(GuardConfig::from_cli(&on.guard, 1800).unwrap().monitor);
	}

	fn ctx(deadline_in: Duration) -> GuardContext<Block> {
		GuardContext {
			parent_hash: H256::repeat_byte(1),
			parent_number: 99,
			deadline: Instant::now() + deadline_in,
		}
	}

	#[test]
	fn session_should_return_stop_when_cutoff_leaves_no_time_to_repush() {
		let now = Instant::now();
		let budget = Budget::new(
			now,
			now + Duration::from_millis(100),
			Some(Duration::from_millis(30)),
			None,
		);

		assert!(budget.fits(now, Duration::from_millis(60)));
		assert!(!budget.fits(now + Duration::from_millis(60), Stage::Repush.seed()));
		assert!(!budget.fits(now, Duration::from_millis(70)));
	}

	#[derive(clap::Parser)]
	struct Cli {
		#[command(flatten)]
		guard: CerebroGuardCli,
	}

	#[test]
	fn guard_config_should_hold_on_any_pool_leak_when_flags_are_unset() {
		let cli = <Cli as clap::Parser>::parse_from(["node"]);
		let config = GuardConfig::from_cli(&cli.guard, 1800).unwrap();
		let th = config.thresholds;

		assert_eq!(config.mode, GuardMode::Hold);
		assert_eq!(th.min_usd, Usd6(i128::MAX));
		assert_eq!(th.min_block_usd, Usd6(i128::MAX));
		assert_eq!(th.min_pool_leak, Usd6::ZERO);
		assert_eq!(th.min_block_pool_leak, Usd6::ZERO);
		assert_eq!(th.pool_leak_epsilon_bps, 0);
	}

	#[test]
	fn budget_should_default_to_quarter_reserve_and_no_cap_when_unset() {
		let now = Instant::now();
		let mut budget = Budget::new(now, now + Duration::from_millis(1000), None, None);

		assert_eq!(budget.cutoff, now + Duration::from_millis(750));
		budget.spend(Duration::from_secs(10));
		assert!(!budget.exhausted());
	}

	#[test]
	fn budget_should_be_exhausted_when_spent_reaches_cap() {
		let now = Instant::now();
		let mut budget = Budget::new(
			now,
			now + Duration::from_millis(1000),
			None,
			Some(Duration::from_millis(300)),
		);

		budget.spend(Duration::from_millis(299));
		assert!(!budget.exhausted());
		budget.spend(Duration::from_millis(1));
		assert!(budget.exhausted());
		assert!(budget.newly_exhausted());
		assert!(!budget.newly_exhausted());
	}

	#[test]
	fn session_should_not_share_prices_or_budget_when_proposal_is_abandoned() {
		let shared = shared(GuardMode::Shadow);
		let mut abandoned = Session::new(&shared, ctx(Duration::from_secs(2)), Effective::Run { enforce: false });
		abandoned.budget.spend(Duration::from_secs(1));
		abandoned.trades.push(Trade {
			asset_in: 0,
			amount_in: 1,
			asset_out: 5,
			amount_out: 1,
			router: false,
		});
		abandoned.acc.signer_gain.insert([1; 32], Usd6::ONE);
		drop(abandoned);

		let fresh = Session::new(&shared, ctx(Duration::from_secs(2)), Effective::Run { enforce: false });

		assert!(fresh.trades.is_empty());
		assert!(fresh.acc.signer_gain.is_empty());
		assert_eq!(fresh.budget.spent, Duration::ZERO);
		assert!(!fresh.oracle.has_decimals(10));
	}

	#[test]
	fn hold_mode_should_push_unchecked_when_caches_are_not_loaded() {
		assert_eq!(
			effective(GuardMode::Hold, &Readiness::NotReady("caches not loaded".into())),
			Effective::Unsupported
		);
		assert_eq!(
			effective(GuardMode::Shadow, &Readiness::NotReady("caches not loaded".into())),
			Effective::Unsupported
		);
	}

	#[test]
	fn hold_mode_should_downgrade_when_runtime_version_is_unreadable() {
		let shared = shared(GuardMode::Hold);
		let readiness = Readiness::Unsupported("runtime version: unavailable".into());

		let eff = effective(GuardMode::Hold, &readiness);
		*lock(&shared.state) = RuntimeState {
			readiness,
			chain_spec_version: 452,
			effective: eff,
		};

		assert_eq!(eff, Effective::Unsupported);
		assert!(shared.is_downgraded(&lock(&shared.state)));
	}

	#[test]
	fn hold_mode_should_enforce_when_ready() {
		assert_eq!(
			effective(GuardMode::Hold, &Readiness::Ready),
			Effective::Run { enforce: true }
		);
		assert_eq!(
			effective(GuardMode::Shadow, &Readiness::Ready),
			Effective::Run { enforce: false }
		);
	}

	#[test]
	fn stage_stats_should_use_seed_when_samples_are_few() {
		let mut st = StageStats::default();
		for _ in 0..STAGE_MIN_SAMPLES - 1 {
			st.push(Duration::from_micros(10));
		}
		assert_eq!(st.worst_case(Duration::from_millis(25)), Duration::from_millis(25));

		st.push(Duration::from_micros(900));
		assert_eq!(st.worst_case(Duration::from_millis(25)), Duration::from_micros(900));
	}

	fn bare(call: hydradx_runtime::RuntimeCall) -> Vec<u8> {
		hydradx_runtime::HydraUncheckedExtrinsic::new_bare(call).encode()
	}

	#[test]
	fn always_include_should_match_unsigned_liquidation() {
		let call = hydradx_runtime::RuntimeCall::Liquidation(pallet_liquidation::Call::liquidate {
			collateral_asset: 5,
			debt_asset: 10,
			user: Default::default(),
			debt_to_cover: 1,
			route: Default::default(),
		});

		assert!(always_include(&bare(call)));
	}

	#[test]
	fn always_include_should_match_expiring_unsigned_liquidation() {
		let call = hydradx_runtime::RuntimeCall::Liquidation(pallet_liquidation::Call::submit_liquidation {
			pool: Default::default(),
			collateral_asset: 5,
			debt_asset: 10,
			user: Default::default(),
			debt_to_cover: 1,
			route: Default::default(),
			priority: 0,
			valid_until: 100,
		});

		assert!(always_include(&bare(call)));
	}

	#[test]
	fn always_include_should_match_liquidation_when_it_comes_from_a_mainnet_block() {
		// Block 18,618,792, runtime 465.
		let xt = hex_literal::hex!(
			"7501054c031b02e051683b5cfac5929c25e84adb26ecf87b3870000000de0000006cbfa5d0e357e991e942a7a9a9b60f7bc9c973c2
			 0018908c17795800000000000000000004027000000070000000de0000000500000000000000a9191c01"
		);

		assert!(always_include(&xt));
	}

	#[test]
	fn always_include_should_not_match_other_unsigned_calls() {
		let call = hydradx_runtime::RuntimeCall::Liquidation(pallet_liquidation::Call::set_borrowing_contract {
			contract: Default::default(),
		});

		assert!(!always_include(&bare(call)));
	}

	#[test]
	fn always_include_should_not_match_when_bytes_do_not_decode() {
		assert!(!always_include(&[0xff, 0x00, 0x01]));
	}

	#[test]
	fn cerebro_guard_session_should_be_send() {
		fn assert_send<T: Send>() {}
		assert_send::<Session<'static>>();
		assert_send::<Box<dyn GuardSession<Block, crate::service::ParachainClient, H256> + Send>>();
	}

	fn degraded_delay(action: Action, state: cerebro_core::lending::QuoteState) -> lending::Lent {
		use cerebro_core::lending::{Finding, OutsideQuote, Side, Zone};

		lending::Lent {
			findings: vec![Finding::Outside {
				user: [9; 20],
				reserve: [1; 20],
				side: Side::Collateral,
				amount: 1.0,
				oracle: 140.0,
				quote: OutsideQuote {
					usd: 100.0,
					state,
					age_secs: 900,
					observed_at: Some(1_797_621_382),
				},
				zone: Zone::Suspicious,
			}],
			prices: None,
			adds: Default::default(),
			action,
			actor: Some([9; 32]),
			age: None,
			took: Duration::ZERO,
		}
	}

	#[test]
	fn refetch_should_be_signalled_when_monitor_would_defer() {
		use cerebro_core::lending::QuoteState;
		use futures::FutureExt;

		let shared = shared_outside(GuardMode::Shadow, Action::Hold);
		let session = Session::new(&shared, ctx(Duration::from_secs(2)), Effective::Run { enforce: false });

		let kept_out = session.lend_verdict(
			&H256::repeat_byte(3),
			&degraded_delay(Action::Defer, QuoteState::Degraded),
			&Default::default(),
			false,
		);

		assert!(!kept_out);
		let counters = lock(&shared.stats).counters.clone();
		assert_eq!(counters.get("outside:refetch:signalled"), Some(&1));
		assert_eq!(counters.get("lend:would_defer:outside"), Some(&1));
		assert!(shared.refetch.notified().now_or_never().is_some());
	}

	#[test]
	fn refetch_should_not_block_judgement_when_requested() {
		use cerebro_core::lending::QuoteState;
		use futures::FutureExt;

		let shared = shared_outside(GuardMode::Hold, Action::Hold);
		let session = Session::new(&shared, ctx(Duration::from_secs(2)), Effective::Run { enforce: true });
		let hash = H256::repeat_byte(4);

		let started = Instant::now();
		let kept_out = session.lend_verdict(
			&hash,
			&degraded_delay(Action::Defer, QuoteState::Degraded),
			&Default::default(),
			true,
		);

		assert!(kept_out);
		assert!(started.elapsed() < Duration::from_secs(1));
		assert_eq!(lock(&shared.deferrals).age(&hash.0, 100), Some(0));
		assert!(shared.refetch.notified().now_or_never().is_some());
	}

	#[test]
	fn refetch_should_not_be_signalled_when_the_delay_does_not_rest_on_a_degraded_quote() {
		use cerebro_core::lending::QuoteState;
		use futures::FutureExt;

		let shared = shared_outside(GuardMode::Hold, Action::Hold);
		let session = Session::new(&shared, ctx(Duration::from_secs(2)), Effective::Run { enforce: true });

		for (i, lent) in [
			degraded_delay(Action::Defer, QuoteState::Fresh),
			degraded_delay(Action::Hold, QuoteState::Degraded),
			degraded_delay(Action::Flag, QuoteState::Degraded),
		]
		.iter()
		.enumerate()
		{
			session.lend_verdict(&H256::repeat_byte(10 + i as u8), lent, &Default::default(), true);
		}

		assert_eq!(lock(&shared.stats).counters.get("outside:refetch:signalled"), None);
		assert!(shared.refetch.notified().now_or_never().is_none());
	}

	#[test]
	fn refetch_should_not_be_signalled_when_outside_rule_may_only_flag() {
		use cerebro_core::lending::QuoteState;
		use futures::FutureExt;

		let shared = shared_outside(GuardMode::Hold, Action::Flag);
		let session = Session::new(&shared, ctx(Duration::from_secs(2)), Effective::Run { enforce: true });

		session.lend_verdict(
			&H256::repeat_byte(5),
			&degraded_delay(Action::Defer, QuoteState::Degraded),
			&Default::default(),
			true,
		);

		assert_eq!(lock(&shared.stats).counters.get("outside:refetch:signalled"), None);
		assert!(shared.refetch.notified().now_or_never().is_none());
	}

	#[test]
	fn guard_config_should_default_outside_rule_to_hold_on_coingecko() {
		let cli = <Cli as clap::Parser>::parse_from(["node"]);

		let config = GuardConfig::from_cli(&cli.guard, 1800).unwrap();

		let screen = config.lending.screen;
		assert_eq!(screen.ceilings.outside, Action::Hold);
		assert_eq!(screen.limits.outside_margin, 1.3);
		assert_eq!(
			screen.windows,
			cerebro_hydration::quotes::Windows {
				fresh_secs: 720,
				max_age_secs: 1_800,
			}
		);
		assert_eq!(config.outside, outside::OutsideConfig::default());
	}

	#[test]
	fn guard_config_should_take_outside_flags_when_they_are_given() {
		let cli = <Cli as clap::Parser>::parse_from([
			"node",
			"--cerebro-guard-lend-outside",
			"flag",
			"--cerebro-guard-outside-margin",
			"1.5",
			"--cerebro-guard-outside-interval-secs",
			"300",
			"--cerebro-guard-outside-fresh-secs",
			"400",
			"--cerebro-guard-outside-max-age-secs",
			"900",
			"--cerebro-guard-outside-refetch-secs",
			"120",
		]);

		let config = GuardConfig::from_cli(&cli.guard, 1800).unwrap();

		assert_eq!(config.lending.screen.ceilings.outside, Action::Flag);
		assert_eq!(config.lending.screen.limits.outside_margin, 1.5);
		assert_eq!(
			(
				config.lending.screen.windows.fresh_secs,
				config.lending.screen.windows.max_age_secs
			),
			(400, 900)
		);
		assert_eq!(
			(config.outside.interval, config.outside.refetch),
			(Duration::from_secs(300), Some(Duration::from_secs(120)))
		);
	}

	#[test]
	fn start_should_fail_when_feed_name_is_unknown() {
		let cli = <Cli as clap::Parser>::parse_from(["node", "--cerebro-guard-outside-feed", "nope"]);

		assert_eq!(
			GuardConfig::from_cli(&cli.guard, 1800).err().as_deref(),
			Some("unknown --cerebro-guard-outside-feed nope")
		);
	}

	#[test]
	fn start_should_fail_when_margin_or_windows_are_out_of_order() {
		for args in [
			&["--cerebro-guard-outside-margin", "1.0"][..],
			&["--cerebro-guard-outside-margin", "NaN"],
			&["--cerebro-guard-outside-interval-secs", "0"],
			&["--cerebro-guard-outside-interval-secs", "800"],
			&["--cerebro-guard-outside-fresh-secs", "1800"],
			&["--cerebro-guard-outside-refetch-secs", "0"],
		] {
			let cli = <Cli as clap::Parser>::parse_from(std::iter::once("node").chain(args.iter().copied()));

			assert!(GuardConfig::from_cli(&cli.guard, 1800).is_err(), "{args:?}");
		}
	}

	#[test]
	fn start_should_fail_when_given_map_file_is_invalid() {
		let path = std::env::temp_dir().join(format!("cerebro-bad-map-{}.json", std::process::id()));
		std::fs::write(&path, "{ not json").unwrap();
		let bad = <Cli as clap::Parser>::parse_from(["node", "--cerebro-guard-outside-map", path.to_str().unwrap()]);
		let missing =
			<Cli as clap::Parser>::parse_from(["node", "--cerebro-guard-outside-map", "/nonexistent/map.json"]);

		let bad = GuardConfig::from_cli(&bad.guard, 1800);
		std::fs::remove_file(&path).unwrap();

		assert!(bad.err().is_some_and(|e| e.starts_with("--cerebro-guard-outside-map ")));
		assert!(GuardConfig::from_cli(&missing.guard, 1800).is_err());
	}
}
