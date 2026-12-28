//! Money-market screens that don't take the market's own oracle at its word. Each rule weighs the
//! oracle's answer against witnesses that fail in different ways (the oracle's own recent answers,
//! an AMM price, a price from outside the chain) and reports a zone.

use crate::EvmAddress;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Zone {
	Clear,
	Suspicious,
	Alarming,
}

impl Zone {
	pub fn as_str(self) -> &'static str {
		match self {
			Zone::Clear => "clear",
			Zone::Suspicious => "suspicious",
			Zone::Alarming => "alarming",
		}
	}
}

/// What the guard does about a transaction, least to most severe. `Flag` only records it; `Defer`
/// leaves it out of the block for now and judges it again later.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Action {
	Off,
	Flag,
	Defer,
	Hold,
}

impl Zone {
	pub fn action(self) -> Action {
		match self {
			Zone::Clear => Action::Off,
			Zone::Suspicious => Action::Defer,
			Zone::Alarming => Action::Hold,
		}
	}
}

/// One reserve's price as each witness sees it, in USD per whole token.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PriceView {
	pub oracle: f64,
	/// Lowest and highest oracle answer over the look-back window, the current one excluded.
	pub hist: Option<(f64, f64)>,
	pub pool: Option<f64>,
	pub outside: Option<f64>,
	/// `outside` came from the automatic feed, not from an operator.
	pub outside_from_feed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limits {
	/// Oracle steps below this ratio are routine.
	pub step_ignore: f64,
	/// A witness within this ratio of the new price confirms it.
	pub step_confirm: f64,
	/// A witness beyond this ratio contradicts it.
	pub step_far: f64,
	/// A single step beyond this ratio is alarming unless a witness confirms it.
	pub step_impossible: f64,
	pub health_suspect: f64,
	pub health_alarm: f64,
	/// Below this, the oracle's own history is enough to alarm.
	pub health_extreme: f64,
	/// Share of a reserve's free liquidity one transaction may take.
	pub flow_tx_share: f64,
	/// Share of a reserve's free liquidity all borrows of the window may take.
	pub flow_window_share: f64,
	/// Reserves one account may borrow from within the window.
	pub flow_breadth: usize,
	/// Gains below this many dollars are ignored.
	pub gain_suspect_usd: f64,
	pub gain_alarm_usd: f64,
	/// A gain is judged as a share of what was put in for it.
	pub gain_suspect_ratio: f64,
	pub gain_alarm_ratio: f64,
	/// An outside price this far from the oracle's, in the borrower's favour, contradicts it.
	pub outside_margin: f64,
	/// Dollars a transfer from a watched account must reach to put its recipient under watch.
	pub taint_usd: f64,
}

impl Default for Limits {
	fn default() -> Self {
		Self {
			step_ignore: 1.05,
			step_confirm: 1.05,
			step_far: 1.3,
			step_impossible: 3.0,
			health_suspect: 0.9,
			health_alarm: 0.5,
			health_extreme: 0.01,
			flow_tx_share: 0.25,
			flow_window_share: 0.5,
			flow_breadth: 5,
			gain_suspect_usd: 1_000.0,
			gain_alarm_usd: 10_000.0,
			gain_suspect_ratio: 0.2,
			gain_alarm_ratio: 1.0,
			outside_margin: 1.3,
			taint_usd: 1_000.0,
		}
	}
}

/// How far apart two prices are, as a ratio of at least 1. A missing or non-positive price is
/// infinitely far from anything.
pub fn spread(a: f64, b: f64) -> f64 {
	if a > 0.0 && b > 0.0 {
		(a / b).max(b / a)
	} else {
		f64::INFINITY
	}
}

/// Judge an oracle answer that moved from `prev` to `v.oracle`.
pub fn price_step_zone(prev: f64, v: &PriceView, l: &Limits) -> Zone {
	let step = spread(v.oracle, prev);
	if step < l.step_ignore {
		return Zone::Clear;
	}
	let confirms = [v.pool, v.outside]
		.iter()
		.flatten()
		.any(|w| spread(v.oracle, *w) < l.step_confirm);
	// A feed's quote can be minutes old. Behind a real crash it would hold the very update that lets
	// liquidations through, so it may confirm a step but never contradict one.
	let contradicts = [v.pool, v.outside.filter(|_| !v.outside_from_feed)]
		.iter()
		.flatten()
		.any(|w| spread(v.oracle, *w) >= l.step_far);
	// A real crash must reach liquidations, however large the step.
	if confirms && !contradicts {
		return Zone::Clear;
	}
	let outside_history = v
		.hist
		.is_some_and(|(lo, hi)| v.oracle > hi * l.step_far || v.oracle < lo / l.step_far);
	if step >= l.step_impossible || (contradicts && outside_history) {
		return Zone::Alarming;
	}
	Zone::Suspicious
}

#[derive(Clone, Debug, PartialEq)]
pub struct Leg {
	pub reserve: EvmAddress,
	/// Whole tokens.
	pub amount: f64,
	/// Liquidation threshold as a fraction; unused for debt.
	pub threshold: f64,
	pub price: PriceView,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Position {
	pub collateral: Vec<Leg>,
	pub debt: Vec<Leg>,
}

/// A position's health factor under each witness's prices. A witness that can't price all of the
/// collateral has no opinion.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Health {
	pub oracle: f64,
	pub hist: Option<f64>,
	pub pool: Option<f64>,
	pub outside: Option<f64>,
}

type Witness = fn(&PriceView) -> Option<f64>;

/// Each witness's lowest and highest price of a reserve.
const WITNESSES: [(Witness, Witness); 3] = [
	(|p| p.hist.map(|h| h.0), |p| p.hist.map(|h| h.1)),
	(|p| p.pool, |p| p.pool),
	(|p| p.outside, |p| p.outside),
];

impl Position {
	/// Collateral and debt in USD: collateral at the lower of the oracle's and the witness's price,
	/// debt at the higher. `None` when the witness can't price all of the collateral.
	fn sides(
		&self,
		low: impl Fn(&PriceView) -> Option<f64>,
		high: impl Fn(&PriceView) -> Option<f64>,
		weight: impl Fn(&Leg) -> f64,
	) -> Option<(f64, f64)> {
		if self.collateral.iter().any(|c| low(&c.price).is_none()) {
			return None;
		}
		let covered: f64 = self
			.collateral
			.iter()
			.map(|c| c.amount * weight(c) * low(&c.price).map_or(c.price.oracle, |p| p.min(c.price.oracle)))
			.sum();
		let owed: f64 = self
			.debt
			.iter()
			.map(|d| d.amount * high(&d.price).map_or(d.price.oracle, |p| p.max(d.price.oracle)))
			.sum();
		// An empty sum is -0.0, which reads as a negative amount in a record.
		Some((covered + 0.0, owed + 0.0))
	}

	fn boxed(&self, low: impl Fn(&PriceView) -> Option<f64>, high: impl Fn(&PriceView) -> Option<f64>) -> Option<f64> {
		let (covered, owed) = self.sides(low, high, |c| c.threshold)?;
		Some(if owed > 0.0 { covered / owed } else { f64::INFINITY })
	}

	/// Debt beyond the full value of the collateral, by history or an outside price, whichever sees
	/// less of it. The pool price can be the oracle's own source: it stands in for history only
	/// when there is none. `None` when no witness can price the collateral.
	pub fn uncovered(&self) -> Option<Gain> {
		self.uncovered_by().map(|(gain, _)| gain)
	}

	/// [`Position::uncovered`] and the witness that set it: `history`, `pool` or `outside`.
	pub fn uncovered_by(&self) -> Option<(Gain, &'static str)> {
		let [hist, pool, outside] = WITNESSES.each_ref().map(|(low, high)| {
			self.sides(low, high, |_| 1.0).map(|(covered, owed)| Gain {
				gain: (owed - covered).max(0.0),
				stake: covered,
			})
		});
		let by_history = hist.map(|g| (g, "history")).or(pool.map(|g| (g, "pool")));
		[by_history, outside.map(|g| (g, "outside"))]
			.into_iter()
			.flatten()
			.min_by(|a, b| a.0.gain.total_cmp(&b.0.gain))
	}

	pub fn health(&self) -> Health {
		let own = |p: &PriceView| Some(p.oracle);
		Health {
			oracle: self.boxed(own, own).unwrap_or(f64::INFINITY),
			hist: self.boxed(|p| p.hist.map(|h| h.0), |p| p.hist.map(|h| h.1)),
			pool: self.boxed(|p| p.pool, |p| p.pool),
			outside: self.boxed(|p| p.outside, |p| p.outside),
		}
	}
}

/// Judge a position the market itself considers healthy.
pub fn health_zone(h: &Health, l: &Limits) -> Zone {
	if h.oracle < 1.0 {
		return Zone::Clear;
	}
	let witnesses = [h.hist, h.pool, h.outside];
	let alarms = witnesses.iter().flatten().filter(|x| **x < l.health_alarm).count();
	// The pool price can be the oracle's own source, so it never clears what history flags.
	if alarms >= 2 || h.hist.is_some_and(|x| x < l.health_extreme) {
		return Zone::Alarming;
	}
	if witnesses.iter().flatten().any(|x| *x < l.health_suspect) {
		return Zone::Suspicious;
	}
	Zone::Clear
}

/// Value taken with nothing behind it, in USD.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Gain {
	pub gain: f64,
	/// What was put in for it: the collateral behind a debt, or what a payout was paid for with.
	pub stake: f64,
}

pub fn gain_zone(g: &Gain, l: &Limits) -> Zone {
	let beyond = |usd: f64, ratio: f64| g.gain >= usd && g.gain >= ratio * g.stake;
	if beyond(l.gain_alarm_usd, l.gain_alarm_ratio) {
		Zone::Alarming
	} else if beyond(l.gain_suspect_usd, l.gain_suspect_ratio) {
		Zone::Suspicious
	} else {
		Zone::Clear
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GainSource {
	/// Debt in the money market beyond what its collateral is worth.
	Debt,
	/// Funds out of a pallet-owned account.
	Payout,
}

impl GainSource {
	pub fn as_str(self) -> &'static str {
		match self {
			GainSource::Debt => "uncovered_debt",
			GainSource::Payout => "pallet_payout",
		}
	}
}

/// What one borrow takes from a reserve, counted in tokens only.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Flow {
	pub tx_share: f64,
	pub window_share: f64,
	/// Reserves the borrower drew from within the window, this one included.
	pub breadth: usize,
}

/// How far an outside price can be trusted when it is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuoteState {
	/// May stop a transaction.
	Fresh,
	/// May delay a transaction once, never stop one.
	Degraded,
	Expired,
	Missing,
}

impl QuoteState {
	pub fn as_str(self) -> &'static str {
		match self {
			QuoteState::Fresh => "fresh",
			QuoteState::Degraded => "degraded",
			QuoteState::Expired => "expired",
			QuoteState::Missing => "missing",
		}
	}
}

/// A price from outside the chain as one judgement reads it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OutsideQuote {
	pub usd: f64,
	pub state: QuoteState,
	pub age_secs: u64,
	/// When the provider says it observed the price, in UNIX seconds.
	pub observed_at: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
	Collateral,
	Debt,
}

impl Side {
	pub fn as_str(self) -> &'static str {
		match self {
			Side::Collateral => "collateral",
			Side::Debt => "debt",
		}
	}
}

/// Judge one leg of a position with debt against an outside price. The leg is off when the oracle
/// favours the borrower by the margin or more: collateral priced too high, debt too low.
pub fn outside_zone(side: Side, oracle: f64, q: &OutsideQuote, deferred: bool, l: &Limits) -> Zone {
	let favours = match side {
		Side::Collateral => oracle > q.usd,
		Side::Debt => oracle < q.usd,
	};
	if !favours || spread(oracle, q.usd) < l.outside_margin {
		return Zone::Clear;
	}
	match q.state {
		QuoteState::Fresh => Zone::Alarming,
		// Judged again after the delay, the transaction goes by the other rules alone: an outage
		// costs one delay and can never become a hold.
		QuoteState::Degraded if !deferred => Zone::Suspicious,
		_ => Zone::Clear,
	}
}

/// Quantities alone never alarm: a large honest borrower looks the same.
pub fn flow_zone(f: &Flow, l: &Limits) -> Zone {
	if f.tx_share >= l.flow_tx_share || f.window_share >= l.flow_window_share || f.breadth >= l.flow_breadth {
		Zone::Suspicious
	} else {
		Zone::Clear
	}
}

#[derive(Clone, Debug, PartialEq)]
pub enum Finding {
	/// A pool transaction changed configuration of a contract the market's prices depend on.
	ConfigWrite { contract: EvmAddress, slot: [u8; 32] },
	PriceStep {
		reserve: EvmAddress,
		prev: f64,
		view: PriceView,
		zone: Zone,
	},
	Health {
		user: EvmAddress,
		health: Health,
		zone: Zone,
		/// The position as the rule priced it.
		position: Position,
	},
	Flow {
		reserve: EvmAddress,
		user: EvmAddress,
		flow: Flow,
		zone: Zone,
	},
	/// An account under watch sends funds off the chain.
	Exit { account: crate::AccountId },
	/// A transaction took far more than was put in for it.
	Gain {
		account: crate::AccountId,
		source: GainSource,
		gain: Gain,
		zone: Zone,
		/// The position behind an uncovered debt.
		position: Option<Position>,
	},
	/// A leg of a position with debt is priced in the borrower's favour against a price from
	/// outside the chain.
	Outside {
		user: EvmAddress,
		reserve: EvmAddress,
		side: Side,
		/// Whole tokens.
		amount: f64,
		oracle: f64,
		quote: OutsideQuote,
		zone: Zone,
	},
}

impl Finding {
	pub fn zone(&self) -> Zone {
		match self {
			Finding::ConfigWrite { .. } | Finding::Exit { .. } => Zone::Alarming,
			Finding::PriceStep { zone, .. }
			| Finding::Health { zone, .. }
			| Finding::Flow { zone, .. }
			| Finding::Gain { zone, .. }
			| Finding::Outside { zone, .. } => *zone,
		}
	}

	pub fn rule(&self) -> &'static str {
		match self {
			Finding::ConfigWrite { .. } => "config_write",
			Finding::PriceStep { .. } => "price_step",
			Finding::Health { .. } => "health",
			Finding::Flow { .. } => "flow",
			Finding::Exit { .. } => "exit",
			Finding::Gain { .. } => "gain",
			Finding::Outside { .. } => "outside",
		}
	}
}

pub fn worst(findings: &[Finding]) -> Zone {
	findings.iter().map(Finding::zone).max().unwrap_or(Zone::Clear)
}

/// The most each rule may do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ceilings {
	pub config: Action,
	pub price: Action,
	pub health: Action,
	pub flow: Action,
	pub exit: Action,
	pub gain: Action,
	pub outside: Action,
}

impl Ceilings {
	pub fn of(&self, f: &Finding) -> Action {
		match f {
			Finding::ConfigWrite { .. } => self.config,
			Finding::PriceStep { .. } => self.price,
			Finding::Health { .. } => self.health,
			Finding::Flow { .. } => self.flow,
			Finding::Exit { .. } => self.exit,
			Finding::Gain { .. } => self.gain,
			Finding::Outside { .. } => self.outside,
		}
	}

	/// Each finding asks for what its zone calls for, capped by its rule's ceiling; the most
	/// severe request wins.
	pub fn decide(&self, findings: &[Finding]) -> Action {
		findings
			.iter()
			.map(|f| f.zone().action().min(self.of(f)))
			.max()
			.unwrap_or(Action::Off)
	}
}

/// Transactions left out of blocks for now, by hash → (block first deferred at, first block they
/// may be judged again).
#[derive(Clone, Debug, Default)]
pub struct Deferrals {
	open: HashMap<[u8; 32], (u32, u32)>,
}

impl Deferrals {
	/// Keep `tx` out of blocks before `number + blocks`.
	pub fn defer(&mut self, tx: [u8; 32], number: u32, blocks: u32) {
		let until = number.saturating_add(blocks);
		self.open.entry(tx).or_insert((number, until)).1 = until;
	}

	pub fn is_deferred(&self, tx: &[u8; 32], number: u32) -> bool {
		self.open.get(tx).is_some_and(|(_, until)| number < *until)
	}

	/// Blocks since `tx` was first deferred.
	pub fn age(&self, tx: &[u8; 32], number: u32) -> Option<u32> {
		self.open.get(tx).map(|(first, _)| number.saturating_sub(*first))
	}

	pub fn forget(&mut self, tx: &[u8; 32]) -> bool {
		self.open.remove(tx).is_some()
	}

	/// Forget transactions that left the pool, once `linger` blocks have passed since they were
	/// first deferred: a block that included one can still be abandoned, and the transaction then
	/// comes back to be judged with the age it had.
	pub fn retain(&mut self, number: u32, linger: u32, in_pool: impl Fn(&[u8; 32]) -> bool) {
		self.open
			.retain(|tx, (first, _)| in_pool(tx) || number < first.saturating_add(linger));
	}

	pub fn len(&self) -> usize {
		self.open.len()
	}

	pub fn is_empty(&self) -> bool {
		self.open.is_empty()
	}
}

/// A deferral that has lasted `max_blocks` without the evidence changing ends one way or the
/// other: the transaction is held, or let through with a record.
pub fn settle(action: Action, age: Option<u32>, max_blocks: u32, expiry_holds: bool) -> Action {
	match (action, age) {
		(Action::Defer, Some(age)) if age >= max_blocks => {
			if expiry_holds {
				Action::Hold
			} else {
				Action::Flag
			}
		}
		_ => action,
	}
}

/// Oracle answers per reserve, one sample per block, newest last.
#[derive(Clone, Debug, Default)]
pub struct History {
	samples: BTreeMap<EvmAddress, VecDeque<(u32, f64)>>,
}

impl History {
	pub fn push(&mut self, block: u32, reserve: EvmAddress, price: f64, keep_blocks: u32) {
		let q = self.samples.entry(reserve).or_default();
		q.push_back((block, price));
		while q.front().is_some_and(|(b, _)| b.saturating_add(keep_blocks) < block) {
			q.pop_front();
		}
	}

	/// Forget what was sampled at `block` or later: that height is being observed again.
	pub fn rewind(&mut self, block: u32) {
		for q in self.samples.values_mut() {
			while q.back().is_some_and(|(b, _)| *b >= block) {
				q.pop_back();
			}
		}
	}

	pub fn last(&self, reserve: &EvmAddress) -> Option<f64> {
		self.last_sample(reserve).map(|(_, p)| p)
	}

	/// The newest answer and the block it was sampled at.
	pub fn last_sample(&self, reserve: &EvmAddress) -> Option<(u32, f64)> {
		self.samples.get(reserve)?.back().copied()
	}

	/// Lowest and highest answer sampled at or after `since`.
	pub fn range(&self, reserve: &EvmAddress, since: u32) -> Option<(f64, f64)> {
		self.samples
			.get(reserve)?
			.iter()
			.filter(|(b, _)| *b >= since)
			.map(|(_, p)| (*p, *p))
			.reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)))
	}
}

/// `(reserve, user, amount)` of one borrow.
pub type Borrow = (EvmAddress, EvmAddress, u128);

/// Borrows per reserve over a rolling window, in token units.
#[derive(Clone, Debug, Default)]
pub struct Flows {
	borrows: VecDeque<(u32, EvmAddress, EvmAddress, u128)>,
}

impl Flows {
	pub fn push(&mut self, block: u32, reserve: EvmAddress, user: EvmAddress, amount: u128, keep_blocks: u32) {
		self.borrows.push_back((block, reserve, user, amount));
		while self
			.borrows
			.front()
			.is_some_and(|(b, ..)| b.saturating_add(keep_blocks) < block)
		{
			self.borrows.pop_front();
		}
	}

	pub fn rewind(&mut self, block: u32) {
		while self.borrows.back().is_some_and(|(b, ..)| *b >= block) {
			self.borrows.pop_back();
		}
	}

	/// What a borrow of `amount` by `user` adds up to, given the reserve's free liquidity right
	/// before it. The window share is taken against what was free before the window's borrows.
	/// `pending` are borrows the window doesn't hold yet.
	pub fn assess(
		&self,
		pending: &[Borrow],
		reserve: &EvmAddress,
		user: &EvmAddress,
		amount: u128,
		available: u128,
		since: u32,
	) -> Flow {
		let recent = || {
			let window = self.borrows.iter().filter(|(b, ..)| *b >= since);
			window
				.map(|(_, r, u, a)| (r, u, a))
				.chain(pending.iter().map(|(r, u, a)| (r, u, a)))
		};
		let earlier = recent()
			.filter(|(r, ..)| *r == reserve)
			.fold(0u128, |sum, (.., a)| sum.saturating_add(*a));
		let mut reserves: BTreeSet<&EvmAddress> = recent().filter(|(_, u, _)| *u == user).map(|(r, ..)| r).collect();
		reserves.insert(reserve);
		let share = |part: u128, whole: u128| if whole == 0 { 0.0 } else { part as f64 / whole as f64 };
		Flow {
			tx_share: share(amount, available),
			window_share: share(earlier.saturating_add(amount), available.saturating_add(earlier)),
			breadth: reserves.len(),
		}
	}
}

/// How writes to a watched contract are told apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RootKind {
	/// Every write is a configuration change (oracle registry, address provider, ACL).
	AllConfig,
	/// A pushed price feed: its round lives in slots 1 to 5, everything else is configuration.
	PriceFeed,
	/// A message receiver: replay flags and its stored price are routine, the rest is not.
	Receiver,
}

const EIP1967_SLOTS: [[u8; 32]; 3] = [
	hex32(b"360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc"),
	hex32(b"b53127684a568b3173ae13b9f8a6016e243e63b6e8ee1178d6a717850b5d6103"),
	hex32(b"a3f0ad74e5423aebfd80d3ef4346578335a9a72aeaee59ff6cb3582b35133d50"),
];

const fn hex32(s: &[u8; 64]) -> [u8; 32] {
	const fn nibble(c: u8) -> u8 {
		match c {
			b'0'..=b'9' => c - b'0',
			_ => c - b'a' + 10,
		}
	}
	let mut out = [0u8; 32];
	let mut i = 0;
	while i < 32 {
		out[i] = (nibble(s[i * 2]) << 4) | nibble(s[i * 2 + 1]);
		i += 1;
	}
	out
}

fn is_zero(word: &[u8; 32]) -> bool {
	word.iter().all(|b| *b == 0)
}

/// A 20-byte value too large to be a counter, a timestamp or a price.
fn looks_like_address(word: &[u8; 32]) -> bool {
	word[..12].iter().all(|b| *b == 0) && word[12..20].iter().any(|b| *b != 0)
}

/// Whether a storage write changes how the contract is configured, as opposed to what it does on
/// every routine call. `pre` and `post` are the slot's values, zero when absent.
pub fn is_config_write(kind: RootKind, slot: &[u8; 32], pre: &[u8; 32], post: &[u8; 32]) -> bool {
	if pre == post {
		return false;
	}
	let plain = slot[..31].iter().all(|b| *b == 0).then_some(slot[31]);
	match kind {
		RootKind::AllConfig => true,
		RootKind::PriceFeed => !matches!(plain, Some(1..=5)),
		// ponytail: layout guessed from one receiver (flag mapping, emitter mapping, price struct);
		// a production list needs each contract's real layout or a fingerprint of its view calls.
		RootKind::Receiver => {
			let flag = {
				let mut one = [0u8; 32];
				one[31] = 1;
				is_zero(pre) && *post == one
			};
			plain.is_some() || EIP1967_SLOTS.contains(slot) || (is_zero(pre) && !flag) || looks_like_address(pre)
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	const SPY: EvmAddress = [1; 20];
	const USDT: EvmAddress = [2; 20];
	const DOT: EvmAddress = [3; 20];
	const USER: EvmAddress = [9; 20];
	const OTHER: EvmAddress = [8; 20];

	fn limits() -> Limits {
		Limits::default()
	}

	fn view(oracle: f64, hist: Option<(f64, f64)>, pool: Option<f64>) -> PriceView {
		PriceView {
			oracle,
			hist,
			pool,
			outside: None,
			outside_from_feed: false,
		}
	}

	fn word(n: u128) -> [u8; 32] {
		let mut w = [0u8; 32];
		w[16..].copy_from_slice(&n.to_be_bytes());
		w
	}

	fn address_word(a: EvmAddress) -> [u8; 32] {
		let mut w = [0u8; 32];
		w[12..].copy_from_slice(&a);
		w
	}

	#[test]
	fn price_step_zone_should_be_alarming_when_incident_price_is_pushed() {
		let v = view(2_000_000_000.0, Some((738.96, 738.96)), Some(740.0));

		assert_eq!(price_step_zone(738.96, &v, &limits()), Zone::Alarming);
	}

	#[test]
	fn price_step_zone_should_be_alarming_when_step_is_impossible_and_no_witness_exists() {
		let v = view(2_000_000_000.0, Some((738.96, 738.96)), None);

		assert_eq!(price_step_zone(738.96, &v, &limits()), Zone::Alarming);
	}

	#[test]
	fn price_step_zone_should_be_clear_when_step_is_routine() {
		let v = view(741.0, Some((735.0, 739.0)), Some(600.0));

		assert_eq!(price_step_zone(738.96, &v, &limits()), Zone::Clear);
	}

	#[test]
	fn price_step_zone_should_be_clear_when_pool_confirms_a_crash() {
		let v = view(200.0, Some((738.0, 739.0)), Some(204.0));

		assert_eq!(price_step_zone(738.96, &v, &limits()), Zone::Clear);
	}

	#[test]
	fn price_step_zone_should_be_suspicious_when_step_is_moderate_and_no_witness_exists() {
		let v = view(850.0, Some((738.0, 739.0)), None);

		assert_eq!(price_step_zone(738.96, &v, &limits()), Zone::Suspicious);
	}

	#[test]
	fn price_step_zone_should_be_alarming_when_pool_and_history_both_contradict() {
		let v = view(1_000.0, Some((738.0, 739.0)), Some(740.0));

		assert_eq!(price_step_zone(738.96, &v, &limits()), Zone::Alarming);
	}

	#[test]
	fn price_step_zone_should_be_suspicious_when_pool_is_near_but_does_not_confirm() {
		let v = view(850.0, Some((738.0, 739.0)), Some(760.0));

		assert_eq!(price_step_zone(738.96, &v, &limits()), Zone::Suspicious);
	}

	#[test]
	fn price_step_zone_should_be_alarming_when_outside_price_contradicts_what_pool_confirms() {
		let v = PriceView {
			oracle: 1_000.0,
			hist: Some((738.0, 739.0)),
			pool: Some(1_000.0),
			outside: Some(739.0),
			outside_from_feed: false,
		};

		assert_eq!(price_step_zone(738.96, &v, &limits()), Zone::Alarming);
	}

	#[test]
	fn price_step_zone_should_be_clear_when_lagging_feed_price_contradicts_what_pool_confirms() {
		let crash = PriceView {
			oracle: 65.0,
			hist: Some((99.0, 101.0)),
			pool: Some(66.0),
			outside: Some(100.0),
			outside_from_feed: true,
		};

		assert_eq!(price_step_zone(100.0, &crash, &limits()), Zone::Clear);
	}

	// Guards behaviour that predates the feed: a witness within reach of the new price clears it.
	#[test]
	fn price_step_zone_should_be_clear_when_feed_price_confirms_and_there_is_no_pool() {
		let v = PriceView {
			oracle: 2_000.0,
			hist: Some((738.0, 739.0)),
			pool: None,
			outside: Some(2_010.0),
			outside_from_feed: true,
		};

		assert_eq!(price_step_zone(738.96, &v, &limits()), Zone::Clear);
	}

	fn incident(pool: Option<f64>) -> Position {
		Position {
			collateral: vec![Leg {
				reserve: SPY,
				amount: 0.01,
				threshold: 0.75,
				price: view(2_000_000_000.0, Some((738.96, 738.96)), pool),
			}],
			debt: vec![Leg {
				reserve: USDT,
				amount: 7_549_262.0,
				threshold: 0.0,
				price: view(1.0, Some((1.0, 1.0)), Some(1.0)),
			}],
		}
	}

	#[test]
	fn health_should_show_incident_position_as_healthy_only_by_oracle() {
		let h = incident(Some(738.96)).health();

		assert!((h.oracle - 1.9869).abs() < 0.0001, "{}", h.oracle);
		assert!((h.hist.unwrap() - 7.34e-7).abs() < 1e-9, "{:?}", h.hist);
		assert_eq!(h.hist, h.pool);
		assert_eq!(h.outside, None);
	}

	#[test]
	fn health_zone_should_be_alarming_when_history_and_pool_agree() {
		assert_eq!(health_zone(&incident(Some(738.96)).health(), &limits()), Zone::Alarming);
	}

	#[test]
	fn health_zone_should_be_alarming_when_history_alone_is_extreme() {
		assert_eq!(health_zone(&incident(None).health(), &limits()), Zone::Alarming);
	}

	fn rallied(pool: Option<f64>) -> Position {
		Position {
			collateral: vec![Leg {
				reserve: DOT,
				amount: 1_000.0,
				threshold: 0.8,
				price: view(10.0, Some((4.0, 10.0)), pool),
			}],
			debt: vec![Leg {
				reserve: USDT,
				amount: 7_000.0,
				threshold: 0.0,
				price: view(1.0, Some((1.0, 1.0)), Some(1.0)),
			}],
		}
	}

	#[test]
	fn health_zone_should_be_suspicious_when_only_history_alarms() {
		let h = rallied(Some(10.0)).health();

		assert_eq!(h.hist, Some(3_200.0 / 7_000.0));
		assert_eq!(h.pool, Some(8_000.0 / 7_000.0));
		assert_eq!(health_zone(&h, &limits()), Zone::Suspicious);
	}

	#[test]
	fn health_zone_should_be_clear_when_all_witnesses_agree_with_oracle() {
		let mut p = rallied(Some(10.0));
		p.collateral[0].price.hist = Some((9.9, 10.0));

		assert_eq!(health_zone(&p.health(), &limits()), Zone::Clear);
	}

	#[test]
	fn health_zone_should_be_clear_when_market_itself_calls_position_unhealthy() {
		let mut p = incident(Some(738.96));
		p.collateral[0].price.oracle = 738.96;

		assert_eq!(health_zone(&p.health(), &limits()), Zone::Clear);
	}

	#[test]
	fn health_should_value_debt_at_its_highest_witness_price() {
		let mut p = rallied(Some(10.0));
		p.collateral[0].price.hist = Some((10.0, 10.0));
		p.debt[0].price = view(1.0, Some((1.0, 2.0)), Some(1.0));

		assert_eq!(p.health().hist, Some(8_000.0 / 14_000.0));
	}

	#[test]
	fn health_should_give_pool_no_opinion_when_a_collateral_has_no_pool_price() {
		let mut p = rallied(Some(10.0));
		p.collateral.push(Leg {
			reserve: SPY,
			amount: 1.0,
			threshold: 0.75,
			price: view(700.0, Some((700.0, 700.0)), None),
		});

		assert_eq!(p.health().pool, None);
	}

	#[test]
	fn health_should_be_infinite_when_there_is_no_debt() {
		let mut p = rallied(Some(10.0));
		p.debt.clear();

		assert_eq!(p.health().oracle, f64::INFINITY);
		assert_eq!(health_zone(&p.health(), &limits()), Zone::Clear);
	}

	#[test]
	fn uncovered_should_be_debt_beyond_collateral_when_witnesses_price_the_incident_position() {
		assert_eq!(
			incident(Some(738.96)).uncovered(),
			Some(Gain {
				gain: 7_549_262.0 - 0.01 * 738.96,
				stake: 0.01 * 738.96,
			})
		);
	}

	#[test]
	fn uncovered_should_follow_history_when_only_the_pool_agrees_with_the_oracle() {
		let by_history = Some(Gain {
			gain: 3_000.0,
			stake: 4_000.0,
		});

		assert_eq!(rallied(Some(10.0)).uncovered(), by_history);
		assert_eq!(rallied(None).uncovered(), by_history);
	}

	#[test]
	fn uncovered_should_follow_the_outside_price_when_it_sees_less_than_history() {
		let mut p = rallied(None);
		p.collateral[0].price.outside = Some(10.0);

		assert_eq!(
			p.uncovered(),
			Some(Gain {
				gain: 0.0,
				stake: 10_000.0,
			})
		);
	}

	#[test]
	fn uncovered_should_follow_the_pool_when_there_is_no_history() {
		let mut p = rallied(Some(5.0));
		p.collateral[0].price.hist = None;

		assert_eq!(
			p.uncovered(),
			Some(Gain {
				gain: 2_000.0,
				stake: 5_000.0,
			})
		);
	}

	#[test]
	fn uncovered_by_should_name_the_witness_that_saw_the_least_debt() {
		let mut by_outside = rallied(None);
		by_outside.collateral[0].price.outside = Some(10.0);
		let mut by_pool = rallied(Some(5.0));
		by_pool.collateral[0].price.hist = None;

		assert_eq!(by_outside.uncovered_by().map(|(_, w)| w), Some("outside"));
		assert_eq!(rallied(None).uncovered_by().map(|(_, w)| w), Some("history"));
		assert_eq!(by_pool.uncovered_by().map(|(_, w)| w), Some("pool"));
	}

	#[test]
	fn uncovered_should_be_positive_zero_when_account_has_no_position() {
		let empty = Position {
			collateral: vec![],
			debt: vec![],
		};

		let g = empty.uncovered().expect("nothing to price");

		assert_eq!((g.gain.to_bits(), g.stake.to_bits()), (0, 0));
	}

	#[test]
	fn uncovered_should_be_none_when_no_witness_prices_the_collateral() {
		let mut p = incident(None);
		p.collateral[0].price.hist = None;

		assert_eq!(p.uncovered(), None);
	}

	#[test]
	fn gain_zone_should_be_alarming_when_gain_exceeds_what_was_put_in() {
		let many_times = Gain {
			gain: 400_000.0,
			stake: 7.39,
		};
		let as_much_again = Gain {
			gain: 50_000.0,
			stake: 50_000.0,
		};

		assert_eq!(gain_zone(&many_times, &limits()), Zone::Alarming);
		assert_eq!(gain_zone(&as_much_again, &limits()), Zone::Alarming);
	}

	#[test]
	fn gain_zone_should_be_suspicious_when_gain_is_a_large_share_of_what_was_put_in() {
		let half = Gain {
			gain: 50_000.0,
			stake: 100_000.0,
		};
		let below_alarm_floor = Gain {
			gain: 9_999.0,
			stake: 0.0,
		};

		assert_eq!(gain_zone(&half, &limits()), Zone::Suspicious);
		assert_eq!(gain_zone(&below_alarm_floor, &limits()), Zone::Suspicious);
	}

	#[test]
	fn gain_zone_should_be_clear_when_gain_is_small_or_a_small_share_of_what_was_put_in() {
		let small = Gain {
			gain: 999.0,
			stake: 0.0,
		};
		let tenth = Gain {
			gain: 50_000.0,
			stake: 500_000.0,
		};

		assert_eq!(gain_zone(&small, &limits()), Zone::Clear);
		assert_eq!(gain_zone(&tenth, &limits()), Zone::Clear);
	}

	#[test]
	fn flows_should_add_up_window_share_when_reserve_is_drained_in_steps() {
		let mut flows = Flows::default();
		flows.push(100, USDT, OTHER, 400, 50);
		flows.push(101, USDT, OTHER, 300, 50);

		let f = flows.assess(&[], &USDT, &USER, 200, 300, 90);

		assert_eq!(
			f,
			Flow {
				tx_share: 200.0 / 300.0,
				window_share: 0.9,
				breadth: 1
			}
		);
		assert_eq!(flow_zone(&f, &limits()), Zone::Suspicious);
	}

	#[test]
	fn flows_should_count_breadth_when_one_account_borrows_from_many_reserves() {
		let mut flows = Flows::default();
		for (i, reserve) in [SPY, DOT, [4; 20], [5; 20]].into_iter().enumerate() {
			flows.push(100 + i as u32, reserve, USER, 1, 50);
		}

		let f = flows.assess(&[], &USDT, &USER, 1, 1_000_000, 90);

		assert_eq!(f.breadth, 5);
		assert_eq!(flow_zone(&f, &limits()), Zone::Suspicious);
	}

	#[test]
	fn flows_should_count_pending_borrows_when_the_window_does_not_hold_them_yet() {
		let mut flows = Flows::default();
		flows.push(100, USDT, OTHER, 100, 50);
		let pending = [(USDT, OTHER, 400), (DOT, USER, 1)];

		let f = flows.assess(&pending, &USDT, &USER, 100, 500, 90);

		assert_eq!(
			f,
			Flow {
				tx_share: 0.2,
				window_share: 0.6,
				breadth: 2
			}
		);
	}

	#[test]
	fn flows_should_be_clear_when_borrow_is_small_against_liquidity() {
		let f = Flows::default().assess(&[], &USDT, &USER, 10, 1_000, 0);

		assert_eq!(
			f,
			Flow {
				tx_share: 0.01,
				window_share: 0.01,
				breadth: 1
			}
		);
		assert_eq!(flow_zone(&f, &limits()), Zone::Clear);
	}

	#[test]
	fn flows_should_forget_borrows_when_window_has_passed() {
		let mut flows = Flows::default();
		flows.push(100, USDT, USER, 900, 50);
		flows.push(200, DOT, USER, 1, 50);

		let f = flows.assess(&[], &USDT, &USER, 10, 1_000, 150);

		assert_eq!(f.window_share, 0.01);
		assert_eq!(f.breadth, 2);
	}

	#[test]
	fn history_should_return_range_when_samples_are_inside_window() {
		let mut h = History::default();
		for (block, price) in [(10, 5.0), (11, 7.0), (12, 6.0)] {
			h.push(block, SPY, price, 100);
		}

		assert_eq!(h.range(&SPY, 11), Some((6.0, 7.0)));
		assert_eq!(h.range(&SPY, 13), None);
		assert_eq!(h.last(&SPY), Some(6.0));
		assert_eq!(h.last_sample(&SPY), Some((12, 6.0)));
		assert_eq!(h.range(&DOT, 0), None);
	}

	#[test]
	fn history_should_drop_samples_when_they_fall_out_of_keep_window() {
		let mut h = History::default();
		h.push(10, SPY, 5.0, 3);
		h.push(14, SPY, 9.0, 3);

		assert_eq!(h.range(&SPY, 0), Some((9.0, 9.0)));
	}

	#[test]
	fn history_should_forget_samples_when_rewound_to_their_height() {
		let mut h = History::default();
		for (block, price) in [(10, 5.0), (11, 7.0), (12, 6.0)] {
			h.push(block, SPY, price, 100);
		}

		h.rewind(11);

		assert_eq!(h.range(&SPY, 0), Some((5.0, 5.0)));
	}

	#[test]
	fn flows_should_forget_borrows_when_rewound_to_their_height() {
		let mut flows = Flows::default();
		flows.push(100, USDT, USER, 100, 50);
		flows.push(101, USDT, USER, 300, 50);

		flows.rewind(101);

		assert_eq!(flows.assess(&[], &USDT, &USER, 100, 800, 0).window_share, 200.0 / 900.0);
	}

	#[test]
	fn is_config_write_should_be_false_when_price_feed_writes_its_round() {
		for slot in 1..=5 {
			assert!(!is_config_write(RootKind::PriceFeed, &word(slot), &word(7), &word(8)));
		}
	}

	#[test]
	fn is_config_write_should_be_true_when_price_feed_changes_owner_check_band_or_pusher() {
		for slot in [0, 8, 9, 10] {
			assert!(is_config_write(RootKind::PriceFeed, &word(slot), &word(7), &word(8)));
		}
	}

	#[test]
	fn is_config_write_should_be_false_when_receiver_sets_replay_flag_or_updates_price() {
		let mapping_slot = [0xf9; 32];

		assert!(!is_config_write(RootKind::Receiver, &mapping_slot, &word(0), &word(1)));
		assert!(!is_config_write(
			RootKind::Receiver,
			&mapping_slot,
			&word(738_962_353_490_000_000_000),
			&word(2_000_000_000_000_000_000_000_000_000)
		));
	}

	#[test]
	fn is_config_write_should_be_true_when_receiver_registers_or_replaces_an_emitter() {
		let mapping_slot = [0x0e; 32];

		assert!(is_config_write(
			RootKind::Receiver,
			&mapping_slot,
			&word(0),
			&address_word([0x0d; 20])
		));
		assert!(is_config_write(
			RootKind::Receiver,
			&mapping_slot,
			&address_word([0x9f; 20]),
			&address_word([0x0d; 20])
		));
	}

	#[test]
	fn is_config_write_should_be_true_when_receiver_changes_plain_or_proxy_slot() {
		assert!(is_config_write(
			RootKind::Receiver,
			&word(5),
			&word(300),
			&word(u32::MAX as u128)
		));
		assert!(is_config_write(
			RootKind::Receiver,
			&EIP1967_SLOTS[0],
			&address_word([1; 20]),
			&address_word([2; 20])
		));
	}

	#[test]
	fn is_config_write_should_be_false_when_value_is_unchanged() {
		assert!(!is_config_write(RootKind::AllConfig, &word(0), &word(7), &word(7)));
		assert!(is_config_write(RootKind::AllConfig, &[0xaa; 32], &word(7), &word(8)));
	}

	fn ceilings(flow: Action, price: Action) -> Ceilings {
		Ceilings {
			config: Action::Hold,
			price,
			health: Action::Hold,
			flow,
			exit: Action::Hold,
			gain: Action::Defer,
			outside: Action::Hold,
		}
	}

	fn step(zone: Zone) -> Finding {
		Finding::PriceStep {
			reserve: SPY,
			prev: 1.0,
			view: PriceView::default(),
			zone,
		}
	}

	#[test]
	fn decide_should_hold_when_alarming_finding_may_hold() {
		assert_eq!(
			ceilings(Action::Defer, Action::Hold).decide(&[step(Zone::Suspicious), step(Zone::Alarming)]),
			Action::Hold
		);
	}

	#[test]
	fn decide_should_defer_when_finding_is_suspicious() {
		assert_eq!(
			ceilings(Action::Defer, Action::Hold).decide(&[step(Zone::Suspicious)]),
			Action::Defer
		);
	}

	#[test]
	fn decide_should_cap_alarming_finding_when_rule_may_only_defer_or_flag() {
		assert_eq!(
			ceilings(Action::Defer, Action::Defer).decide(&[step(Zone::Alarming)]),
			Action::Defer
		);
		assert_eq!(
			ceilings(Action::Defer, Action::Flag).decide(&[step(Zone::Alarming)]),
			Action::Flag
		);
	}

	#[test]
	fn decide_should_do_nothing_when_findings_are_clear_or_absent() {
		assert_eq!(ceilings(Action::Defer, Action::Hold).decide(&[]), Action::Off);
		assert_eq!(
			ceilings(Action::Defer, Action::Hold).decide(&[step(Zone::Clear)]),
			Action::Off
		);
	}

	#[test]
	fn decide_should_follow_gain_ceiling_when_finding_is_a_gain() {
		let gain = Finding::Gain {
			account: [7; 32],
			source: GainSource::Payout,
			gain: Gain {
				gain: 1_000_000.0,
				stake: 0.0,
			},
			zone: Zone::Alarming,
			position: None,
		};

		assert_eq!(gain.rule(), "gain");
		assert_eq!(ceilings(Action::Defer, Action::Hold).decide(&[gain]), Action::Defer);
	}

	fn quote(usd: f64, state: QuoteState) -> OutsideQuote {
		OutsideQuote {
			usd,
			state,
			age_secs: 35,
			observed_at: Some(1_797_622_276),
		}
	}

	#[test]
	fn outside_zone_should_be_alarming_when_fresh_quote_is_below_collateral_oracle_by_the_margin() {
		let q = quote(100.0, QuoteState::Fresh);

		assert_eq!(
			outside_zone(Side::Collateral, 140.0, &q, false, &limits()),
			Zone::Alarming
		);
	}

	#[test]
	fn outside_zone_should_be_alarming_when_fresh_quote_is_above_debt_oracle_by_the_margin() {
		let q = quote(100.0, QuoteState::Fresh);

		assert_eq!(outside_zone(Side::Debt, 70.0, &q, false, &limits()), Zone::Alarming);
	}

	#[test]
	fn outside_zone_should_be_alarming_when_collateral_oracle_is_exactly_at_the_margin() {
		let q = quote(100.0, QuoteState::Fresh);

		assert_eq!(
			outside_zone(Side::Collateral, 130.0, &q, false, &limits()),
			Zone::Alarming
		);
	}

	#[test]
	fn outside_zone_should_be_alarming_when_debt_oracle_is_exactly_at_the_margin() {
		let q = quote(130.0, QuoteState::Fresh);

		assert_eq!(outside_zone(Side::Debt, 100.0, &q, false, &limits()), Zone::Alarming);
	}

	#[test]
	fn outside_zone_should_be_clear_when_difference_is_just_under_the_margin() {
		let q = quote(100.0, QuoteState::Fresh);

		assert_eq!(
			outside_zone(Side::Collateral, 129.99, &q, false, &limits()),
			Zone::Clear
		);
		assert_eq!(outside_zone(Side::Debt, 76.93, &q, false, &limits()), Zone::Clear);
		assert_eq!(outside_zone(Side::Debt, 76.92, &q, false, &limits()), Zone::Alarming);
	}

	#[test]
	fn outside_zone_should_be_suspicious_when_off_quote_is_degraded_and_tx_was_not_deferred() {
		let q = quote(100.0, QuoteState::Degraded);

		assert_eq!(
			outside_zone(Side::Collateral, 140.0, &q, false, &limits()),
			Zone::Suspicious
		);
		assert_eq!(outside_zone(Side::Debt, 70.0, &q, false, &limits()), Zone::Suspicious);
	}

	#[test]
	fn outside_zone_should_be_clear_when_off_quote_is_degraded_and_tx_was_deferred_before() {
		let q = quote(100.0, QuoteState::Degraded);

		assert_eq!(outside_zone(Side::Collateral, 140.0, &q, true, &limits()), Zone::Clear);
	}

	#[test]
	fn outside_zone_should_be_alarming_when_fresh_quote_is_off_and_tx_was_deferred_before() {
		let q = quote(100.0, QuoteState::Fresh);

		assert_eq!(
			outside_zone(Side::Collateral, 140.0, &q, true, &limits()),
			Zone::Alarming
		);
	}

	#[test]
	fn outside_zone_should_be_clear_when_oracle_is_off_in_the_borrowers_disfavour() {
		let q = quote(100.0, QuoteState::Fresh);

		assert_eq!(outside_zone(Side::Collateral, 70.0, &q, false, &limits()), Zone::Clear);
		assert_eq!(outside_zone(Side::Debt, 140.0, &q, false, &limits()), Zone::Clear);
	}

	#[test]
	fn outside_zone_should_be_clear_when_quote_is_missing_or_expired() {
		for state in [QuoteState::Expired, QuoteState::Missing] {
			let q = quote(100.0, state);

			assert_eq!(outside_zone(Side::Collateral, 140.0, &q, false, &limits()), Zone::Clear);
			assert_eq!(outside_zone(Side::Debt, 70.0, &q, false, &limits()), Zone::Clear);
		}
	}

	fn outside(zone: Zone, state: QuoteState) -> Finding {
		Finding::Outside {
			user: USER,
			reserve: DOT,
			side: Side::Collateral,
			amount: 10.0,
			oracle: 140.0,
			quote: quote(100.0, state),
			zone,
		}
	}

	#[test]
	fn decide_should_cap_outside_finding_when_its_ceiling_is_flag() {
		let c = Ceilings {
			outside: Action::Flag,
			..ceilings(Action::Defer, Action::Hold)
		};

		assert_eq!(c.decide(&[outside(Zone::Alarming, QuoteState::Fresh)]), Action::Flag);
		assert_eq!(outside(Zone::Alarming, QuoteState::Fresh).rule(), "outside");
	}

	#[test]
	fn settle_should_keep_independent_hold_when_outside_quote_is_degraded() {
		let c = ceilings(Action::Defer, Action::Hold);
		let health = Finding::Health {
			user: USER,
			health: Health {
				oracle: 2.0,
				hist: Some(0.1),
				pool: Some(0.1),
				outside: None,
			},
			zone: Zone::Alarming,
			position: Position::default(),
		};
		let degraded = outside(Zone::Suspicious, QuoteState::Degraded);

		assert_eq!(settle(c.decide(&[degraded.clone()]), None, 20, true), Action::Defer);
		assert_eq!(
			settle(c.decide(&[degraded.clone(), health.clone()]), None, 20, false),
			Action::Hold
		);
		assert_eq!(settle(c.decide(&[degraded, health]), Some(25), 20, false), Action::Hold);
	}

	#[test]
	fn deferrals_should_release_tx_for_judging_when_its_blocks_have_passed() {
		let mut d = Deferrals::default();
		d.defer([1; 32], 100, 5);

		assert!(d.is_deferred(&[1; 32], 104));
		assert!(!d.is_deferred(&[1; 32], 105));
		assert!(!d.is_deferred(&[2; 32], 100));
	}

	#[test]
	fn deferrals_should_keep_first_block_when_tx_is_deferred_again() {
		let mut d = Deferrals::default();
		d.defer([1; 32], 100, 5);
		d.defer([1; 32], 105, 5);

		assert!(d.is_deferred(&[1; 32], 109));
		assert_eq!(d.age(&[1; 32], 110), Some(10));
		assert_eq!(d.age(&[2; 32], 110), None);
	}

	#[test]
	fn deferrals_should_drop_tx_when_it_left_the_pool_and_lingered() {
		let mut d = Deferrals::default();
		d.defer([1; 32], 100, 5);
		d.defer([2; 32], 100, 5);

		d.retain(150, 50, |tx| *tx == [2; 32]);

		assert_eq!(d.len(), 1);
		assert!(!d.forget(&[1; 32]));
		assert!(d.forget(&[2; 32]));
		assert!(d.is_empty());
	}

	#[test]
	fn deferrals_should_keep_age_when_tx_left_the_pool_within_the_linger() {
		let mut d = Deferrals::default();
		d.defer([1; 32], 100, 5);

		d.retain(149, 50, |_| false);

		assert_eq!(d.age(&[1; 32], 149), Some(49));
	}

	#[test]
	fn settle_should_end_deferral_when_it_reached_its_maximum() {
		assert_eq!(settle(Action::Defer, Some(49), 50, true), Action::Defer);
		assert_eq!(settle(Action::Defer, Some(50), 50, true), Action::Hold);
		assert_eq!(settle(Action::Defer, Some(50), 50, false), Action::Flag);
		assert_eq!(settle(Action::Defer, None, 50, true), Action::Defer);
		assert_eq!(settle(Action::Hold, Some(99), 50, false), Action::Hold);
	}

	#[test]
	fn worst_should_return_highest_zone_when_findings_are_mixed() {
		let flow = Finding::Flow {
			reserve: USDT,
			user: USER,
			flow: Flow {
				tx_share: 0.9,
				window_share: 0.9,
				breadth: 1,
			},
			zone: Zone::Suspicious,
		};

		assert_eq!(worst(&[]), Zone::Clear);
		assert_eq!(worst(&[flow.clone()]), Zone::Suspicious);
		assert_eq!(
			worst(&[
				flow,
				Finding::ConfigWrite {
					contract: SPY,
					slot: [0; 32]
				}
			]),
			Zone::Alarming
		);
	}
}
