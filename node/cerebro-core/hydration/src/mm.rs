//! Reads of the money market (an Aave v3 fork) and the lending screen built on them. The screen
//! judges one transaction from the state it leaves behind; [`observe`] applies the same rules to a
//! whole imported block, whoever authored it.

use crate::balance;
use crate::decode::{self, RawDebtLeg};
use crate::pricing::Prices;
use crate::quotes::{QuoteViews, Quotes, Windows};
use crate::transport::Transport;
use cerebro_core::accounts::{evm_account, ProtocolAccounts};
use cerebro_core::lending::{
	self, Action, Borrow, Ceilings, Finding, Flows, GainSource, History, Leg, Limits, Position, PriceView, QuoteState,
	RootKind, Side, Zone,
};
use cerebro_core::model::{ChainEvent, FlowHop, StateDelta};
use cerebro_core::{AccountId, AssetId, EvmAddress};
use hydradx_runtime::Runtime;
use sp_core::{H160, H256, U256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::Instant;

/// `pallet_liquidation::DefaultBorrowingContract`, used while `BorrowingContract` is unset.
const DEFAULT_POOL: EvmAddress = [
	0x1b, 0x02, 0xe0, 0x51, 0x68, 0x3b, 0x5c, 0xfa, 0xc5, 0x92, 0x9c, 0x25, 0xe8, 0x4a, 0xdb, 0x26, 0xec, 0xf8, 0x7b,
	0x38,
];

const ADDRESSES_PROVIDER: [u8; 4] = [0x05, 0x42, 0x97, 0x5c];
const GET_PRICE_ORACLE: [u8; 4] = [0xfc, 0xa5, 0x13, 0xa8];
const GET_POOL_DATA_PROVIDER: [u8; 4] = [0xe8, 0x60, 0xac, 0xcb];
const GET_ACL_MANAGER: [u8; 4] = [0x70, 0x7c, 0xd7, 0x16];
const GET_RESERVES_LIST: [u8; 4] = [0xd1, 0x94, 0x6d, 0xbc];
const GET_RESERVE_DATA: [u8; 4] = [0x35, 0xea, 0x6a, 0x75];
const GET_SOURCE_OF_ASSET: [u8; 4] = [0x92, 0xbf, 0x2b, 0xe0];
const GET_ASSETS_PRICES: [u8; 4] = [0x9d, 0x23, 0xd9, 0xf2];
const GET_ASSET_PRICE: [u8; 4] = [0xb3, 0x59, 0x6f, 0x07];
const GET_USER_CONFIGURATION: [u8; 4] = [0x44, 0x17, 0xa5, 0x83];
const GET_USER_RESERVE_DATA: [u8; 4] = [0x28, 0xdd, 0x2d, 0x01];

/// The market oracle answers in USD with 8 decimals.
const PRICE_UNIT: f64 = 100_000_000.0;

#[derive(Clone, Debug, PartialEq)]
pub struct Reserve {
	pub asset: H160,
	pub asset_id: Option<AssetId>,
	pub atoken: H160,
	pub decimals: u32,
	/// Liquidation threshold as a fraction.
	pub threshold: f64,
	pub source: H160,
}

/// Slow-changing market context, loaded with the guard's other caches. `reserves` is indexed by
/// the market's reserve id; a dropped reserve keeps its place with a zero address.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Market {
	pub pool: H160,
	pub oracle: H160,
	pub data_provider: H160,
	pub reserves: Vec<Reserve>,
	/// Contracts whose configuration the market's prices depend on.
	pub roots: BTreeMap<EvmAddress, RootKind>,
}

fn address_word(a: &H160) -> [u8; 32] {
	let mut w = [0u8; 32];
	w[12..].copy_from_slice(a.as_bytes());
	w
}

fn number_word(n: u64) -> [u8; 32] {
	let mut w = [0u8; 32];
	w[24..].copy_from_slice(&n.to_be_bytes());
	w
}

fn view<T: Transport>(t: &T, to: H160, selector: [u8; 4], args: &[[u8; 32]], at: H256) -> Option<Vec<u8>> {
	let mut data = selector.to_vec();
	for a in args {
		data.extend_from_slice(a);
	}
	t.evm_view(to.0, &data, at.0).ok()
}

fn word(out: &[u8], i: usize) -> Option<&[u8]> {
	out.get(i.checked_mul(32)?..i.checked_add(1)?.checked_mul(32)?)
}

fn word_number(out: &[u8], i: usize) -> Option<U256> {
	word(out, i).map(U256::from_big_endian)
}

fn word_address(out: &[u8], i: usize) -> Option<H160> {
	word(out, i).map(|w| H160::from_slice(&w[12..]))
}

/// The words of a returned dynamic array.
fn array(out: &[u8]) -> Option<Vec<&[u8]>> {
	let start = usize::try_from(word_number(out, 0)?).ok()? / 32;
	let len = usize::try_from(word_number(out, start)?).ok()?;
	(0..len)
		.map(|i| word(out, start.checked_add(1)?.checked_add(i)?))
		.collect()
}

fn evm_slot<T: Transport>(t: &T, contract: H160, slot: u8, at: H256) -> Option<[u8; 32]> {
	let mut s = [0u8; 32];
	s[31] = slot;
	let key = pallet_evm::AccountStorages::<Runtime>::hashed_key_for(contract, H256(s));
	t.storage(&key, at.0).ok()?.and_then(|raw| raw.try_into().ok())
}

/// The pusher of a pushed price feed (`CheckedOracle`): slot 9 holds its band in basis points,
/// slot 10 the only address allowed to push.
fn feed_pusher<T: Transport>(t: &T, source: H160, at: H256) -> Option<H160> {
	let band = U256::from_big_endian(&evm_slot(t, source, 9, at)?);
	let pusher = evm_slot(t, source, 10, at)?;
	let is_address = pusher[..12].iter().all(|b| *b == 0) && pusher[12..].iter().any(|b| *b != 0);
	(!band.is_zero() && band <= U256::from(10_000u32) && is_address).then(|| H160::from_slice(&pusher[12..]))
}

pub fn load<T: Transport>(t: &T, contracts: &HashMap<H160, AssetId>, at: H256) -> Result<Market, String> {
	let pool_key = [
		sp_core::twox_128(b"Liquidation"),
		sp_core::twox_128(b"BorrowingContract"),
	]
	.concat();
	let pool = match t.storage(&pool_key, at.0)? {
		Some(raw) if raw.len() == 20 => H160::from_slice(&raw),
		_ => H160(DEFAULT_POOL),
	};
	let address = |to: H160, selector: [u8; 4], what: &str| {
		view(t, to, selector, &[], at)
			.and_then(|o| word_address(&o, 0))
			.ok_or_else(|| format!("money market: {what} unreadable"))
	};
	let provider = address(pool, ADDRESSES_PROVIDER, "addresses provider")?;
	let oracle = address(provider, GET_PRICE_ORACLE, "price oracle")?;
	let data_provider = address(provider, GET_POOL_DATA_PROVIDER, "data provider")?;
	let acl = address(provider, GET_ACL_MANAGER, "acl manager")?;
	let list = view(t, pool, GET_RESERVES_LIST, &[], at).ok_or("money market: reserves list unreadable")?;
	let list = array(&list).ok_or("money market: reserves list undecodable")?;

	let mut roots = BTreeMap::from([
		(oracle.0, RootKind::AllConfig),
		(provider.0, RootKind::AllConfig),
		(acl.0, RootKind::AllConfig),
	]);
	let mut reserves = Vec::with_capacity(list.len());
	for w in list {
		let asset = H160::from_slice(&w[12..]);
		let data = view(t, pool, GET_RESERVE_DATA, &[address_word(&asset)], at)
			.ok_or_else(|| format!("money market: reserve {asset:?} unreadable"))?;
		let (Some(cfg), Some(atoken)) = (word_number(&data, 0), word_address(&data, 8)) else {
			return Err(format!("money market: reserve {asset:?} undecodable"));
		};
		let source = view(t, oracle, GET_SOURCE_OF_ASSET, &[address_word(&asset)], at)
			.and_then(|o| word_address(&o, 0))
			.unwrap_or_default();
		if let Some(pusher) = feed_pusher(t, source, at) {
			roots.insert(source.0, RootKind::PriceFeed);
			roots.insert(pusher.0, RootKind::Receiver);
		}
		reserves.push(Reserve {
			asset,
			asset_id: balance::asset_of_reserve_in(contracts, asset),
			atoken,
			decimals: ((cfg >> 48u32) & U256::from(0xffu32)).low_u32(),
			threshold: ((cfg >> 16u32) & U256::from(0xffffu32)).low_u32() as f64 / 10_000.0,
			source,
		});
	}
	Ok(Market {
		pool,
		oracle,
		data_provider,
		reserves,
		roots,
	})
}

fn price_of(w: &[u8]) -> Option<f64> {
	let p = U256::from_big_endian(w);
	(!p.is_zero()).then(|| p.low_u128() as f64 / PRICE_UNIT)
}

/// The market oracle's answer per reserve, `None` where it gives none. One batched call; if any
/// source reverts, every reserve is asked on its own.
pub fn oracle_prices<T: Transport>(t: &T, m: &Market, at: H256) -> Vec<Option<f64>> {
	let live: Vec<usize> = (0..m.reserves.len())
		.filter(|i| !m.reserves[*i].asset.is_zero())
		.collect();
	let mut args = vec![number_word(32), number_word(live.len() as u64)];
	args.extend(live.iter().map(|i| address_word(&m.reserves[*i].asset)));
	let batched = view(t, m.oracle, GET_ASSETS_PRICES, &args, at);
	let batched = batched
		.as_deref()
		.and_then(array)
		.filter(|words| words.len() == live.len());
	let mut prices = vec![None; m.reserves.len()];
	for (n, i) in live.into_iter().enumerate() {
		prices[i] = match &batched {
			Some(words) => price_of(words[n]),
			None => view(t, m.oracle, GET_ASSET_PRICE, &[address_word(&m.reserves[i].asset)], at)
				.as_deref()
				.and_then(|o| word(o, 0))
				.and_then(price_of),
		};
	}
	prices
}

/// The market's bitmap of the reserves `user` borrows (bit `2i`) and uses as collateral (bit `2i+1`).
pub fn user_config<T: Transport>(t: &T, m: &Market, user: H160, at: H256) -> Option<U256> {
	let cfg = view(t, m.pool, GET_USER_CONFIGURATION, &[address_word(&user)], at)?;
	word_number(&cfg, 0)
}

/// Whether every witness prices every reserve the account uses within `tolerance` of the oracle.
fn witnesses_agree(m: &Market, cfg: U256, views: &[Option<PriceView>], tolerance: f64) -> bool {
	(0..m.reserves.len()).all(|i| {
		let (borrowing, collateral) = (cfg.bit(2 * i), cfg.bit(2 * i + 1));
		if !borrowing && !collateral {
			return true;
		}
		let Some(v) = views.get(i).copied().flatten() else {
			return false;
		};
		let low = [v.hist.map(|h| h.0), v.pool, v.outside];
		let high = [v.hist.map(|h| h.1), v.pool, v.outside];
		(!collateral || low.iter().flatten().all(|w| *w >= v.oracle * (1.0 - tolerance)))
			&& (!borrowing || high.iter().flatten().all(|w| *w <= v.oracle * (1.0 + tolerance)))
	})
}

/// The user's collateral and debt, each leg priced by `views`. `None` when a read fails or a leg
/// has no price.
// ponytail: plain reserve thresholds, e-mode ignored; it moves a health factor by a few percent,
// the rules act on factors of two and more.
pub fn position<T: Transport>(
	t: &T,
	m: &Market,
	user: H160,
	cfg: U256,
	views: &[Option<PriceView>],
	at: H256,
) -> Option<Position> {
	let mut p = Position::default();
	for (i, r) in m.reserves.iter().enumerate() {
		let (borrowing, collateral) = (cfg.bit(2 * i), cfg.bit(2 * i + 1));
		if !borrowing && !collateral {
			continue;
		}
		let data = view(
			t,
			m.data_provider,
			GET_USER_RESERVE_DATA,
			&[address_word(&r.asset), address_word(&user)],
			at,
		)?;
		let unit = 10f64.powi(r.decimals as i32);
		let amount = |w: usize| word_number(&data, w).map(|v| v.low_u128() as f64 / unit);
		let price = views.get(i).copied().flatten()?;
		let (supplied, owed) = (amount(0)?, amount(1)? + amount(2)?);
		if collateral && supplied > 0.0 {
			p.collateral.push(Leg {
				reserve: r.asset.0,
				amount: supplied,
				threshold: r.threshold,
				price,
			});
		}
		if owed > 0.0 {
			p.debt.push(Leg {
				reserve: r.asset.0,
				amount: owed,
				threshold: 0.0,
				price,
			});
		}
	}
	Some(p)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScreenCfg {
	/// The most each rule may do. A rule at `Action::Off` doesn't run.
	pub ceilings: Ceilings,
	pub limits: Limits,
	/// Blocks of oracle history a price must agree with.
	pub history_window: u32,
	pub flow_window: u32,
	/// Blocks an account stays under watch after a finding.
	pub watch_blocks: u32,
	/// Report measurements in the clear zone as well.
	pub report_clear: bool,
	pub windows: Windows,
}

impl ScreenCfg {
	pub fn any(&self) -> bool {
		let c = &self.ceilings;
		[c.config, c.price, c.health, c.flow, c.exit, c.gain, c.outside]
			.iter()
			.any(|a| on(*a))
	}
}

fn on(a: Action) -> bool {
	a != Action::Off
}

/// What [`observe`] needs from the [`Watch`], copied out so no lock is held across chain reads.
pub struct Snapshot {
	views: Vec<Option<PriceView>>,
	quotes: QuoteViews,
	prev: Vec<Option<f64>>,
	flagged: BTreeMap<AccountId, u32>,
}

const OFFSET_SLOWDOWN: f64 = 20.0;

/// What the guard remembers between blocks.
#[derive(Clone, Debug, Default)]
pub struct Watch {
	pub history: History,
	/// AMM price per reserve at the last sampled block.
	pub pool: BTreeMap<EvmAddress, f64>,
	/// The oracle's standing offset from the AMM per reserve (oracle / pool), learned slowly while
	/// no finding is open: a thin or stale pool is then a witness of change, not of level.
	pub basis: BTreeMap<EvmAddress, f64>,
	/// Price from outside the chain per reserve, given by an operator while a finding is open.
	pub outside: BTreeMap<EvmAddress, f64>,
	/// Prices from the automatic feed.
	pub quotes: Quotes,
	pub flows: Flows,
	/// Accounts under watch → last block of the watch.
	pub flagged: BTreeMap<AccountId, u32>,
	/// Reserves an outside price is wanted for → last block it is wanted.
	pub wanted: BTreeMap<EvmAddress, u32>,
	pub sampled_at: u32,
	/// Highest block the offsets have learned from: a height seen again on another fork teaches
	/// nothing new.
	learned_at: u32,
}

impl Watch {
	/// Each reserve's price as every witness sees it, given the oracle's answers `now`. An operator's
	/// outside price goes before the feed's, which counts only while fresh.
	pub fn views(
		&self,
		m: &Market,
		now: &[Option<f64>],
		number: u32,
		cfg: &ScreenCfg,
		quotes: &QuoteViews,
	) -> Vec<Option<PriceView>> {
		let since = number.saturating_sub(cfg.history_window);
		m.reserves
			.iter()
			.zip(now)
			.map(|(r, p)| {
				let manual = self.outside.get(&r.asset.0).copied();
				let fed = quotes
					.get(&r.asset.0)
					.filter(|q| q.state == QuoteState::Fresh)
					.map(|q| q.usd);
				p.map(|oracle| PriceView {
					oracle,
					hist: self.history.range(&r.asset.0, since),
					pool: self
						.pool
						.get(&r.asset.0)
						.map(|p| p * self.basis.get(&r.asset.0).copied().unwrap_or(1.0)),
					outside: manual.or(fed),
					outside_from_feed: manual.is_none() && fed.is_some(),
				})
			})
			.collect()
	}

	/// Remember what the findings point at: an alarming one puts its accounts under watch, a price
	/// step asks for an outside price of its reserve. A mispriced reserve touches every user of it,
	/// so an outside discrepancy alone puts no one under watch.
	pub fn note(&mut self, findings: &[Finding], actor: Option<AccountId>, number: u32, cfg: &ScreenCfg) {
		let until = number.saturating_add(cfg.watch_blocks);
		let worst = findings
			.iter()
			.filter(|f| !matches!(f, Finding::Outside { .. }))
			.map(Finding::zone)
			.max();
		if let (Some(Zone::Alarming), Some(a)) = (worst, actor) {
			self.flagged.insert(a, until);
		}
		for f in findings {
			match f {
				// ponytail: an address bound to a substrate account keeps its own account id, which
				// this doesn't look up; resolve it through `EVMAccounts` before relying on the watch.
				Finding::Health {
					user,
					zone: Zone::Alarming,
					..
				} => {
					self.flagged.insert(evm_account(user), until);
				}
				Finding::Gain {
					account,
					zone: Zone::Alarming,
					..
				} => {
					self.flagged.insert(*account, until);
				}
				Finding::PriceStep { reserve, zone, .. } if *zone > Zone::Clear => {
					self.wanted.insert(*reserve, until);
				}
				_ => {}
			}
		}
	}

	pub fn snapshot(
		&self,
		m: &Market,
		prices: &[Option<f64>],
		number: u32,
		cfg: &ScreenCfg,
		clock: Instant,
	) -> Snapshot {
		let quotes = self.quotes.views(clock, &cfg.windows);
		Snapshot {
			views: self.views(m, prices, number, cfg, &quotes),
			quotes,
			prev: m.reserves.iter().map(|r| self.history.last(&r.asset.0)).collect(),
			flagged: self.flagged.clone(),
		}
	}

	pub fn apply(&mut self, o: Observation, m: &Market, cfg: &ScreenCfg) {
		let keep = cfg.history_window.max(cfg.flow_window);
		// A height observed again replaces what an abandoned block left there.
		self.history.rewind(o.number);
		self.flows.rewind(o.number);
		for (r, p) in m.reserves.iter().zip(&o.prices) {
			if let Some(p) = p {
				self.history.push(o.number, r.asset.0, *p, keep);
			}
		}
		for (reserve, user, amount) in &o.borrows {
			self.flows.push(o.number, *reserve, *user, *amount, keep);
		}
		self.pool = o.pool;
		self.note(&o.findings, None, o.number, cfg);
		// The offset follows in small steps, and `OFFSET_SLOWDOWN` times smaller ones once the two
		// are further apart than an ordinary price step: a pushed price can't teach the witness to
		// agree with it before the other rules have spoken.
		// ponytail: a push held for many windows is still absorbed; bound the offset per asset if a
		// slow push is in the threat model.
		let window = f64::from(cfg.history_window.max(1));
		for (r, p) in m.reserves.iter().zip(&o.prices) {
			let (Some(oracle), Some(pool)) = (p, self.pool.get(&r.asset.0)) else {
				continue;
			};
			if o.number <= self.learned_at || self.wanted.contains_key(&r.asset.0) || *pool <= 0.0 {
				continue;
			}
			let ratio = oracle / pool;
			self.basis
				.entry(r.asset.0)
				.and_modify(|b| {
					let apart = lending::spread(ratio, *b) >= cfg.limits.step_ignore;
					let step = 1.0 + 1.0 / if apart { window * OFFSET_SLOWDOWN } else { window };
					*b *= (ratio / *b).clamp(1.0 / step, step);
				})
				.or_insert(ratio);
		}
		self.learned_at = self.learned_at.max(o.number);
		watch_longer(&mut self.flagged, o.tainted);
		self.flagged.retain(|_, last| *last >= o.number);
		self.wanted.retain(|_, last| *last >= o.number);
		let wanted = &self.wanted;
		self.outside.retain(|r, _| wanted.contains_key(r));
		self.sampled_at = o.number;
	}
}

fn price_findings(
	m: &Market,
	views: &[Option<PriceView>],
	before: impl Fn(usize) -> Option<f64>,
	cfg: &ScreenCfg,
	out: &mut Vec<Finding>,
) {
	for (i, (r, v)) in m.reserves.iter().zip(views).enumerate() {
		let (Some(v), Some(prev)) = (v, before(i)) else {
			continue;
		};
		if prev == v.oracle {
			continue;
		}
		let zone = lending::price_step_zone(prev, v, &cfg.limits);
		if zone > Zone::Clear || cfg.report_clear {
			out.push(Finding::PriceStep {
				reserve: r.asset.0,
				prev,
				view: *v,
				zone,
			});
		}
	}
}

/// The health, gain and outside rules for each of `users`, from one read of the position.
#[allow(clippy::too_many_arguments)]
fn position_findings<T: Transport>(
	t: &T,
	m: &Market,
	users: &BTreeSet<EvmAddress>,
	views: &[Option<PriceView>],
	quotes: &QuoteViews,
	deferred: bool,
	at: H256,
	cfg: &ScreenCfg,
	out: &mut Vec<Finding>,
) {
	// With every price within this of the oracle's, no witness can put a position the market
	// accepted below `health_suspect`: its balances need not be read.
	let tolerance = (1.0 - cfg.limits.health_suspect) / (1.0 + cfg.limits.health_suspect);
	for user in users {
		let Some(config) = user_config(t, m, H160(*user), at) else {
			continue;
		};
		if !cfg.report_clear
			&& witnesses_agree(m, config, views, tolerance)
			&& !quotes_off(m, config, views, quotes, deferred, cfg)
		{
			continue;
		}
		let Some(p) = position(t, m, H160(*user), config, views, at) else {
			continue;
		};
		let health = p.health();
		let zone = lending::health_zone(&health, &cfg.limits);
		if on(cfg.ceilings.health) && (zone > Zone::Clear || cfg.report_clear) {
			out.push(Finding::Health {
				user: *user,
				health,
				zone,
				position: p.clone(),
			});
		}
		if let Some(gain) = p.uncovered().filter(|_| on(cfg.ceilings.gain)) {
			let zone = lending::gain_zone(&gain, &cfg.limits);
			if zone > Zone::Clear || cfg.report_clear {
				out.push(Finding::Gain {
					account: evm_account(user),
					source: GainSource::Debt,
					gain,
					zone,
					position: Some(p.clone()),
				});
			}
		}
		if on(cfg.ceilings.outside) && !p.debt.is_empty() {
			outside_findings(*user, &p, quotes, deferred, cfg, out);
		}
	}
}

/// Each leg of a position with debt that has a quote, against the oracle's price.
fn outside_findings(
	user: EvmAddress,
	p: &Position,
	quotes: &QuoteViews,
	deferred: bool,
	cfg: &ScreenCfg,
	out: &mut Vec<Finding>,
) {
	let legs = p
		.collateral
		.iter()
		.map(|l| (Side::Collateral, l))
		.chain(p.debt.iter().map(|l| (Side::Debt, l)));
	for (side, leg) in legs {
		let Some(quote) = quotes.get(&leg.reserve) else {
			continue;
		};
		let zone = lending::outside_zone(side, leg.price.oracle, quote, deferred, &cfg.limits);
		if zone > Zone::Clear || cfg.report_clear {
			out.push(Finding::Outside {
				user,
				reserve: leg.reserve,
				side,
				amount: leg.amount,
				oracle: leg.price.oracle,
				quote: *quote,
				zone,
			});
		}
	}
}

/// Whether a quote puts a leg of the account off the oracle, so that its position must be read
/// although the other witnesses agree.
fn quotes_off(
	m: &Market,
	bits: U256,
	views: &[Option<PriceView>],
	quotes: &QuoteViews,
	deferred: bool,
	cfg: &ScreenCfg,
) -> bool {
	let borrows = (0..m.reserves.len()).any(|i| bits.bit(2 * i));
	if !on(cfg.ceilings.outside) || !borrows {
		return false;
	}
	m.reserves.iter().enumerate().any(|(i, r)| {
		let (Some(q), Some(v)) = (quotes.get(&r.asset.0), views.get(i).copied().flatten()) else {
			return false;
		};
		let off = |side| lending::outside_zone(side, v.oracle, q, deferred, &cfg.limits) > Zone::Clear;
		(bits.bit(2 * i + 1) && off(Side::Collateral)) || (bits.bit(2 * i) && off(Side::Debt))
	})
}

/// The legs the market's own pool logged: any contract can log the same events.
fn from_pool<'a>(legs: &'a [RawDebtLeg], m: &'a Market) -> impl Iterator<Item = &'a RawDebtLeg> {
	legs.iter().filter(|l| l.emitter == m.pool)
}

/// Accounts whose position a leg loosens: borrowers and those withdrawing collateral.
fn loosened(legs: &[RawDebtLeg], m: &Market) -> BTreeSet<EvmAddress> {
	from_pool(legs, m).filter(|l| l.amount > 0).map(|l| l.who).collect()
}

fn borrows(legs: &[RawDebtLeg], m: &Market) -> Vec<Borrow> {
	from_pool(legs, m)
		.filter(|l| !l.collateral && l.amount > 0)
		.map(|l| (l.reserve.0, l.who, l.amount as u128))
		.collect()
}

fn watch_longer(flagged: &mut BTreeMap<AccountId, u32>, more: BTreeMap<AccountId, u32>) {
	for (account, until) in more {
		let last = flagged.entry(account).or_insert(until);
		*last = (*last).max(until);
	}
}

/// Accounts that receive funds from an account under watch, each with the watch it inherits:
/// however far the funds travel, the watch ends with the first sender's. `watched` gives the
/// last block of an account's watch.
// ponytail: the floor is per transfer, so pieces below it pass unseen; add them up per recipient
// if splitting has to be caught.
fn taint<T: Transport>(
	t: &T,
	at: H256,
	hops: &[FlowHop],
	watched: impl Fn(&AccountId) -> Option<u32>,
	protocol: &ProtocolAccounts,
	limits: &Limits,
) -> BTreeMap<AccountId, u32> {
	let mut found = BTreeMap::new();
	if !hops.iter().any(|h| watched(&h.from).is_some()) {
		return found;
	}
	let prices = Prices::fetch(t, at, hops.iter().map(|h| h.asset));
	let floor = (limits.taint_usd * 1_000_000.0) as i128;
	for h in hops {
		let Some(until) = watched(&h.from).max(found.get(&h.from).copied()) else {
			continue;
		};
		// An asset nobody prices passes nothing on: anyone can register one and send it around.
		let worth = prices.value_usdt(h.asset, i128::try_from(h.amount).unwrap_or(i128::MAX));
		if !protocol.contains(&h.to) && worth.is_some_and(|usd| usd >= floor) {
			watch_longer(&mut found, [(h.to, until)].into());
		}
	}
	found
}

/// What the transactions already kept in the block being built add to the [`Watch`]. It lives and
/// dies with that block: the watch itself learns from imported blocks only.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Local {
	pub borrows: Vec<Borrow>,
	/// Accounts that received watched funds → last block of the watch they inherit.
	pub flagged: BTreeMap<AccountId, u32>,
}

impl Local {
	pub fn merge(&mut self, other: Local) {
		self.borrows.extend(other.borrows);
		watch_longer(&mut self.flagged, other.flagged);
	}
}

/// What the transaction adds to [`Local`] once it is kept in the block.
pub fn adds<T: Transport>(
	t: &T,
	at: H256,
	m: &Market,
	tx: &Tx,
	w: &Watch,
	protocol: &ProtocolAccounts,
	cfg: &ScreenCfg,
) -> Local {
	let mut local = Local::default();
	if on(cfg.ceilings.flow) {
		local.borrows = borrows(tx.legs, m);
	}
	if on(cfg.ceilings.exit) {
		local.flagged = taint(t, at, tx.hops, |a| tx.watched(w, a), protocol, &cfg.limits);
	}
	local
}

/// One transaction as the screen sees it.
pub struct Tx<'a> {
	/// Number of the block being built.
	pub number: u32,
	pub delta: &'a StateDelta,
	pub legs: &'a [RawDebtLeg],
	pub actor: Option<AccountId>,
	/// The transaction's transfers in event order.
	pub hops: &'a [FlowHop],
	pub kept: &'a Local,
	/// The oracle's answers right before the transaction, when the caller knows them.
	pub before: Option<&'a [Option<f64>]>,
	/// When the judgement reads the outside quotes.
	pub clock: Instant,
	/// Deferred before: a degraded quote no longer counts against it.
	pub deferred: bool,
}

impl Tx<'_> {
	/// The last block of `account`'s watch, if it is under one at this transaction's block.
	fn watched(&self, w: &Watch, account: &AccountId) -> Option<u32> {
		[w.flagged.get(account), self.kept.flagged.get(account)]
			.into_iter()
			.flatten()
			.copied()
			.filter(|last| self.number <= *last)
			.max()
	}
}

pub struct Screened {
	pub findings: Vec<Finding>,
	/// The oracle's answers after the transaction, if the screen read them.
	pub prices: Option<Vec<Option<f64>>>,
}

/// Judge one transaction from the state it leaves at `at`.
pub fn screen<T: Transport>(t: &T, at: H256, m: &Market, tx: &Tx, w: &Watch, cfg: &ScreenCfg) -> Screened {
	let mut findings = Vec::new();
	let wrote_evm = !tx.delta.evm_slots.is_empty();
	if on(cfg.ceilings.config) {
		for ((contract, slot), (pre, post)) in &tx.delta.evm_slots {
			if m.roots
				.get(contract)
				.is_some_and(|kind| lending::is_config_write(*kind, slot, pre, post))
			{
				findings.push(Finding::ConfigWrite {
					contract: *contract,
					slot: *slot,
				});
			}
		}
	}
	let users = loosened(tx.legs, m);
	let positions = on(cfg.ceilings.health) || on(cfg.ceilings.gain) || on(cfg.ceilings.outside);
	let prices =
		((on(cfg.ceilings.price) && wrote_evm) || (positions && !users.is_empty())).then(|| oracle_prices(t, m, at));
	if let Some(now) = &prices {
		let quotes = w.quotes.views(tx.clock, &cfg.windows);
		let views = w.views(m, now, tx.number, cfg, &quotes);
		if on(cfg.ceilings.price) && wrote_evm {
			let before = |i: usize| match tx.before {
				Some(b) => b.get(i).copied().flatten(),
				None => w.history.last(&m.reserves[i].asset.0),
			};
			price_findings(m, &views, before, cfg, &mut findings);
		}
		if positions {
			position_findings(t, m, &users, &views, &quotes, tx.deferred, at, cfg, &mut findings);
		}
	}
	if on(cfg.ceilings.flow) {
		let since = tx.number.saturating_sub(cfg.flow_window);
		let asked = borrows(tx.legs, m);
		let pairs: BTreeSet<(EvmAddress, EvmAddress)> = asked.iter().map(|(r, u, _)| (*r, *u)).collect();
		for (reserve, user) in pairs {
			let Some(r) = m.reserves.iter().find(|r| r.asset.0 == reserve) else {
				continue;
			};
			let free = r
				.asset_id
				.and_then(|asset| tx.delta.balances.get(&(evm_account(&r.atoken.0), asset)));
			let Some((free, _)) = free else {
				continue;
			};
			// `free` is what the reserve held before the transaction: its legs on this reserve
			// are one borrow against it, however many they are.
			let (here, elsewhere): (Vec<Borrow>, Vec<Borrow>) = asked.iter().copied().partition(|b| b.0 == reserve);
			let amount = here.iter().fold(0u128, |sum, b| sum.saturating_add(b.2));
			let pending = [tx.kept.borrows.as_slice(), elsewhere.as_slice()].concat();
			let flow = w.flows.assess(&pending, &reserve, &user, amount, *free, since);
			let zone = lending::flow_zone(&flow, &cfg.limits);
			if zone > Zone::Clear || cfg.report_clear {
				findings.push(Finding::Flow {
					reserve,
					user,
					flow,
					zone,
				});
			}
		}
	}
	if on(cfg.ceilings.exit) && tx.delta.xcm_out {
		// The signer may be a proxy: whoever's funds fell in a transaction that sends a message
		// off chain is leaving too.
		let debited = tx.delta.balances.iter().filter(|(_, (pre, post))| post < pre);
		let leaving: BTreeSet<AccountId> = tx
			.actor
			.into_iter()
			.chain(debited.map(|((who, _), _)| *who))
			.filter(|a| tx.watched(w, a).is_some())
			.collect();
		findings.extend(leaving.into_iter().map(|account| Finding::Exit { account }));
	}
	Screened { findings, prices }
}

/// What an imported block adds to the [`Watch`].
#[derive(Clone, Debug, Default)]
pub struct Observation {
	pub number: u32,
	pub prices: Vec<Option<f64>>,
	pub pool: BTreeMap<EvmAddress, f64>,
	pub borrows: Vec<Borrow>,
	pub findings: Vec<Finding>,
	/// Accounts that received funds from an account under watch → last block of the watch they
	/// inherit.
	pub tainted: BTreeMap<AccountId, u32>,
}

/// Sample the witnesses at an imported block and apply the price and health rules to it as a
/// whole. `prices` are the oracle's answers at `at`. Reads only; the caller applies the result
/// with [`Watch::apply`].
#[allow(clippy::too_many_arguments)]
pub fn observe<T: Transport>(
	t: &T,
	at: H256,
	number: u32,
	m: &Market,
	protocol: &ProtocolAccounts,
	prices: Vec<Option<f64>>,
	snap: &Snapshot,
	cfg: &ScreenCfg,
) -> Observation {
	let mut findings = Vec::new();
	if on(cfg.ceilings.price) {
		price_findings(
			m,
			&snap.views,
			|i| snap.prev.get(i).copied().flatten(),
			cfg,
			&mut findings,
		);
	}

	let events_key = [sp_core::twox_128(b"System"), sp_core::twox_128(b"Events")].concat();
	let events = t
		.storage(&events_key, at.0)
		.ok()
		.flatten()
		.and_then(|raw| decode::decode_events(&raw).ok())
		.unwrap_or_default();
	let mut legs = Vec::new();
	let mut hops = Vec::new();
	for (_, event, leg) in events {
		legs.extend(leg);
		if let ChainEvent::Transfer(leg) = event {
			if let (Some(from), Some(to)) = (leg.from, leg.to) {
				hops.push(FlowHop {
					from,
					to,
					asset: leg.asset,
					amount: leg.amount,
				});
			}
		}
	}
	let watched = |a: &AccountId| snap.flagged.get(a).copied().filter(|last| number <= *last);
	let tainted = taint(t, at, &hops, watched, protocol, &cfg.limits);
	if on(cfg.ceilings.health) || on(cfg.ceilings.gain) || on(cfg.ceilings.outside) {
		// An imported block is never deferred: a degraded quote is reported as it would delay.
		position_findings(
			t,
			m,
			&loosened(&legs, m),
			&snap.views,
			&snap.quotes,
			false,
			at,
			cfg,
			&mut findings,
		);
	}

	let amm = Prices::fetch(t, at, m.reserves.iter().filter_map(|r| r.asset_id));
	let pool = m
		.reserves
		.iter()
		.filter_map(|r| Some((r.asset.0, amm.price_usd(r.asset_id?)?)))
		.collect();
	Observation {
		number,
		prices,
		pool,
		borrows: borrows(&legs, m),
		findings,
		tainted,
	}
}

fn hex(bytes: &[u8]) -> String {
	format!("0x{}", ::hex::encode(bytes))
}

/// Where a view's outside price came from.
fn outside_source(v: &PriceView) -> Option<&'static str> {
	v.outside.map(|_| if v.outside_from_feed { "feed" } else { "manual" })
}

/// Each leg of a position with every witness's price, as a rule priced it.
fn legs(p: &Position, asset: impl Fn(&EvmAddress) -> Option<AssetId>) -> serde_json::Value {
	let leg = |side: Side, l: &Leg| {
		serde_json::json!({
			"side": side.as_str(),
			"reserve": hex(&l.reserve),
			"asset": asset(&l.reserve),
			"amount": l.amount,
			"oracle": l.price.oracle,
			"hist": l.price.hist.map(|(lo, hi)| [lo, hi]),
			"pool": l.price.pool,
			"outside": l.price.outside,
			"outsideSource": outside_source(&l.price),
		})
	};
	p.collateral
		.iter()
		.map(|l| leg(Side::Collateral, l))
		.chain(p.debt.iter().map(|l| leg(Side::Debt, l)))
		.collect()
}

/// A finding as an audit record.
pub fn describe(f: &Finding, m: &Market) -> serde_json::Value {
	let asset = |reserve: &EvmAddress| {
		m.reserves
			.iter()
			.find(|r| r.asset.0 == *reserve)
			.and_then(|r| r.asset_id)
	};
	let mut v = match f {
		Finding::ConfigWrite { contract, slot } => serde_json::json!({
			"contract": hex(contract),
			"slot": hex(slot),
			"kind": m.roots.get(contract).map(|k| format!("{k:?}")),
		}),
		Finding::PriceStep {
			reserve, prev, view, ..
		} => serde_json::json!({
			"reserve": hex(reserve),
			"asset": asset(reserve),
			"prev": prev,
			"oracle": view.oracle,
			"hist": view.hist.map(|(lo, hi)| [lo, hi]),
			"pool": view.pool,
			"outside": view.outside,
			"outsideSource": outside_source(view),
		}),
		Finding::Health {
			user, health, position, ..
		} => serde_json::json!({
			"user": hex(user),
			"oracle": health.oracle,
			"hist": health.hist,
			"pool": health.pool,
			"outside": health.outside,
			"legs": legs(position, asset),
		}),
		Finding::Flow {
			reserve, user, flow, ..
		} => serde_json::json!({
			"reserve": hex(reserve),
			"asset": asset(reserve),
			"user": hex(user),
			"txShare": flow.tx_share,
			"windowShare": flow.window_share,
			"breadth": flow.breadth,
		}),
		Finding::Exit { account } => serde_json::json!({ "account": hex(account) }),
		Finding::Gain {
			account,
			source,
			gain,
			position,
			..
		} => {
			let mut v = serde_json::json!({
				"account": hex(account),
				"source": source.as_str(),
				"gainUsd": gain.gain,
				"stakeUsd": gain.stake,
			});
			if let Some(p) = position {
				v["witness"] = p.uncovered_by().map(|(_, w)| w).into();
				v["legs"] = legs(p, asset);
			}
			v
		}
		Finding::Outside {
			user,
			reserve,
			side,
			amount,
			oracle,
			quote,
			..
		} => serde_json::json!({
			"user": hex(user),
			"reserve": hex(reserve),
			"asset": asset(reserve),
			"side": side.as_str(),
			"amount": amount,
			"usd": amount * oracle,
			"oracle": oracle,
			"outside": quote.usd,
			"ratio": oracle / quote.usd,
			"quoteState": quote.state.as_str(),
			"quoteAgeSecs": quote.age_secs,
			"providerTime": quote.observed_at,
		}),
	};
	v["rule"] = f.rule().into();
	v["zone"] = f.zone().as_str().into();
	v
}

/// One line for the log.
pub fn brief(f: &Finding) -> String {
	let what = match f {
		Finding::ConfigWrite { contract, .. } => format!("configuration of {} rewritten", hex(contract)),
		Finding::PriceStep {
			reserve, prev, view, ..
		} => {
			format!("price of {} went {prev} -> {}", hex(reserve), view.oracle)
		}
		Finding::Health { user, health, .. } => format!(
			"{} healthy at {:.3} by the oracle, {:?} by its history, {:?} by the pool, {:?} by outside prices",
			hex(user),
			health.oracle,
			health.hist,
			health.pool,
			health.outside
		),
		Finding::Flow {
			reserve, user, flow, ..
		} => format!(
			"{} took {:.1}% of {} ({:.1}% in the window, {} reserves)",
			hex(user),
			flow.tx_share * 100.0,
			hex(reserve),
			flow.window_share * 100.0,
			flow.breadth
		),
		Finding::Exit { account } => format!("{} under watch sends funds off chain", hex(account)),
		Finding::Gain {
			account, source, gain, ..
		} => format!(
			"{} took ${:.2} for ${:.2} put in ({})",
			hex(account),
			gain.gain,
			gain.stake,
			source.as_str()
		),
		Finding::Outside {
			user,
			reserve,
			side,
			oracle,
			quote,
			..
		} => format!(
			"{} has {} {} at {oracle} by the oracle, {} outside ({}, {} s old)",
			hex(user),
			side.as_str(),
			hex(reserve),
			quote.usd,
			quote.state.as_str(),
			quote.age_secs
		),
	};
	format!("{} {}: {what}", f.rule(), f.zone().as_str())
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::quotes::{Fetched, Receipt};
	use cerebro_core::lending::{Gain, OutsideQuote};
	use cerebro_core::BlockHash;
	use std::time::Duration;

	const POOL: H160 = H160(DEFAULT_POOL);
	const SPY: H160 = H160([0x11; 20]);
	const USDT: H160 = H160([0x22; 20]);
	const USER: H160 = H160([0x99; 20]);
	static NO_LOCAL: Local = Local {
		borrows: Vec::new(),
		flagged: BTreeMap::new(),
	};

	/// Answers EVM calls from a table keyed by `(contract, calldata)`.
	#[derive(Default)]
	struct Calls(
		BTreeMap<([u8; 20], Vec<u8>), Vec<u8>>,
		std::cell::Cell<u32>,
		BTreeMap<Vec<u8>, Vec<u8>>,
	);

	impl Calls {
		fn on(&mut self, to: H160, selector: [u8; 4], args: &[[u8; 32]], out: Vec<[u8; 32]>) {
			let mut data = selector.to_vec();
			args.iter().for_each(|a| data.extend_from_slice(a));
			self.0.insert((to.0, data), out.concat());
		}
	}

	impl Transport for Calls {
		fn storage_many(&self, keys: &[Vec<u8>], _at: BlockHash) -> Result<Vec<Option<Vec<u8>>>, String> {
			Ok(keys.iter().map(|k| self.2.get(k).cloned()).collect())
		}
		fn evm_view(&self, to: [u8; 20], data: &[u8], _at: BlockHash) -> Result<Vec<u8>, String> {
			self.1.set(self.1.get() + 1);
			self.0.get(&(to, data.to_vec())).cloned().ok_or("revert".into())
		}
		fn storage_keys(&self, _prefix: &[u8], _at: BlockHash) -> Result<Vec<Vec<u8>>, String> {
			Ok(vec![])
		}
		fn block_number(&self, _at: BlockHash) -> Result<u32, String> {
			Ok(1)
		}
	}

	fn market() -> Market {
		let reserve = |asset, decimals, threshold| Reserve {
			asset,
			asset_id: None,
			atoken: H160::zero(),
			decimals,
			threshold,
			source: H160::zero(),
		};
		Market {
			pool: POOL,
			oracle: H160([0xaa; 20]),
			data_provider: H160([0xbb; 20]),
			reserves: vec![
				reserve(USDT, 6, 0.8),
				reserve(H160::zero(), 0, 0.0),
				reserve(SPY, 18, 0.75),
			],
			roots: BTreeMap::new(),
		}
	}

	const ALL: Ceilings = Ceilings {
		config: Action::Hold,
		price: Action::Hold,
		health: Action::Hold,
		flow: Action::Defer,
		exit: Action::Hold,
		gain: Action::Off,
		outside: Action::Hold,
	};
	const NONE: Ceilings = Ceilings {
		config: Action::Off,
		price: Action::Off,
		health: Action::Off,
		flow: Action::Off,
		exit: Action::Off,
		gain: Action::Off,
		outside: Action::Off,
	};

	fn only_gain() -> ScreenCfg {
		ScreenCfg {
			ceilings: Ceilings {
				gain: Action::Hold,
				..NONE
			},
			..cfg()
		}
	}

	fn cfg() -> ScreenCfg {
		ScreenCfg {
			ceilings: ALL,
			limits: Limits::default(),
			history_window: 100,
			flow_window: 100,
			watch_blocks: 100,
			report_clear: false,
			windows: Windows {
				fresh_secs: 720,
				max_age_secs: 1_800,
			},
		}
	}

	fn prices(t: &mut Calls, m: &Market, usdt: u64, spy: u64) {
		t.on(
			m.oracle,
			GET_ASSETS_PRICES,
			&[number_word(32), number_word(2), address_word(&USDT), address_word(&SPY)],
			vec![number_word(32), number_word(2), number_word(usdt), number_word(spy)],
		);
	}

	/// The incident's position: 0.01 SPY supplied, 7,549,262 USDT borrowed.
	fn incident_position(t: &mut Calls, m: &Market) {
		// Reserve 0 borrowed, reserve 2 used as collateral.
		t.on(
			m.pool,
			GET_USER_CONFIGURATION,
			&[address_word(&USER)],
			vec![number_word(0b10_00_01)],
		);
		let mut usdt = vec![number_word(0); 9];
		usdt[2] = number_word(7_549_262_000_000);
		t.on(
			m.data_provider,
			GET_USER_RESERVE_DATA,
			&[address_word(&USDT), address_word(&USER)],
			usdt,
		);
		let mut spy = vec![number_word(0); 9];
		spy[0] = number_word(10_000_000_000_000_000);
		t.on(
			m.data_provider,
			GET_USER_RESERVE_DATA,
			&[address_word(&SPY), address_word(&USER)],
			spy,
		);
	}

	/// The incident's position as the rules price it, with `pool` as SPY's pool price.
	fn incident_legs(pool: Option<f64>) -> Position {
		Position {
			collateral: vec![Leg {
				reserve: SPY.0,
				amount: 0.01,
				threshold: 0.75,
				price: PriceView {
					oracle: 2_000_000_000.0,
					hist: Some((738.96235349, 738.96235349)),
					pool,
					outside: None,
					outside_from_feed: false,
				},
			}],
			debt: vec![Leg {
				reserve: USDT.0,
				amount: 7_549_262.0,
				threshold: 0.0,
				price: PriceView {
					oracle: 1.0,
					hist: Some((1.0, 1.0)),
					pool: None,
					outside: None,
					outside_from_feed: false,
				},
			}],
		}
	}

	fn watch_with_history() -> Watch {
		let mut w = Watch::default();
		for block in 90..100 {
			w.history.push(block, USDT.0, 1.0, 100);
			w.history.push(block, SPY.0, 738.96235349, 100);
		}
		w
	}

	fn borrow(amount: i128) -> RawDebtLeg {
		RawDebtLeg {
			emitter: POOL,
			who: USER.0,
			reserve: USDT,
			amount,
			collateral: false,
		}
	}

	#[test]
	fn oracle_prices_should_skip_dropped_reserve_when_batch_answers() {
		let (mut t, m) = (Calls::default(), market());
		prices(&mut t, &m, 100_000_000, 73_896_235_349);

		assert_eq!(
			oracle_prices(&t, &m, H256::zero()),
			vec![Some(1.0), None, Some(738.96235349)]
		);
	}

	#[test]
	fn oracle_prices_should_ask_each_reserve_when_batch_reverts() {
		let (mut t, m) = (Calls::default(), market());
		t.on(
			m.oracle,
			GET_ASSET_PRICE,
			&[address_word(&USDT)],
			vec![number_word(100_000_000)],
		);

		assert_eq!(oracle_prices(&t, &m, H256::zero()), vec![Some(1.0), None, None]);
	}

	#[test]
	fn screen_should_find_alarming_price_step_when_feed_jumps_to_incident_price() {
		let (mut t, m) = (Calls::default(), market());
		prices(&mut t, &m, 100_000_000, 200_000_000_000_000_000);
		let delta = StateDelta {
			evm_slots: BTreeMap::from([(([0x80; 20], [0; 32]), ([0; 32], [1; 32]))]),
			..Default::default()
		};
		let tx = Tx {
			number: 100,
			delta: &delta,
			legs: &[],
			actor: None,
			hops: &[],
			kept: &NO_LOCAL,
			before: None,
			clock: Instant::now(),
			deferred: false,
		};

		let s = screen(&t, H256::zero(), &m, &tx, &watch_with_history(), &cfg());

		assert_eq!(
			s.findings,
			vec![Finding::PriceStep {
				reserve: SPY.0,
				prev: 738.96235349,
				view: PriceView {
					oracle: 2_000_000_000.0,
					hist: Some((738.96235349, 738.96235349)),
					pool: None,
					outside: None,
					outside_from_feed: false,
				},
				zone: Zone::Alarming,
			}]
		);
		assert_eq!(s.prices, Some(vec![Some(1.0), None, Some(2_000_000_000.0)]));
	}

	#[test]
	fn screen_should_not_read_prices_when_transaction_touches_no_evm_storage() {
		let m = market();
		let delta = StateDelta::default();
		let tx = Tx {
			number: 100,
			delta: &delta,
			legs: &[],
			actor: None,
			hops: &[],
			kept: &NO_LOCAL,
			before: None,
			clock: Instant::now(),
			deferred: false,
		};

		let s = screen(&Calls::default(), H256::zero(), &m, &tx, &watch_with_history(), &cfg());

		assert_eq!(s.findings, vec![]);
		assert_eq!(s.prices, None);
	}

	#[test]
	fn screen_should_find_alarming_health_when_borrow_rests_on_pumped_collateral() {
		let (mut t, m) = (Calls::default(), market());
		prices(&mut t, &m, 100_000_000, 200_000_000_000_000_000);
		incident_position(&mut t, &m);
		let delta = StateDelta::default();
		let legs = [borrow(7_549_262_000_000)];
		let tx = Tx {
			number: 100,
			delta: &delta,
			legs: &legs,
			actor: None,
			hops: &[],
			kept: &NO_LOCAL,
			before: None,
			clock: Instant::now(),
			deferred: false,
		};

		let s = screen(&t, H256::zero(), &m, &tx, &watch_with_history(), &cfg());

		let [Finding::Health { user, health, zone, .. }] = &s.findings[..] else {
			panic!("{:?}", s.findings);
		};
		assert_eq!((*user, *zone), (USER.0, Zone::Alarming));
		assert!((health.oracle - 1.9869).abs() < 0.0001, "{health:?}");
		assert!((health.hist.unwrap() - 7.34e-7).abs() < 1e-9, "{health:?}");
		assert_eq!((health.pool, health.outside), (None, None));
	}

	#[test]
	fn screen_should_not_read_balances_when_witnesses_agree_with_the_oracle() {
		let (mut t, m) = (Calls::default(), market());
		prices(&mut t, &m, 100_000_000, 73_896_235_349);
		t.on(
			m.pool,
			GET_USER_CONFIGURATION,
			&[address_word(&USER)],
			vec![number_word(0b10_00_01)],
		);
		let delta = StateDelta::default();
		let legs = [borrow(4_000_000)];
		let tx = Tx {
			number: 100,
			delta: &delta,
			legs: &legs,
			actor: None,
			hops: &[],
			kept: &NO_LOCAL,
			before: None,
			clock: Instant::now(),
			deferred: false,
		};

		let s = screen(&t, H256::zero(), &m, &tx, &watch_with_history(), &cfg());

		assert_eq!(s.findings, vec![]);
		// The price batch and the account's reserve bitmap.
		assert_eq!(t.1.get(), 2);
	}

	#[test]
	fn screen_should_find_suspicious_health_when_one_witness_prices_collateral_a_quarter_lower() {
		let (mut t, m) = (Calls::default(), market());
		prices(&mut t, &m, 100_000_000, 73_896_235_349);
		// 1 SPY supplied, 500 USDT borrowed: healthy at 1.108 by the oracle, 0.831 by the pool.
		t.on(
			m.pool,
			GET_USER_CONFIGURATION,
			&[address_word(&USER)],
			vec![number_word(0b10_00_01)],
		);
		let mut usdt = vec![number_word(0); 9];
		usdt[2] = number_word(500_000_000);
		t.on(
			m.data_provider,
			GET_USER_RESERVE_DATA,
			&[address_word(&USDT), address_word(&USER)],
			usdt,
		);
		let mut spy = vec![number_word(0); 9];
		spy[0] = number_word(1_000_000_000_000_000_000);
		t.on(
			m.data_provider,
			GET_USER_RESERVE_DATA,
			&[address_word(&SPY), address_word(&USER)],
			spy,
		);
		let mut w = watch_with_history();
		w.pool.insert(SPY.0, 554.2217651175);
		let delta = StateDelta::default();
		let legs = [borrow(500_000_000)];
		let tx = Tx {
			number: 100,
			delta: &delta,
			legs: &legs,
			actor: None,
			hops: &[],
			kept: &NO_LOCAL,
			before: None,
			clock: Instant::now(),
			deferred: false,
		};

		let s = screen(&t, H256::zero(), &m, &tx, &w, &cfg());

		let [Finding::Health { health, zone, .. }] = &s.findings[..] else {
			panic!("{:?}", s.findings);
		};
		assert_eq!(*zone, Zone::Suspicious);
		assert!((health.oracle - 1.10844353).abs() < 1e-6, "{health:?}");
		assert!((health.pool.unwrap() - 0.83133265).abs() < 1e-6, "{health:?}");
	}

	#[test]
	fn screen_should_find_config_write_when_watched_feed_changes_its_pusher() {
		let mut m = market();
		m.roots.insert([0x80; 20], RootKind::PriceFeed);
		let mut pusher_slot = [0u8; 32];
		pusher_slot[31] = 10;
		let mut round_slot = [0u8; 32];
		round_slot[31] = 2;
		let delta = StateDelta {
			evm_slots: BTreeMap::from([
				(([0x80; 20], pusher_slot), ([1; 32], [2; 32])),
				(([0x80; 20], round_slot), ([1; 32], [2; 32])),
				(([0x81; 20], pusher_slot), ([1; 32], [2; 32])),
			]),
			..Default::default()
		};
		let tx = Tx {
			number: 100,
			delta: &delta,
			legs: &[],
			actor: None,
			hops: &[],
			kept: &NO_LOCAL,
			before: None,
			clock: Instant::now(),
			deferred: false,
		};
		let only_config = ScreenCfg {
			ceilings: Ceilings {
				config: Action::Flag,
				..NONE
			},
			..cfg()
		};

		let s = screen(
			&Calls::default(),
			H256::zero(),
			&m,
			&tx,
			&Watch::default(),
			&only_config,
		);

		assert_eq!(
			s.findings,
			vec![Finding::ConfigWrite {
				contract: [0x80; 20],
				slot: pusher_slot
			}]
		);
	}

	#[test]
	fn screen_should_find_exit_when_watched_account_sends_message_off_chain() {
		let m = market();
		let actor = [7u8; 32];
		let mut w = Watch::default();
		w.flagged.insert(actor, 120);
		let delta = StateDelta {
			xcm_out: true,
			..Default::default()
		};
		let tx = |number, actor| Tx {
			number,
			delta: &delta,
			legs: &[],
			actor: Some(actor),
			hops: &[],
			kept: &NO_LOCAL,
			before: None,
			clock: Instant::now(),
			deferred: false,
		};

		let watched = screen(&Calls::default(), H256::zero(), &m, &tx(120, actor), &w, &cfg());
		let expired = screen(&Calls::default(), H256::zero(), &m, &tx(121, actor), &w, &cfg());
		let stranger = screen(&Calls::default(), H256::zero(), &m, &tx(120, [8; 32]), &w, &cfg());

		assert_eq!(watched.findings, vec![Finding::Exit { account: actor }]);
		assert_eq!(expired.findings, vec![]);
		assert_eq!(stranger.findings, vec![]);
	}

	fn incident_step() -> Finding {
		Finding::PriceStep {
			reserve: SPY.0,
			prev: 738.96235349,
			view: PriceView {
				oracle: 2_000_000_000.0,
				hist: Some((738.96235349, 738.96235349)),
				pool: None,
				outside: None,
				outside_from_feed: false,
			},
			zone: Zone::Alarming,
		}
	}

	#[test]
	fn observe_should_find_alarming_price_step_when_imported_block_moved_the_price() {
		let m = market();
		let w = watch_with_history();
		let prices = vec![Some(1.0), None, Some(2_000_000_000.0)];
		let snap = w.snapshot(&m, &prices, 100, &cfg(), Instant::now());

		let o = observe(
			&Calls::default(),
			H256::zero(),
			100,
			&m,
			&ProtocolAccounts::default(),
			prices.clone(),
			&snap,
			&cfg(),
		);

		assert_eq!(o.findings, vec![incident_step()]);
		assert_eq!(o.prices, prices);
		assert_eq!(o.number, 100);
	}

	#[test]
	fn apply_should_keep_earlier_price_in_history_band_when_block_stepped() {
		let m = market();
		let mut w = watch_with_history();
		let o = Observation {
			number: 100,
			prices: vec![Some(1.0), None, Some(2_000_000_000.0)],
			findings: vec![incident_step()],
			..Default::default()
		};

		w.apply(o, &m, &cfg());

		assert_eq!(w.history.last(&SPY.0), Some(2_000_000_000.0));
		assert_eq!(w.history.range(&SPY.0, 1), Some((738.96235349, 2_000_000_000.0)));
		assert_eq!(w.wanted, BTreeMap::from([(SPY.0, 200)]));
		assert_eq!(w.sampled_at, 100);
	}

	#[test]
	fn apply_should_learn_standing_offset_when_pool_and_oracle_differ_without_a_finding() {
		let m = market();
		let mut w = watch_with_history();
		let o = Observation {
			number: 100,
			prices: vec![Some(1.0), None, Some(738.96235349)],
			pool: BTreeMap::from([(SPY.0, 538.0)]),
			..Default::default()
		};

		w.apply(o, &m, &cfg());

		let views = w.views(
			&m,
			&[Some(1.0), None, Some(738.96235349)],
			101,
			&cfg(),
			&QuoteViews::new(),
		);
		let pool = views[2].unwrap().pool.unwrap();
		assert!((pool - 738.96235349).abs() < 1e-9, "{pool}");
	}

	#[test]
	fn apply_should_move_offset_by_one_step_when_oracle_jumps_without_a_finding() {
		let m = market();
		let mut w = watch_with_history();
		w.basis.insert(SPY.0, 1.0);
		let c = cfg();
		let o = Observation {
			number: 100,
			prices: vec![Some(1.0), None, Some(2_000_000_000.0)],
			pool: BTreeMap::from([(SPY.0, 736.9)]),
			..Default::default()
		};

		w.apply(o.clone(), &m, &c);
		w.apply(o, &m, &c);

		// One slowed step, though the height was seen twice.
		assert_eq!(
			w.basis.get(&SPY.0),
			Some(&(1.0 + 1.0 / (20.0 * f64::from(c.history_window))))
		);
	}

	#[test]
	fn apply_should_follow_offset_at_full_pace_when_drift_is_small() {
		let m = market();
		let mut w = watch_with_history();
		w.basis.insert(SPY.0, 1.0);
		let c = cfg();
		let o = Observation {
			number: 100,
			prices: vec![Some(1.0), None, Some(738.96235349)],
			pool: BTreeMap::from([(SPY.0, 720.0)]),
			..Default::default()
		};

		w.apply(o, &m, &c);

		assert_eq!(w.basis.get(&SPY.0), Some(&(1.0 + 1.0 / f64::from(c.history_window))));
	}

	#[test]
	fn apply_should_keep_offset_when_price_step_is_open() {
		let m = market();
		let mut w = watch_with_history();
		w.basis.insert(SPY.0, 1.0);
		let o = Observation {
			number: 100,
			prices: vec![Some(1.0), None, Some(2_000_000_000.0)],
			pool: BTreeMap::from([(SPY.0, 736.9)]),
			findings: vec![incident_step()],
			..Default::default()
		};

		w.apply(o, &m, &cfg());

		assert_eq!(w.basis.get(&SPY.0), Some(&1.0));
	}

	#[test]
	fn apply_should_replace_samples_when_a_height_is_observed_again() {
		let m = market();
		let mut w = watch_with_history();
		let at = |spy, borrows| Observation {
			number: 100,
			prices: vec![Some(1.0), None, Some(spy)],
			borrows,
			..Default::default()
		};
		w.apply(at(2_000_000_000.0, vec![(USDT.0, USER.0, 900)]), &m, &cfg());

		w.apply(at(738.96235349, vec![]), &m, &cfg());

		assert_eq!(w.history.range(&SPY.0, 0), Some((738.96235349, 738.96235349)));
		assert_eq!(w.flows.assess(&[], &USDT.0, &USER.0, 100, 1_000, 0).window_share, 0.1);
	}

	#[test]
	fn screen_should_find_alarming_health_when_price_was_pushed_in_an_earlier_block() {
		let (mut t, m) = (Calls::default(), market());
		prices(&mut t, &m, 100_000_000, 200_000_000_000_000_000);
		incident_position(&mut t, &m);
		let mut w = watch_with_history();
		w.apply(
			Observation {
				number: 100,
				prices: vec![Some(1.0), None, Some(2_000_000_000.0)],
				..Default::default()
			},
			&m,
			&cfg(),
		);
		let delta = StateDelta {
			evm_slots: BTreeMap::from([(([0x80; 20], [0; 32]), ([0; 32], [1; 32]))]),
			..Default::default()
		};
		let legs = [borrow(7_549_262_000_000)];
		let tx = Tx {
			number: 107,
			delta: &delta,
			legs: &legs,
			actor: None,
			hops: &[],
			kept: &NO_LOCAL,
			before: None,
			clock: Instant::now(),
			deferred: false,
		};

		let s = screen(&t, H256::zero(), &m, &tx, &w, &cfg());

		// The borrow didn't move the price, so only its health is found.
		let [Finding::Health { user, health, zone, .. }] = &s.findings[..] else {
			panic!("{:?}", s.findings);
		};
		assert_eq!((*user, *zone), (USER.0, Zone::Alarming));
		assert!((health.hist.unwrap() - 7.34e-7).abs() < 1e-9, "{health:?}");
	}

	#[test]
	fn describe_should_name_rule_zone_and_numbers_when_finding_is_a_price_step() {
		assert_eq!(
			describe(&incident_step(), &market()),
			serde_json::json!({
				"rule": "price_step",
				"zone": "alarming",
				"reserve": format!("0x{}", "11".repeat(20)),
				"asset": null,
				"prev": 738.96235349,
				"oracle": 2_000_000_000.0,
				"hist": [738.96235349, 738.96235349],
				"pool": null,
				"outside": null,
				"outsideSource": null,
			})
		);
	}

	fn health_finding(zone: Zone) -> Finding {
		Finding::Health {
			user: USER.0,
			health: lending::Health {
				oracle: 2.0,
				hist: Some(0.1),
				pool: None,
				outside: None,
			},
			zone,
			position: Position::default(),
		}
	}

	#[test]
	fn note_should_put_borrower_and_actor_under_watch_when_finding_is_alarming() {
		let mut w = Watch::default();

		w.note(&[health_finding(Zone::Alarming)], Some([7; 32]), 100, &cfg());

		assert_eq!(w.flagged, BTreeMap::from([([7; 32], 200), (evm_account(&USER.0), 200)]));
		assert_eq!(w.wanted, BTreeMap::new());
	}

	#[test]
	fn note_should_only_ask_for_outside_price_when_findings_are_suspicious() {
		let mut w = Watch::default();
		let step = Finding::PriceStep {
			reserve: SPY.0,
			prev: 1.0,
			view: PriceView::default(),
			zone: Zone::Suspicious,
		};

		w.note(&[health_finding(Zone::Suspicious), step], Some([7; 32]), 100, &cfg());

		assert_eq!(w.flagged, BTreeMap::new());
		assert_eq!(w.wanted, BTreeMap::from([(SPY.0, 200)]));
	}

	#[test]
	fn screen_should_find_alarming_gain_when_borrow_leaves_debt_the_collateral_cannot_cover() {
		let (mut t, m) = (Calls::default(), market());
		prices(&mut t, &m, 100_000_000, 200_000_000_000_000_000);
		incident_position(&mut t, &m);
		let delta = StateDelta::default();
		let legs = [borrow(7_549_262_000_000)];
		let tx = Tx {
			number: 100,
			delta: &delta,
			legs: &legs,
			actor: None,
			hops: &[],
			kept: &NO_LOCAL,
			before: None,
			clock: Instant::now(),
			deferred: false,
		};

		let s = screen(&t, H256::zero(), &m, &tx, &watch_with_history(), &only_gain());

		assert_eq!(
			s.findings,
			vec![Finding::Gain {
				account: evm_account(&USER.0),
				source: GainSource::Debt,
				gain: Gain {
					gain: 7_549_262.0 - 0.01 * 738.96235349,
					stake: 0.01 * 738.96235349,
				},
				zone: Zone::Alarming,
				position: Some(incident_legs(None)),
			}]
		);
	}

	#[test]
	fn screen_should_find_alarming_gain_when_the_pool_price_agrees_with_the_pushed_oracle() {
		let (mut t, m) = (Calls::default(), market());
		prices(&mut t, &m, 100_000_000, 200_000_000_000_000_000);
		incident_position(&mut t, &m);
		let mut w = watch_with_history();
		w.pool.insert(SPY.0, 2_000_000_000.0);
		let delta = StateDelta::default();
		let legs = [borrow(7_549_262_000_000)];
		let tx = Tx {
			number: 100,
			delta: &delta,
			legs: &legs,
			actor: None,
			hops: &[],
			kept: &NO_LOCAL,
			before: None,
			clock: Instant::now(),
			deferred: false,
		};

		let s = screen(&t, H256::zero(), &m, &tx, &w, &only_gain());

		assert_eq!(
			s.findings,
			vec![Finding::Gain {
				account: evm_account(&USER.0),
				source: GainSource::Debt,
				gain: Gain {
					gain: 7_549_262.0 - 0.01 * 738.96235349,
					stake: 0.01 * 738.96235349,
				},
				zone: Zone::Alarming,
				position: Some(incident_legs(Some(2_000_000_000.0))),
			}]
		);
	}

	#[test]
	fn screen_should_not_find_gain_when_one_witness_prices_collateral_a_quarter_lower() {
		let (mut t, m) = (Calls::default(), market());
		prices(&mut t, &m, 100_000_000, 73_896_235_349);
		t.on(
			m.pool,
			GET_USER_CONFIGURATION,
			&[address_word(&USER)],
			vec![number_word(0b10_00_01)],
		);
		let mut usdt = vec![number_word(0); 9];
		usdt[2] = number_word(500_000_000);
		t.on(
			m.data_provider,
			GET_USER_RESERVE_DATA,
			&[address_word(&USDT), address_word(&USER)],
			usdt,
		);
		let mut spy = vec![number_word(0); 9];
		spy[0] = number_word(1_000_000_000_000_000_000);
		t.on(
			m.data_provider,
			GET_USER_RESERVE_DATA,
			&[address_word(&SPY), address_word(&USER)],
			spy,
		);
		let mut w = watch_with_history();
		w.pool.insert(SPY.0, 554.2217651175);
		let delta = StateDelta::default();
		let legs = [borrow(500_000_000)];
		let tx = Tx {
			number: 100,
			delta: &delta,
			legs: &legs,
			actor: None,
			hops: &[],
			kept: &NO_LOCAL,
			before: None,
			clock: Instant::now(),
			deferred: false,
		};

		let s = screen(&t, H256::zero(), &m, &tx, &w, &only_gain());

		assert_eq!(s.findings, vec![]);
		// The position was read: the price batch, the bitmap and both reserves.
		assert_eq!(t.1.get(), 4);
	}

	fn payout(zone: Zone) -> Finding {
		Finding::Gain {
			account: [5; 32],
			source: GainSource::Payout,
			gain: Gain {
				gain: 50_000.0,
				stake: 0.0,
			},
			zone,
			position: None,
		}
	}

	#[test]
	fn note_should_put_account_under_watch_when_gain_is_alarming() {
		let mut w = Watch::default();

		w.note(&[payout(Zone::Alarming)], None, 100, &cfg());

		assert_eq!(w.flagged, BTreeMap::from([([5; 32], 200)]));
	}

	#[test]
	fn note_should_leave_account_alone_when_gain_is_suspicious() {
		let mut w = Watch::default();

		w.note(&[payout(Zone::Suspicious)], None, 100, &cfg());

		assert_eq!(w.flagged, BTreeMap::new());
	}

	#[test]
	fn describe_should_name_source_and_amounts_when_finding_is_a_gain() {
		assert_eq!(
			describe(&payout(Zone::Alarming), &market()),
			serde_json::json!({
				"rule": "gain",
				"zone": "alarming",
				"account": format!("0x{}", "05".repeat(32)),
				"source": "pallet_payout",
				"gainUsd": 50_000.0,
				"stakeUsd": 0.0,
			})
		);
	}

	const UTC: u64 = 1_797_622_282;
	const ONE_SPY: u64 = 1_000_000_000_000_000_000;
	const SPY_ORACLE: f64 = 738.96235349;

	fn at(t0: Instant, secs: u64) -> Instant {
		t0 + Duration::from_secs(secs)
	}

	/// The feed quoted SPY at `usd`, received at `t0 + secs` and observed at `observed`.
	fn quoted(w: &mut Watch, usd: f64, observed: Option<u64>, t0: Instant, secs: u64) {
		w.quotes.record(
			SPY.0,
			"spy",
			Fetched::Price {
				usd,
				observed_at: observed,
			},
			Receipt {
				at: at(t0, secs),
				utc: UTC + secs,
				block: 99,
			},
			&cfg().windows,
		);
	}

	/// The user's bitmap, and what it supplies and owes in each live reserve.
	fn holds(t: &mut Calls, m: &Market, bits: u64, spy_supplied: u64, usdt_supplied: u64, usdt_owed: u64) {
		t.on(
			m.pool,
			GET_USER_CONFIGURATION,
			&[address_word(&USER)],
			vec![number_word(bits)],
		);
		let mut usdt = vec![number_word(0); 9];
		usdt[0] = number_word(usdt_supplied);
		usdt[2] = number_word(usdt_owed);
		t.on(
			m.data_provider,
			GET_USER_RESERVE_DATA,
			&[address_word(&USDT), address_word(&USER)],
			usdt,
		);
		let mut spy = vec![number_word(0); 9];
		spy[0] = number_word(spy_supplied);
		t.on(
			m.data_provider,
			GET_USER_RESERVE_DATA,
			&[address_word(&SPY), address_word(&USER)],
			spy,
		);
	}

	fn only(ceilings: Ceilings) -> ScreenCfg {
		ScreenCfg { ceilings, ..cfg() }
	}

	fn only_outside() -> ScreenCfg {
		only(Ceilings {
			outside: Action::Hold,
			..NONE
		})
	}

	fn tx_at<'a>(delta: &'a StateDelta, legs: &'a [RawDebtLeg], clock: Instant, deferred: bool) -> Tx<'a> {
		Tx {
			number: 100,
			delta,
			legs,
			actor: None,
			hops: &[],
			kept: &NO_LOCAL,
			before: None,
			clock,
			deferred,
		}
	}

	fn leg(reserve: H160, amount: i128, collateral: bool) -> RawDebtLeg {
		RawDebtLeg {
			emitter: POOL,
			who: USER.0,
			reserve,
			amount,
			collateral,
		}
	}

	fn spy_off(zone: Zone, state: QuoteState, age_secs: u64, observed_at: Option<u64>) -> Finding {
		Finding::Outside {
			user: USER.0,
			reserve: SPY.0,
			side: Side::Collateral,
			amount: 1.0,
			oracle: SPY_ORACLE,
			quote: OutsideQuote {
				usd: 500.0,
				state,
				age_secs,
				observed_at,
			},
			zone,
		}
	}

	/// 1 SPY supplied as collateral and 500 USDT owed, at the oracle's usual prices.
	fn spy_borrower() -> (Calls, Market) {
		let (mut t, m) = (Calls::default(), market());
		prices(&mut t, &m, 100_000_000, 73_896_235_349);
		holds(&mut t, &m, 0b10_00_01, ONE_SPY, 0, 500_000_000);
		(t, m)
	}

	fn screened(
		t: &Calls,
		m: &Market,
		w: &Watch,
		legs: &[RawDebtLeg],
		clock: Instant,
		cfg: &ScreenCfg,
	) -> Vec<Finding> {
		let delta = StateDelta::default();
		screen(t, H256::zero(), m, &tx_at(&delta, legs, clock, false), w, cfg).findings
	}

	#[test]
	fn views_should_carry_outside_price_when_quote_is_fresh() {
		let (m, t0) = (market(), Instant::now());
		let mut w = watch_with_history();
		quoted(&mut w, 726.3, Some(UTC - 6), t0, 0);

		let quotes = w.quotes.views(at(t0, 30), &cfg().windows);
		let views = w.views(&m, &[Some(1.0), None, Some(728.86)], 100, &cfg(), &quotes);

		assert_eq!(
			views[2].map(|v| (v.outside, v.outside_from_feed)),
			Some((Some(726.3), true))
		);
		assert_eq!(views[0].map(|v| (v.outside, v.outside_from_feed)), Some((None, false)));
	}

	#[test]
	fn views_should_omit_outside_price_when_quote_is_degraded() {
		let (m, t0) = (market(), Instant::now());
		let mut w = watch_with_history();
		quoted(&mut w, 726.3, None, t0, 0);

		let quotes = w.quotes.views(at(t0, 30), &cfg().windows);
		let views = w.views(&m, &[Some(1.0), None, Some(728.86)], 100, &cfg(), &quotes);

		assert_eq!(quotes.get(&SPY.0).map(|q| q.state), Some(QuoteState::Degraded));
		assert_eq!(views[2].map(|v| (v.outside, v.outside_from_feed)), Some((None, false)));
	}

	#[test]
	fn views_should_prefer_manual_price_when_both_exist() {
		let (m, t0) = (market(), Instant::now());
		let mut w = watch_with_history();
		quoted(&mut w, 726.3, Some(UTC - 6), t0, 0);
		w.outside.insert(SPY.0, 700.0);

		let quotes = w.quotes.views(at(t0, 30), &cfg().windows);
		let views = w.views(&m, &[Some(1.0), None, Some(728.86)], 100, &cfg(), &quotes);

		assert_eq!(
			views[2].map(|v| (v.outside, v.outside_from_feed)),
			Some((Some(700.0), false))
		);
	}

	#[test]
	fn outside_rule_should_run_when_health_and_gain_rules_are_off() {
		let (t, m) = spy_borrower();
		let t0 = Instant::now();
		let mut w = watch_with_history();
		quoted(&mut w, 500.0, Some(UTC - 5), t0, 0);

		let findings = screened(&t, &m, &w, &[borrow(500_000_000)], at(t0, 30), &only_outside());

		assert_eq!(
			findings,
			vec![spy_off(Zone::Alarming, QuoteState::Fresh, 35, Some(UTC - 5))]
		);
		assert_eq!(only_outside().ceilings.decide(&findings), Action::Hold);
	}

	#[test]
	fn outside_rule_should_ignore_manual_price_when_no_coingecko_quote_exists() {
		let (t, m) = spy_borrower();
		let mut w = watch_with_history();
		w.outside.insert(SPY.0, 500.0);

		let findings = screened(&t, &m, &w, &[borrow(500_000_000)], Instant::now(), &only_outside());

		assert_eq!(findings, vec![]);
		// The manual price disagrees, so the position was read: the batch, the bitmap, both reserves.
		assert_eq!(t.1.get(), 4);
	}

	#[test]
	fn outside_rule_should_not_judge_withdrawal_when_position_has_no_debt() {
		let (mut t, m) = (Calls::default(), market());
		prices(&mut t, &m, 100_000_000, 73_896_235_349);
		holds(&mut t, &m, 0b10_00_00, ONE_SPY, 0, 0);
		let t0 = Instant::now();
		let mut w = watch_with_history();
		quoted(&mut w, 500.0, Some(UTC), t0, 0);

		let findings = screened(&t, &m, &w, &[leg(SPY, 1_000, true)], t0, &only_outside());

		assert_eq!(findings, vec![]);
	}

	#[test]
	fn outside_rule_should_not_judge_withdrawal_when_debt_was_repaid_in_the_same_transaction() {
		let (mut t, m) = (Calls::default(), market());
		prices(&mut t, &m, 100_000_000, 73_896_235_349);
		holds(&mut t, &m, 0b10_00_01, ONE_SPY, 0, 0);
		let t0 = Instant::now();
		let mut w = watch_with_history();
		quoted(&mut w, 500.0, Some(UTC), t0, 0);
		let legs = [leg(USDT, -500_000_000, false), leg(SPY, 1_000, true)];

		let findings = screened(&t, &m, &w, &legs, t0, &only_outside());

		assert_eq!(findings, vec![]);
		// The bitmap still shows a borrow, so the position was read and found without debt.
		assert_eq!(t.1.get(), 4);
	}

	#[test]
	fn outside_rule_should_not_judge_repayment_deposit_or_liquidation() {
		let (t, m) = spy_borrower();
		let t0 = Instant::now();
		let mut w = watch_with_history();
		quoted(&mut w, 500.0, Some(UTC), t0, 0);
		let repay_and_deposit = [leg(USDT, -500_000_000, false), leg(SPY, -1_000, true)];

		let repaid = screened(&t, &m, &w, &repay_and_deposit, t0, &only_outside());
		let liquidated = screened(&t, &m, &w, &[], t0, &only_outside());

		assert_eq!((repaid, liquidated), (vec![], vec![]));
		assert_eq!(t.1.get(), 0);
	}

	#[test]
	fn outside_rule_should_judge_mapped_leg_when_another_collateral_leg_has_no_quote() {
		let (mut t, m) = (Calls::default(), market());
		prices(&mut t, &m, 100_000_000, 73_896_235_349);
		// USDT borrowed and supplied as collateral, SPY supplied as collateral.
		holds(&mut t, &m, 0b10_00_11, ONE_SPY, 100_000_000, 500_000_000);
		let t0 = Instant::now();
		let mut w = watch_with_history();
		quoted(&mut w, 500.0, Some(UTC), t0, 0);

		let findings = screened(&t, &m, &w, &[borrow(500_000_000)], t0, &only_outside());

		assert_eq!(findings, vec![spy_off(Zone::Alarming, QuoteState::Fresh, 0, Some(UTC))]);
	}

	#[test]
	fn position_findings_should_read_position_once_when_degraded_quote_is_off() {
		let (t, m) = spy_borrower();
		let t0 = Instant::now();
		let mut w = watch_with_history();
		quoted(&mut w, 500.0, None, t0, 0);

		let findings = screened(&t, &m, &w, &[borrow(500_000_000)], at(t0, 12), &only_outside());

		assert_eq!(
			findings,
			vec![spy_off(Zone::Suspicious, QuoteState::Degraded, 12, None)]
		);
		assert_eq!(t.1.get(), 4);
	}

	#[test]
	fn health_and_gain_should_not_see_quote_when_it_is_degraded() {
		let (t, m) = spy_borrower();
		let t0 = Instant::now();
		let health_and_gain = only(Ceilings {
			health: Action::Hold,
			gain: Action::Hold,
			..NONE
		});
		let mut degraded = watch_with_history();
		quoted(&mut degraded, 554.2217651175, None, t0, 0);
		let mut fresh = watch_with_history();
		quoted(&mut fresh, 554.2217651175, Some(UTC), t0, 0);

		let unseen = screened(&t, &m, &degraded, &[borrow(500_000_000)], t0, &health_and_gain);
		let seen = screened(&t, &m, &fresh, &[borrow(500_000_000)], t0, &health_and_gain);

		assert_eq!(unseen, vec![]);
		let [Finding::Health { health, zone, .. }] = &seen[..] else {
			panic!("{seen:?}");
		};
		assert_eq!(*zone, Zone::Suspicious);
		assert!((health.outside.unwrap() - 0.83133265).abs() < 1e-6, "{health:?}");
	}

	#[test]
	fn note_should_not_flag_account_when_outside_finding_is_the_only_alarm() {
		let mut w = Watch::default();

		w.note(
			&[spy_off(Zone::Alarming, QuoteState::Fresh, 35, Some(UTC))],
			Some([7; 32]),
			100,
			&cfg(),
		);

		assert_eq!(w.flagged, BTreeMap::new());
		assert_eq!(w.wanted, BTreeMap::new());
	}

	#[test]
	fn note_should_flag_account_when_another_rule_is_alarming_too() {
		let mut w = Watch::default();

		w.note(
			&[
				spy_off(Zone::Alarming, QuoteState::Fresh, 35, Some(UTC)),
				health_finding(Zone::Alarming),
			],
			Some([7; 32]),
			100,
			&cfg(),
		);

		assert_eq!(w.flagged, BTreeMap::from([([7; 32], 200), (evm_account(&USER.0), 200)]));
	}

	// Guards behaviour that predates the feed: without a quote every rule decides as before.
	#[test]
	fn screen_should_decide_as_before_when_no_reserve_has_a_quote() {
		let (mut t, m) = (Calls::default(), market());
		prices(&mut t, &m, 100_000_000, 200_000_000_000_000_000);
		incident_position(&mut t, &m);

		let findings = screened(
			&t,
			&m,
			&watch_with_history(),
			&[borrow(7_549_262_000_000)],
			Instant::now(),
			&cfg(),
		);

		assert_eq!(findings.iter().map(Finding::rule).collect::<Vec<_>>(), vec!["health"]);
		assert_eq!(cfg().ceilings.decide(&findings), Action::Hold);
	}

	/// Judge the SPY borrower's borrow with the outside rule at hold, `age` blocks after it was
	/// first deferred, as the guard settles it.
	fn judge(
		t: &Calls,
		m: &Market,
		w: &Watch,
		clock: Instant,
		age: Option<u32>,
		expiry_holds: bool,
	) -> (Vec<Finding>, Action) {
		let delta = StateDelta::default();
		let legs = [borrow(500_000_000)];
		let cfg = only_outside();
		let s = screen(t, H256::zero(), m, &tx_at(&delta, &legs, clock, age.is_some()), w, &cfg);
		let action = lending::settle(cfg.ceilings.decide(&s.findings), age, 20, expiry_holds);
		(s.findings, action)
	}

	fn deferred_on_degraded_quote() -> (Calls, Market, Watch, Instant) {
		let (t, m) = spy_borrower();
		let t0 = Instant::now();
		let mut w = watch_with_history();
		quoted(&mut w, 500.0, None, t0, 0);
		let (findings, first) = judge(&t, &m, &w, at(t0, 10), None, false);
		assert_eq!(
			findings,
			vec![spy_off(Zone::Suspicious, QuoteState::Degraded, 10, None)]
		);
		assert_eq!(first, Action::Defer);
		(t, m, w, t0)
	}

	#[test]
	fn deferred_tx_should_be_held_when_refetched_quote_is_fresh_and_still_off() {
		let (t, m, mut w, t0) = deferred_on_degraded_quote();
		quoted(&mut w, 500.0, Some(UTC + 10), t0, 15);

		let (findings, second) = judge(&t, &m, &w, at(t0, 28), Some(3), false);

		assert_eq!(
			findings,
			vec![spy_off(Zone::Alarming, QuoteState::Fresh, 18, Some(UTC + 10))]
		);
		assert_eq!(second, Action::Hold);
	}

	#[test]
	fn deferred_tx_should_pass_this_rule_when_refetched_quote_is_within_the_margin() {
		let (t, m, mut w, t0) = deferred_on_degraded_quote();
		quoted(&mut w, 726.3, Some(UTC + 10), t0, 15);

		let (findings, second) = judge(&t, &m, &w, at(t0, 28), Some(3), false);

		assert_eq!((findings, second), (vec![], Action::Off));
	}

	#[test]
	fn deferred_tx_should_be_judged_without_outside_price_when_quote_is_still_degraded() {
		let (t, m, mut w, t0) = deferred_on_degraded_quote();
		w.quotes.record(
			SPY.0,
			"spy",
			Fetched::Failed,
			Receipt {
				at: at(t0, 15),
				utc: UTC + 15,
				block: 101,
			},
			&cfg().windows,
		);

		let (findings, second) = judge(&t, &m, &w, at(t0, 28), Some(3), false);

		assert_eq!((findings, second), (vec![], Action::Off));
	}

	#[test]
	fn deferred_tx_should_be_judged_without_outside_price_when_refetch_has_not_finished() {
		let (t, m, w, t0) = deferred_on_degraded_quote();

		let (findings, second) = judge(&t, &m, &w, at(t0, 18), Some(3), false);

		assert_eq!((findings, second), (vec![], Action::Off));
	}

	#[test]
	fn degraded_quote_should_not_hold_when_defer_expiry_holds_is_set() {
		let (t, m) = spy_borrower();
		let t0 = Instant::now();
		let mut w = watch_with_history();
		quoted(&mut w, 500.0, None, t0, 0);

		let (_, first) = judge(&t, &m, &w, at(t0, 10), None, true);
		let (_, expired) = judge(&t, &m, &w, at(t0, 130), Some(20), true);

		assert_eq!((first, expired), (Action::Defer, Action::Off));
	}

	#[test]
	fn refetch_should_not_be_signalled_when_provider_has_no_timestamps() {
		let (t, m) = spy_borrower();
		let t0 = Instant::now();
		let mut w = watch_with_history();
		for round in 0..3 {
			quoted(&mut w, 500.0, None, t0, round * 600);
			w.quotes.end_round(true, false);
		}

		let (findings, action) = judge(&t, &m, &w, at(t0, 1_210), None, false);

		assert!(w.quotes.is_off());
		assert_eq!((findings, action), (vec![], Action::Off));
	}

	#[test]
	fn describe_should_name_side_prices_and_quote_when_finding_is_outside() {
		assert_eq!(
			describe(&spy_off(Zone::Alarming, QuoteState::Fresh, 35, Some(UTC)), &market()),
			serde_json::json!({
				"rule": "outside",
				"zone": "alarming",
				"user": format!("0x{}", "99".repeat(20)),
				"reserve": format!("0x{}", "11".repeat(20)),
				"asset": null,
				"side": "collateral",
				"amount": 1.0,
				"usd": SPY_ORACLE,
				"oracle": SPY_ORACLE,
				"outside": 500.0,
				"ratio": SPY_ORACLE / 500.0,
				"quoteState": "fresh",
				"quoteAgeSecs": 35,
				"providerTime": UTC,
			})
		);
	}

	#[test]
	fn describe_should_name_witness_and_priced_legs_when_finding_is_an_uncovered_debt() {
		let gain = Finding::Gain {
			account: evm_account(&USER.0),
			source: GainSource::Debt,
			gain: Gain {
				gain: 7_549_262.0 - 0.01 * 738.96235349,
				stake: 0.01 * 738.96235349,
			},
			zone: Zone::Alarming,
			position: Some(incident_legs(None)),
		};

		let v = describe(&gain, &market());

		assert_eq!(v["witness"], "history");
		assert_eq!(
			v["legs"],
			serde_json::json!([
				{
					"side": "collateral",
					"reserve": format!("0x{}", "11".repeat(20)),
					"asset": null,
					"amount": 0.01,
					"oracle": 2_000_000_000.0,
					"hist": [738.96235349, 738.96235349],
					"pool": null,
					"outside": null,
					"outsideSource": null,
				},
				{
					"side": "debt",
					"reserve": format!("0x{}", "22".repeat(20)),
					"asset": null,
					"amount": 7_549_262.0,
					"oracle": 1.0,
					"hist": [1.0, 1.0],
					"pool": null,
					"outside": null,
					"outsideSource": null,
				},
			])
		);
	}

	#[test]
	fn describe_should_name_the_feed_as_source_when_price_step_used_its_quote() {
		let step = Finding::PriceStep {
			reserve: SPY.0,
			prev: 700.0,
			view: PriceView {
				oracle: 728.86,
				hist: None,
				pool: None,
				outside: Some(726.3),
				outside_from_feed: true,
			},
			zone: Zone::Clear,
		};

		assert_eq!(describe(&step, &market())["outsideSource"], "feed");
	}

	const USDT_ID: AssetId = 10;
	const ATOKEN: H160 = H160([0x33; 20]);
	const STRANGER: H160 = H160([0x66; 20]);
	const A: AccountId = [1; 32];
	const B: AccountId = [2; 32];
	const C: AccountId = [3; 32];
	const USDT_100K: u128 = 100_000_000_000;

	/// A chain whose current block holds `events` and whose registry gives USDT six decimals.
	fn block_with(events: Vec<hydradx_runtime::RuntimeEvent>) -> Calls {
		use codec::Encode;
		let records: Vec<decode::EventRecord> = events
			.into_iter()
			.map(|event| decode::EventRecord {
				phase: frame_system::Phase::ApplyExtrinsic(1),
				event,
				topics: vec![],
			})
			.collect();
		let usdt = pallet_asset_registry::AssetDetails::<<Runtime as pallet_asset_registry::Config>::StringLimit> {
			name: None,
			asset_type: pallet_asset_registry::AssetType::Token,
			existential_deposit: 1,
			symbol: None,
			decimals: Some(6),
			xcm_rate_limit: None,
			is_sufficient: true,
		};
		let mut t = Calls::default();
		t.2.insert(
			[sp_core::twox_128(b"System"), sp_core::twox_128(b"Events")].concat(),
			records.encode(),
		);
		t.2.insert(
			pallet_asset_registry::Assets::<Runtime>::hashed_key_for(USDT_ID),
			usdt.encode(),
		);
		t
	}

	fn sent(asset: AssetId, from: AccountId, to: AccountId, amount: u128) -> hydradx_runtime::RuntimeEvent {
		hydradx_runtime::RuntimeEvent::Tokens(orml_tokens::Event::Transfer {
			currency_id: asset,
			from: from.into(),
			to: to.into(),
			amount,
		})
	}

	fn borrow_log(emitter: H160, amount: u64) -> hydradx_runtime::RuntimeEvent {
		hydradx_runtime::RuntimeEvent::EVM(pallet_evm::Event::Log {
			log: pallet_evm::Log {
				address: emitter,
				topics: vec![
					H256(decode::AAVE_BORROW_SIG),
					H256(address_word(&USDT)),
					H256(address_word(&USER)),
				],
				data: [number_word(0), number_word(amount)].concat(),
			},
		})
	}

	fn observed(t: &Calls, w: &Watch) -> Observation {
		let m = market();
		let prices = vec![None; 3];
		let snap = w.snapshot(&m, &prices, 99, &cfg(), Instant::now());
		observe(
			t,
			H256::zero(),
			99,
			&m,
			&ProtocolAccounts::default(),
			prices,
			&snap,
			&cfg(),
		)
	}

	/// The accounts under watch once block 99 with `events` is observed, `A` being watched up to
	/// block `until` before it.
	fn watched_after(events: Vec<hydradx_runtime::RuntimeEvent>, until: u32) -> BTreeMap<AccountId, u32> {
		let mut w = Watch::default();
		w.flagged.insert(A, until);
		let o = observed(&block_with(events), &w);
		w.apply(o, &market(), &cfg());
		w.flagged
	}

	#[test]
	fn observe_should_watch_second_recipient_when_watched_funds_are_forwarded_twice_in_one_block() {
		let flagged = watched_after(
			vec![sent(USDT_ID, A, B, USDT_100K), sent(USDT_ID, B, C, USDT_100K)],
			200,
		);

		assert_eq!(flagged, BTreeMap::from([(A, 200), (B, 200), (C, 200)]));
	}

	#[test]
	fn observe_should_end_recipients_watch_with_the_senders_when_funds_are_passed_on() {
		let flagged = watched_after(vec![sent(USDT_ID, A, B, USDT_100K)], 150);

		assert_eq!(flagged, BTreeMap::from([(A, 150), (B, 150)]));
	}

	#[test]
	fn observe_should_watch_recipient_when_transfer_is_worth_the_floor() {
		let flagged = watched_after(vec![sent(USDT_ID, A, B, 1_000_000_000)], 200);

		assert_eq!(flagged, BTreeMap::from([(A, 200), (B, 200)]));
	}

	#[test]
	fn observe_should_not_watch_recipient_when_transfer_is_worth_less_than_the_floor() {
		let flagged = watched_after(vec![sent(USDT_ID, A, B, 999_999_999)], 200);

		assert_eq!(flagged, BTreeMap::from([(A, 200)]));
	}

	#[test]
	fn observe_should_not_watch_recipient_when_transferred_asset_has_no_price() {
		let flagged = watched_after(vec![sent(999, A, B, u128::MAX / 2)], 200);

		assert_eq!(flagged, BTreeMap::from([(A, 200)]));
	}

	#[test]
	fn observe_should_ignore_borrow_log_when_another_contract_emitted_it() {
		let o = observed(&block_with(vec![borrow_log(STRANGER, 1_000_000)]), &Watch::default());

		assert_eq!(o.borrows, vec![]);
	}

	// Guard: holds before and after the emitter check.
	#[test]
	fn observe_should_record_borrow_when_the_pool_emitted_it() {
		let o = observed(&block_with(vec![borrow_log(POOL, 1_000_000)]), &Watch::default());

		assert_eq!(o.borrows, vec![(USDT.0, USER.0, 1_000_000)]);
	}

	fn flow_market() -> Market {
		let mut m = market();
		m.reserves[0].asset_id = Some(USDT_ID);
		m.reserves[0].atoken = ATOKEN;
		m
	}

	fn only_flow() -> ScreenCfg {
		only(Ceilings {
			flow: Action::Defer,
			..NONE
		})
	}

	/// The writes of a transaction that takes `taken` from a USDT reserve holding `free`.
	fn lent_out(free: u128, taken: u128) -> StateDelta {
		StateDelta {
			balances: [((evm_account(&ATOKEN.0), USDT_ID), (free, free - taken))].into(),
			..Default::default()
		}
	}

	fn usdt_flow(tx_share: f64, window_share: f64, breadth: usize) -> Finding {
		Finding::Flow {
			reserve: USDT.0,
			user: USER.0,
			flow: lending::Flow {
				tx_share,
				window_share,
				breadth,
			},
			zone: Zone::Suspicious,
		}
	}

	fn flow_findings(delta: &StateDelta, legs: &[RawDebtLeg], kept: &Local, cfg: &ScreenCfg) -> Vec<Finding> {
		let tx = Tx {
			kept,
			..tx_at(delta, legs, Instant::now(), false)
		};
		screen(
			&Calls::default(),
			H256::zero(),
			&flow_market(),
			&tx,
			&Watch::default(),
			cfg,
		)
		.findings
	}

	#[test]
	fn screen_should_find_flow_when_one_transaction_splits_a_large_borrow_into_small_legs() {
		let legs = vec![borrow(100); 6];

		let findings = flow_findings(&lent_out(1_000, 600), &legs, &NO_LOCAL, &only_flow());

		assert_eq!(findings, vec![usdt_flow(0.6, 0.6, 1)]);
	}

	#[test]
	fn screen_should_find_flow_when_borrows_kept_earlier_in_the_block_took_half_the_reserve() {
		let kept = Local {
			borrows: vec![(USDT.0, [0x77; 20], 100); 5],
			..Default::default()
		};

		let findings = flow_findings(&lent_out(500, 100), &[borrow(100)], &kept, &only_flow());

		assert_eq!(findings, vec![usdt_flow(0.2, 0.6, 1)]);
	}

	#[test]
	fn screen_should_count_breadth_when_one_transaction_borrows_from_several_reserves() {
		let mut cfg = only_flow();
		cfg.limits.flow_breadth = 2;
		let legs = [borrow(10), leg(SPY, 1, false)];

		let findings = flow_findings(&lent_out(1_000, 10), &legs, &NO_LOCAL, &cfg);

		assert_eq!(findings, vec![usdt_flow(0.01, 0.01, 2)]);
	}

	#[test]
	fn screen_should_ignore_borrow_leg_when_another_contract_emitted_it() {
		let forged = RawDebtLeg {
			emitter: STRANGER,
			..borrow(600)
		};

		let findings = flow_findings(&lent_out(1_000, 0), &[forged], &NO_LOCAL, &only_flow());

		assert_eq!(findings, vec![]);
	}

	fn only_exit() -> ScreenCfg {
		only(Ceilings {
			exit: Action::Hold,
			..NONE
		})
	}

	/// The exit findings of a transaction signed by `actor` that queues a message off chain.
	fn exits(balances: &[(AccountId, (u128, u128))], actor: AccountId, w: &Watch, kept: &Local) -> Vec<Finding> {
		let delta = StateDelta {
			xcm_out: true,
			balances: balances.iter().map(|(who, v)| ((*who, USDT_ID), *v)).collect(),
			..Default::default()
		};
		let tx = Tx {
			actor: Some(actor),
			kept,
			..tx_at(&delta, &[], Instant::now(), false)
		};
		screen(&Calls::default(), H256::zero(), &market(), &tx, w, &only_exit()).findings
	}

	fn watching(who: AccountId) -> Watch {
		let mut w = Watch::default();
		w.flagged.insert(who, 120);
		w
	}

	#[test]
	fn screen_should_find_exit_when_watched_accounts_funds_leave_through_another_signer() {
		let findings = exits(&[(A, (100, 40)), (B, (10, 9))], B, &watching(A), &NO_LOCAL);

		assert_eq!(findings, vec![Finding::Exit { account: A }]);
	}

	// Guard: holds before and after the rule looks at whose funds leave.
	#[test]
	fn screen_should_not_find_exit_when_watched_account_only_receives_from_the_signer() {
		let findings = exits(&[(A, (40, 100)), (B, (100, 40))], B, &watching(A), &NO_LOCAL);

		assert_eq!(findings, vec![]);
	}

	// Guard: holds before and after the rule looks at whose funds leave.
	#[test]
	fn screen_should_find_one_exit_when_watched_signer_sends_its_own_funds() {
		let findings = exits(&[(A, (100, 40))], A, &watching(A), &NO_LOCAL);

		assert_eq!(findings, vec![Finding::Exit { account: A }]);
	}

	#[test]
	fn screen_should_find_exit_when_signer_received_watched_funds_earlier_in_the_block() {
		let kept = Local {
			flagged: [(B, 120)].into(),
			..Default::default()
		};

		let findings = exits(&[(B, (100, 40))], B, &Watch::default(), &kept);

		assert_eq!(findings, vec![Finding::Exit { account: B }]);
	}

	fn hop(from: AccountId, to: AccountId, amount: u128) -> FlowHop {
		FlowHop {
			from,
			to,
			asset: USDT_ID,
			amount,
		}
	}

	fn added(legs: &[RawDebtLeg], hops: &[FlowHop], number: u32, w: &Watch, kept: &Local) -> Local {
		let delta = StateDelta::default();
		let tx = Tx {
			number,
			hops,
			kept,
			..tx_at(&delta, legs, Instant::now(), false)
		};
		adds(
			&block_with(vec![]),
			H256::zero(),
			&market(),
			&tx,
			w,
			&ProtocolAccounts::default(),
			&cfg(),
		)
	}

	#[test]
	fn adds_should_carry_borrows_when_the_pool_logged_them() {
		let forged = RawDebtLeg {
			emitter: STRANGER,
			..borrow(900)
		};
		let legs = [borrow(100), forged, borrow(-5), leg(USDT, 7, true)];

		let local = added(&legs, &[], 100, &Watch::default(), &NO_LOCAL);

		assert_eq!(
			local,
			Local {
				borrows: vec![(USDT.0, USER.0, 100)],
				flagged: BTreeMap::new(),
			}
		);
	}

	#[test]
	fn adds_should_carry_the_watch_when_transaction_passes_watched_funds_on() {
		let hops = [hop(A, B, USDT_100K), hop(B, C, USDT_100K)];

		let local = added(&[], &hops, 100, &watching(A), &NO_LOCAL);

		assert_eq!(local.flagged, BTreeMap::from([(B, 120), (C, 120)]));
	}

	#[test]
	fn adds_should_carry_the_watch_when_sender_received_watched_funds_earlier_in_the_block() {
		let kept = Local {
			flagged: [(B, 120)].into(),
			..Default::default()
		};

		let local = added(&[], &[hop(B, C, USDT_100K)], 100, &Watch::default(), &kept);

		assert_eq!(local.flagged, BTreeMap::from([(C, 120)]));
	}

	// Guard: holds before and after the watch is carried.
	#[test]
	fn adds_should_carry_no_watch_when_the_senders_watch_has_ended() {
		let local = added(&[], &[hop(A, B, USDT_100K)], 121, &watching(A), &NO_LOCAL);

		assert_eq!(local.flagged, BTreeMap::new());
	}

	#[test]
	fn merge_should_keep_the_longer_watch_when_an_account_is_passed_funds_twice() {
		let mut local = Local {
			borrows: vec![(USDT.0, USER.0, 1)],
			flagged: [(B, 120)].into(),
		};

		local.merge(Local {
			borrows: vec![(SPY.0, USER.0, 2)],
			flagged: [(B, 300), (C, 130)].into(),
		});

		assert_eq!(
			local,
			Local {
				borrows: vec![(USDT.0, USER.0, 1), (SPY.0, USER.0, 2)],
				flagged: [(B, 300), (C, 130)].into(),
			}
		);
	}
}
