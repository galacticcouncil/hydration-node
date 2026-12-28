//! The money-market screen inside the guard: its configuration, the call made for every
//! transaction of a block being built, and the observer of imported blocks.

use super::hold::Held;
use super::outside::{self, OutsideConfig};
use super::{lock, shadow, Session, Shared, Stage};
use cerebro_core::accounts::ProtocolAccounts;
use cerebro_core::lending::{
	gain_zone, health_zone, settle, Action, Ceilings, Finding, Gain, GainSource, Limits, QuoteState, Zone,
};
use cerebro_hydration::decode::RawDebtLeg;
use cerebro_hydration::guard::{Candidate, Judgement, POST};
use cerebro_hydration::mm::{self, Local, Market, ScreenCfg, Screened, Tx};
use cerebro_hydration::quotes::Windows;
use cerebro_hydration::Transport;
use sp_core::H256;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum RuleAction {
	Off,
	Flag,
	Defer,
	Hold,
}

impl From<RuleAction> for Action {
	fn from(a: RuleAction) -> Self {
		match a {
			RuleAction::Off => Action::Off,
			RuleAction::Flag => Action::Flag,
			RuleAction::Defer => Action::Defer,
			RuleAction::Hold => Action::Hold,
		}
	}
}

#[derive(Debug, Clone, clap::Args)]
pub struct LendingCli {
	/// Most the guard does when a plain call rewrites configuration of a contract the money
	/// market's prices depend on. `flag` records it, `defer` leaves it out of this node's blocks
	/// for a few blocks and judges it again, `hold` leaves it out until an operator releases it.
	#[arg(long, value_enum, default_value_t = RuleAction::Hold)]
	pub cerebro_guard_lend_config: RuleAction,

	/// Most the guard does when a transaction moves a money-market price away from what the
	/// price's other witnesses say.
	#[arg(long, value_enum, default_value_t = RuleAction::Hold)]
	pub cerebro_guard_lend_price: RuleAction,

	/// Most the guard does when a borrow or a withdrawal leaves a position that is healthy only
	/// by the money market's own oracle.
	#[arg(long, value_enum, default_value_t = RuleAction::Hold)]
	pub cerebro_guard_lend_health: RuleAction,

	/// Most the guard does when borrows take a large share of a reserve's free liquidity.
	#[arg(long, value_enum, default_value_t = RuleAction::Hold)]
	pub cerebro_guard_lend_flow: RuleAction,

	/// Most the guard does when an account under watch sends funds off the chain.
	#[arg(long, value_enum, default_value_t = RuleAction::Hold)]
	pub cerebro_guard_lend_exit: RuleAction,

	/// Most the guard does when a transaction takes far more than was put in for it: debt beyond
	/// what its collateral is worth by any other price, or funds out of a pallet account.
	#[arg(long, value_enum, default_value_t = RuleAction::Hold)]
	pub cerebro_guard_gain: RuleAction,

	/// Dollars such a gain must reach to be suspicious.
	#[arg(long, default_value_t = 1_000.0)]
	pub cerebro_guard_gain_suspect_usd: f64,

	/// Dollars such a gain must reach to be alarming.
	#[arg(long, default_value_t = 10_000.0)]
	pub cerebro_guard_gain_alarm_usd: f64,

	/// Blocks a deferred transaction is left out before it is judged again.
	#[arg(long, default_value_t = 3)]
	pub cerebro_guard_defer_blocks: u32,

	/// Blocks after which a deferral ends for good.
	#[arg(long, default_value_t = 20)]
	pub cerebro_guard_defer_max_blocks: u32,

	/// Hold a transaction whose deferral ended with nothing learned. By default it is included.
	#[arg(long)]
	pub cerebro_guard_defer_expiry_holds: bool,

	/// Blocks of sampled oracle answers a price is compared with.
	#[arg(long, default_value_t = 600)]
	pub cerebro_guard_lend_history_blocks: u32,

	/// Blocks over which borrows from one reserve are added up.
	#[arg(long, default_value_t = 100)]
	pub cerebro_guard_lend_flow_blocks: u32,

	/// Blocks an account stays under watch after a finding.
	#[arg(long, default_value_t = 1200)]
	pub cerebro_guard_lend_watch_blocks: u32,

	/// Record every measurement of the lending rules, not only findings.
	#[arg(long)]
	pub cerebro_guard_lend_record_clear: bool,

	/// Most the guard does when a borrow or a withdrawal leaves debt against a reserve the money
	/// market prices in the borrower's favour, by the margin or more, against a price from outside
	/// the chain. `off` also stops fetching outside prices; an operator's price keeps working.
	#[arg(long, value_enum, default_value_t = RuleAction::Hold)]
	pub cerebro_guard_lend_outside: RuleAction,

	/// Ratio between the oracle's and an outside price from which a leg is off.
	#[arg(long, default_value_t = 1.3)]
	pub cerebro_guard_outside_margin: f64,

	/// Seconds between scheduled fetches of outside prices.
	#[arg(long, default_value_t = 600)]
	pub cerebro_guard_outside_interval_secs: u64,

	/// Age in seconds below which an outside price may stop a transaction.
	#[arg(long, default_value_t = 720)]
	pub cerebro_guard_outside_fresh_secs: u64,

	/// Age in seconds from which an outside price is ignored.
	#[arg(long, default_value_t = 1800)]
	pub cerebro_guard_outside_max_age_secs: u64,

	/// JSON map from money-market reserves to each feed's ids, replacing the built-in map. Unlike
	/// that one, which applies on mainnet only, a given map applies on any chain. Reread before each
	/// fetch.
	#[arg(long)]
	pub cerebro_guard_outside_map: Option<PathBuf>,

	/// Price only the reserves the map names. Otherwise a reserve the map lacks is looked up by the
	/// contract its token is bridged from, and the id found is taken when its price is within 10% of
	/// the oracle's.
	#[arg(long)]
	pub cerebro_guard_outside_map_only: bool,

	/// Where outside prices come from. A key is read from the environment, never from a flag:
	/// `COINGECKO_PRO_API_KEY` or `COINGECKO_DEMO_API_KEY`.
	#[arg(long, default_value = "coingecko")]
	pub cerebro_guard_outside_feed: String,

	/// Shortest gap in seconds between fetches asked for by delayed transactions. Defaults to what
	/// the feed's plan allows.
	#[arg(long)]
	pub cerebro_guard_outside_refetch_secs: Option<u64>,
}

/// The outside-price settings, checked: the feed is known, the margin above 1, the windows in
/// order and a given map file readable.
pub fn outside_config(cli: &LendingCli) -> Result<OutsideConfig, String> {
	if !outside::known(&cli.cerebro_guard_outside_feed) {
		return Err(format!(
			"unknown --cerebro-guard-outside-feed {}",
			cli.cerebro_guard_outside_feed
		));
	}
	let margin = cli.cerebro_guard_outside_margin;
	if !(margin.is_finite() && margin > 1.0) {
		return Err(format!(
			"--cerebro-guard-outside-margin {margin} must be a number above 1"
		));
	}
	let (interval, fresh, max_age) = (
		cli.cerebro_guard_outside_interval_secs,
		cli.cerebro_guard_outside_fresh_secs,
		cli.cerebro_guard_outside_max_age_secs,
	);
	if !(0 < interval && interval <= fresh && fresh < max_age) {
		return Err(format!(
			"outside price windows must keep 0 < interval ({interval}) <= fresh ({fresh}) < max age ({max_age})"
		));
	}
	if cli.cerebro_guard_outside_refetch_secs == Some(0) {
		return Err("--cerebro-guard-outside-refetch-secs must be above 0".into());
	}
	if let Some(path) = &cli.cerebro_guard_outside_map {
		outside::read_map(path, &cli.cerebro_guard_outside_feed)
			.map_err(|e| format!("--cerebro-guard-outside-map {e}"))?;
	}
	Ok(OutsideConfig {
		feed: cli.cerebro_guard_outside_feed.clone(),
		map: cli.cerebro_guard_outside_map.clone(),
		automap: !cli.cerebro_guard_outside_map_only,
		interval: Duration::from_secs(interval),
		refetch: cli.cerebro_guard_outside_refetch_secs.map(Duration::from_secs),
	})
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LendingConfig {
	pub screen: ScreenCfg,
	pub defer_blocks: u32,
	pub defer_max_blocks: u32,
	pub expiry_holds: bool,
}

impl LendingConfig {
	pub fn from_cli(cli: &LendingCli) -> Self {
		Self {
			screen: ScreenCfg {
				ceilings: Ceilings {
					config: cli.cerebro_guard_lend_config.into(),
					price: cli.cerebro_guard_lend_price.into(),
					health: cli.cerebro_guard_lend_health.into(),
					flow: cli.cerebro_guard_lend_flow.into(),
					exit: cli.cerebro_guard_lend_exit.into(),
					gain: cli.cerebro_guard_gain.into(),
					outside: cli.cerebro_guard_lend_outside.into(),
				},
				limits: Limits {
					gain_suspect_usd: cli.cerebro_guard_gain_suspect_usd,
					gain_alarm_usd: cli.cerebro_guard_gain_alarm_usd,
					outside_margin: cli.cerebro_guard_outside_margin,
					..Limits::default()
				},
				history_window: cli.cerebro_guard_lend_history_blocks,
				flow_window: cli.cerebro_guard_lend_flow_blocks,
				watch_blocks: cli.cerebro_guard_lend_watch_blocks,
				report_clear: cli.cerebro_guard_lend_record_clear,
				windows: Windows {
					fresh_secs: cli.cerebro_guard_outside_fresh_secs,
					max_age_secs: cli.cerebro_guard_outside_max_age_secs,
				},
			},
			defer_blocks: cli.cerebro_guard_defer_blocks,
			defer_max_blocks: cli.cerebro_guard_defer_max_blocks,
			expiry_holds: cli.cerebro_guard_defer_expiry_holds,
		}
	}

	/// No lending rule runs.
	#[cfg(test)]
	pub fn off() -> Self {
		let off = Action::Off;
		Self {
			screen: ScreenCfg {
				ceilings: Ceilings {
					config: off,
					price: off,
					health: off,
					flow: off,
					exit: off,
					gain: off,
					outside: off,
				},
				limits: Limits::default(),
				history_window: 0,
				flow_window: 0,
				watch_blocks: 0,
				report_clear: false,
				windows: Windows {
					fresh_secs: 720,
					max_age_secs: 1_800,
				},
			},
			defer_blocks: 0,
			defer_max_blocks: 0,
			expiry_holds: false,
		}
	}
}

/// The screen for one transaction of the block being built.
pub struct LendCtx<'a> {
	pub shared: &'a Shared,
	pub market: &'a Market,
	pub protocol: &'a ProtocolAccounts,
	/// What the transactions kept in this block so far added.
	pub local: &'a Local,
	pub number: u32,
	/// The oracle's answers right before the transaction, when the session knows them.
	pub before: Option<&'a [Option<f64>]>,
	/// Blocks since the transaction was first deferred.
	pub age: Option<u32>,
}

pub struct Lent {
	pub findings: Vec<Finding>,
	/// The oracle's answers after the transaction, when the screen read them.
	pub prices: Option<Vec<Option<f64>>>,
	pub action: Action,
	pub actor: Option<[u8; 32]>,
	/// What the transaction adds to the block's [`Local`] if it is kept.
	pub adds: Local,
	pub age: Option<u32>,
	pub took: Duration,
}

impl LendCtx<'_> {
	pub fn screen<T: Transport>(&self, t: &T, cand: &Candidate, legs: &[RawDebtLeg]) -> Option<Lent> {
		let cfg = &self.shared.config.lending;
		let started = Instant::now();
		let tx = Tx {
			number: self.number,
			delta: cand.delta.as_ref()?,
			legs,
			actor: cand.flows.signer,
			hops: &cand.flows.transfers,
			kept: self.local,
			before: self.before,
			clock: Instant::now(),
			deferred: self.age.is_some(),
		};
		let (Screened { findings, prices }, adds) = {
			let watch = lock(&self.shared.watch);
			(
				mm::screen(t, H256(POST), self.market, &tx, &watch, &cfg.screen),
				mm::adds(t, H256(POST), self.market, &tx, &watch, self.protocol, &cfg.screen),
			)
		};
		let action = settle(
			cfg.screen.ceilings.decide(&findings),
			self.age,
			cfg.defer_max_blocks,
			cfg.expiry_holds,
		);
		Some(Lent {
			findings,
			prices,
			action,
			actor: cand.flows.signer,
			adds,
			age: self.age,
			took: started.elapsed(),
		})
	}
}

/// The rules with a finding outside the clear zone; with none, the rules that measured.
fn rules(findings: &[Finding]) -> BTreeSet<&'static str> {
	let found: BTreeSet<_> = findings
		.iter()
		.filter(|f| f.zone() > Zone::Clear)
		.map(Finding::rule)
		.collect();
	if found.is_empty() {
		findings.iter().map(Finding::rule).collect()
	} else {
		found
	}
}

/// What the judged candidate took from pallet accounts, as the gain rule sees it.
fn payout_finding(j: &Judgement, cfg: &ScreenCfg) -> Option<Finding> {
	let out = j.outflow.filter(|_| cfg.ceilings.gain != Action::Off)?;
	let gain = Gain {
		gain: out.gain.to_dollars(),
		stake: out.stake.to_dollars(),
	};
	let zone = gain_zone(&gain, &cfg.limits);
	(zone > Zone::Clear || cfg.report_clear).then_some(Finding::Gain {
		account: out.to.or(j.signer).unwrap_or_default(),
		source: GainSource::Payout,
		gain,
		zone,
		position: None,
	})
}

/// A delay that rests on a degraded outside quote asks for a fresh one.
fn asks_refetch(lent: &Lent, ceilings: &Ceilings) -> bool {
	lent.action == Action::Defer
		&& ceilings.outside >= Action::Defer
		&& lent.findings.iter().any(|f| {
			matches!(
				f,
				Finding::Outside {
					quote,
					zone: Zone::Suspicious,
					..
				} if quote.state == QuoteState::Degraded
			)
		})
}

fn worst(findings: &[Finding]) -> String {
	findings
		.iter()
		.max_by_key(|f| f.zone())
		.map(mm::brief)
		.unwrap_or_default()
}

impl Session<'_> {
	/// Record what the screen found and act on it. True when the transaction stays out of the
	/// block; the caller has rolled it back already.
	pub(super) fn lend_verdict(&self, hash: &H256, lent: &Lent, market: &Market, enforce: bool) -> bool {
		let shared = self.shared;
		let cfg = &shared.config.lending;
		let number = self.number();
		if lent.findings.is_empty() {
			return false;
		}
		lock(&shared.watch).note(&lent.findings, lent.actor, number, &cfg.screen);
		if asks_refetch(lent, &cfg.screen.ceilings) {
			shared.signal_refetch();
		}
		let label = match (lent.action, enforce) {
			(Action::Hold, true) => "hold",
			(Action::Defer, true) => "defer",
			(Action::Hold, false) => "would_hold",
			(Action::Defer, false) => "would_defer",
			(Action::Flag, _) => "flag",
			(Action::Off, _) => "measure",
		};
		for rule in rules(&lent.findings) {
			shared.bump(format!("lend:{label}:{rule}"));
		}
		let summary = worst(&lent.findings);
		shared.audit(shadow::audit(
			label,
			hash,
			number,
			summary.clone(),
			serde_json::json!({
				"actor": lent.actor.map(|a| shadow::hex(&a)),
				"deferredFor": lent.age,
				"lendUs": lent.took.as_micros() as u64,
				"findings": lent.findings.iter().map(|f| mm::describe(f, market)).collect::<Vec<_>>(),
			}),
		));
		match label {
			"hold" => {
				lock(&shared.holds).hold(
					*hash,
					Held {
						signer: lent.actor,
						first_seen_block: number,
						first_seen_unix_ms: shadow::unix_ms(),
						net_usd: 0.0,
						pool_leak_usd: 0.0,
						assets: vec![],
						pools: vec![],
						summary,
					},
				);
				lock(&shared.deferrals).forget(&hash.0);
				shared.update_gauges();
				true
			}
			"defer" => {
				lock(&shared.deferrals).defer(hash.0, number, cfg.defer_blocks);
				true
			}
			_ => false,
		}
	}
}

impl Session<'_> {
	/// Act on what the judged candidate took from pallet accounts. True when it stays out of the
	/// block.
	pub(super) fn payout_verdict(&self, hash: &H256, j: &Judgement, age: Option<u32>, enforce: bool) -> bool {
		let cfg = &self.shared.config.lending;
		let Some(finding) = payout_finding(j, &cfg.screen) else {
			return false;
		};
		let findings = vec![finding];
		let lent = Lent {
			action: settle(
				cfg.screen.ceilings.decide(&findings),
				age,
				cfg.defer_max_blocks,
				cfg.expiry_holds,
			),
			findings,
			prices: None,
			actor: j.signer,
			adds: Local::default(),
			age,
			took: Duration::ZERO,
		};
		// The finding names no reserve, so it reads the same without the market.
		self.lend_verdict(hash, &lent, &Market::default(), enforce)
	}
}

/// Feed the watch from an imported block and apply the block-level rules to it.
pub fn observe_block<T: Transport>(shared: &Shared, t: &T, hash: H256, number: u32) {
	let cfg = &shared.config.lending.screen;
	let Some(caches) = shared.caches.get() else { return };
	let (Some(market), true) = (&caches.market, cfg.any()) else {
		return;
	};
	let started = Instant::now();
	let prices = mm::oracle_prices(t, market, hash);
	let snap = lock(&shared.watch).snapshot(market, &prices, number, cfg, Instant::now());
	let obs = mm::observe(t, hash, number, market, &caches.protocol, prices, &snap, cfg);
	if !obs.findings.is_empty() {
		for rule in rules(&obs.findings) {
			shared.bump(format!("lend:observe:{rule}"));
		}
		shared.audit(shadow::audit(
			"observe",
			&hash,
			number,
			worst(&obs.findings),
			serde_json::json!({
				"findings": obs.findings.iter().map(|f| mm::describe(f, market)).collect::<Vec<_>>(),
			}),
		));
	}
	lock(&shared.watch).apply(obs, market, cfg);
	shared.observe(Stage::Observe, started.elapsed());
	probe(shared, t, market, hash, number);
}

/// Report the health of the accounts an operator asked about, by every witness, at this block.
fn probe<T: Transport>(shared: &Shared, t: &T, market: &Market, hash: H256, number: u32) {
	let users = std::mem::take(&mut *lock(&shared.probes));
	if users.is_empty() {
		return;
	}
	let cfg = &shared.config.lending.screen;
	let prices = mm::oracle_prices(t, market, hash);
	let views = {
		let w = lock(&shared.watch);
		let quotes = w.quotes.views(Instant::now(), &cfg.windows);
		w.views(market, &prices, number, cfg, &quotes)
	};
	for user in users {
		let position = mm::user_config(t, market, user, hash)
			.and_then(|config| mm::position(t, market, user, config, &views, hash));
		let Some(position) = position else {
			continue;
		};
		let health = position.health();
		let finding = Finding::Health {
			user: user.0,
			zone: health_zone(&health, &cfg.limits),
			health,
			position: position.clone(),
		};
		shared.bump(format!("lend:probe:{}", finding.zone().as_str()));
		shared.audit(shadow::audit(
			"probe",
			&hash,
			number,
			mm::brief(&finding),
			serde_json::json!({
				"finding": mm::describe(&finding, market),
				"collateral": position.collateral.len(),
				"debt": position.debt.len(),
			}),
		));
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use cerebro_core::value::Usd6;
	use cerebro_hydration::guard::{AllowReason, Outflow, Verdict};

	const SENDER: [u8; 32] = [9; 32];
	const PAID: [u8; 32] = [7; 32];

	fn judged(gain: f64, stake: f64, to: Option<[u8; 32]>) -> Judgement {
		let mut j = Judgement::without_detection(Verdict::Allow(AllowReason::Clean), Some(SENDER));
		j.outflow = Some(Outflow {
			gain: Usd6::from_dollars(gain),
			stake: Usd6::from_dollars(stake),
			to,
		});
		j
	}

	fn gain_at(action: Action) -> ScreenCfg {
		let mut cfg = LendingConfig::off().screen;
		cfg.ceilings.gain = action;
		cfg
	}

	fn payout(account: [u8; 32], gain: f64, stake: f64, zone: Zone) -> Finding {
		Finding::Gain {
			account,
			source: GainSource::Payout,
			gain: Gain { gain, stake },
			zone,
			position: None,
		}
	}

	#[test]
	fn payout_finding_should_be_alarming_when_gain_from_pallet_accounts_exceeds_what_was_put_in() {
		assert_eq!(
			payout_finding(&judged(50_000.0, 100.0, Some(PAID)), &gain_at(Action::Hold)),
			Some(payout(PAID, 50_000.0, 100.0, Zone::Alarming))
		);
	}

	#[test]
	fn payout_finding_should_name_the_sender_when_no_account_is_left_better_off() {
		assert_eq!(
			payout_finding(&judged(5_000.0, 0.0, None), &gain_at(Action::Flag)),
			Some(payout(SENDER, 5_000.0, 0.0, Zone::Suspicious))
		);
	}

	#[test]
	fn payout_finding_should_be_none_when_gain_is_a_small_share_of_what_was_put_in() {
		assert_eq!(
			payout_finding(&judged(50_000.0, 490_000.0, Some(PAID)), &gain_at(Action::Hold)),
			None
		);
	}

	#[test]
	fn payout_finding_should_be_none_when_rule_is_off() {
		assert_eq!(
			payout_finding(&judged(50_000.0, 100.0, Some(PAID)), &gain_at(Action::Off)),
			None
		);
	}
}
