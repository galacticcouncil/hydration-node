//! Reads of the money market (an Aave v3 fork) and the lending screen built on them. The screen
//! judges one transaction from the state it leaves behind; [`observe`] applies the same rules to a
//! whole imported block, whoever authored it.

use crate::balance;
use crate::decode::{self, RawDebtLeg};
use crate::pricing::Prices;
use crate::transport::Transport;
use cerebro_core::accounts::{evm_account, ProtocolAccounts};
use cerebro_core::lending::{
	self, Action, Ceilings, Finding, Flows, GainSource, History, Leg, Limits, Position, PriceView, RootKind, Zone,
};
use cerebro_core::model::{ChainEvent, StateDelta};
use cerebro_core::{AccountId, AssetId, EvmAddress};
use hydradx_runtime::Runtime;
use sp_core::{H160, H256, U256};
use std::collections::{BTreeMap, BTreeSet, HashMap};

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
}

impl ScreenCfg {
	pub fn any(&self) -> bool {
		let c = &self.ceilings;
		[c.config, c.price, c.health, c.flow, c.exit, c.gain]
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
	prev: Vec<Option<f64>>,
	flagged: BTreeSet<AccountId>,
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
	/// Price from outside the chain per reserve, fetched while a finding is open.
	pub outside: BTreeMap<EvmAddress, f64>,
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
	/// Each reserve's price as every witness sees it, given the oracle's answers `now`.
	pub fn views(&self, m: &Market, now: &[Option<f64>], number: u32, cfg: &ScreenCfg) -> Vec<Option<PriceView>> {
		let since = number.saturating_sub(cfg.history_window);
		m.reserves
			.iter()
			.zip(now)
			.map(|(r, p)| {
				p.map(|oracle| PriceView {
					oracle,
					hist: self.history.range(&r.asset.0, since),
					pool: self
						.pool
						.get(&r.asset.0)
						.map(|p| p * self.basis.get(&r.asset.0).copied().unwrap_or(1.0)),
					outside: self.outside.get(&r.asset.0).copied(),
				})
			})
			.collect()
	}

	/// Remember what the findings point at: an alarming one puts its accounts under watch, a price
	/// step asks for an outside price of its reserve.
	pub fn note(&mut self, findings: &[Finding], actor: Option<AccountId>, number: u32, cfg: &ScreenCfg) {
		let until = number.saturating_add(cfg.watch_blocks);
		if let (Zone::Alarming, Some(a)) = (lending::worst(findings), actor) {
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

	pub fn snapshot(&self, m: &Market, prices: &[Option<f64>], number: u32, cfg: &ScreenCfg) -> Snapshot {
		Snapshot {
			views: self.views(m, prices, number, cfg),
			prev: m.reserves.iter().map(|r| self.history.last(&r.asset.0)).collect(),
			flagged: self.flagged.keys().copied().collect(),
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
		let until = o.number.saturating_add(cfg.watch_blocks);
		for a in o.tainted {
			self.flagged.entry(a).or_insert(until);
		}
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

/// The health and gain rules for each of `users`, from one read of the position.
fn position_findings<T: Transport>(
	t: &T,
	m: &Market,
	users: &BTreeSet<EvmAddress>,
	views: &[Option<PriceView>],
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
		if !cfg.report_clear && witnesses_agree(m, config, views, tolerance) {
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
			});
		}
		let Some(gain) = p.uncovered().filter(|_| on(cfg.ceilings.gain)) else {
			continue;
		};
		let zone = lending::gain_zone(&gain, &cfg.limits);
		if zone > Zone::Clear || cfg.report_clear {
			out.push(Finding::Gain {
				account: evm_account(user),
				source: GainSource::Debt,
				gain,
				zone,
			});
		}
	}
}

/// Accounts whose position a leg loosens: borrowers and those withdrawing collateral.
fn loosened(legs: &[RawDebtLeg]) -> BTreeSet<EvmAddress> {
	legs.iter().filter(|l| l.amount > 0).map(|l| l.who).collect()
}

/// One transaction as the screen sees it.
pub struct Tx<'a> {
	/// Number of the block being built.
	pub number: u32,
	pub delta: &'a StateDelta,
	pub legs: &'a [RawDebtLeg],
	pub actor: Option<AccountId>,
	/// The oracle's answers right before the transaction, when the caller knows them.
	pub before: Option<&'a [Option<f64>]>,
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
	let users = loosened(tx.legs);
	let positions = on(cfg.ceilings.health) || on(cfg.ceilings.gain);
	let prices =
		((on(cfg.ceilings.price) && wrote_evm) || (positions && !users.is_empty())).then(|| oracle_prices(t, m, at));
	if let Some(now) = &prices {
		let views = w.views(m, now, tx.number, cfg);
		if on(cfg.ceilings.price) && wrote_evm {
			let before = |i: usize| match tx.before {
				Some(b) => b.get(i).copied().flatten(),
				None => w.history.last(&m.reserves[i].asset.0),
			};
			price_findings(m, &views, before, cfg, &mut findings);
		}
		if positions {
			position_findings(t, m, &users, &views, at, cfg, &mut findings);
		}
	}
	if on(cfg.ceilings.flow) {
		let since = tx.number.saturating_sub(cfg.flow_window);
		for leg in tx.legs.iter().filter(|l| !l.collateral && l.amount > 0) {
			let Some(r) = m.reserves.iter().find(|r| r.asset == leg.reserve) else {
				continue;
			};
			let free = r
				.asset_id
				.and_then(|asset| tx.delta.balances.get(&(evm_account(&r.atoken.0), asset)));
			let Some((free, _)) = free else {
				continue;
			};
			let flow = w.flows.assess(&r.asset.0, &leg.who, leg.amount as u128, *free, since);
			let zone = lending::flow_zone(&flow, &cfg.limits);
			if zone > Zone::Clear || cfg.report_clear {
				findings.push(Finding::Flow {
					reserve: r.asset.0,
					user: leg.who,
					flow,
					zone,
				});
			}
		}
	}
	if on(cfg.ceilings.exit) && tx.delta.xcm_out {
		if let Some(account) = tx
			.actor
			.filter(|a| w.flagged.get(a).is_some_and(|last| tx.number <= *last))
		{
			findings.push(Finding::Exit { account });
		}
	}
	Screened { findings, prices }
}

/// What an imported block adds to the [`Watch`].
#[derive(Clone, Debug, Default)]
pub struct Observation {
	pub number: u32,
	pub prices: Vec<Option<f64>>,
	pub pool: BTreeMap<EvmAddress, f64>,
	/// `(reserve, user, amount)` of every borrow in the block.
	pub borrows: Vec<(EvmAddress, EvmAddress, u128)>,
	pub findings: Vec<Finding>,
	/// Accounts that received funds from an account under watch.
	pub tainted: Vec<AccountId>,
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
	let mut tainted = Vec::new();
	for (_, event, leg) in events {
		legs.extend(leg);
		if let ChainEvent::Transfer(leg) = event {
			if let (Some(from), Some(to)) = (leg.from, leg.to) {
				if snap.flagged.contains(&from) && !protocol.contains(&to) {
					tainted.push(to);
				}
			}
		}
	}
	if on(cfg.ceilings.health) || on(cfg.ceilings.gain) {
		position_findings(t, m, &loosened(&legs), &snap.views, at, cfg, &mut findings);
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
		borrows: legs
			.iter()
			.filter(|l| !l.collateral && l.amount > 0)
			.map(|l| (l.reserve.0, l.who, l.amount as u128))
			.collect(),
		findings,
		tainted,
	}
}

fn hex(bytes: &[u8]) -> String {
	format!("0x{}", ::hex::encode(bytes))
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
		}),
		Finding::Health { user, health, .. } => serde_json::json!({
			"user": hex(user),
			"oracle": health.oracle,
			"hist": health.hist,
			"pool": health.pool,
			"outside": health.outside,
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
			account, source, gain, ..
		} => serde_json::json!({
			"account": hex(account),
			"source": source.as_str(),
			"gainUsd": gain.gain,
			"stakeUsd": gain.stake,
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
	};
	format!("{} {}: {what}", f.rule(), f.zone().as_str())
}

#[cfg(test)]
mod tests {
	use super::*;
	use cerebro_core::lending::Gain;
	use cerebro_core::BlockHash;

	const POOL: H160 = H160(DEFAULT_POOL);
	const SPY: H160 = H160([0x11; 20]);
	const USDT: H160 = H160([0x22; 20]);
	const USER: H160 = H160([0x99; 20]);

	/// Answers EVM calls from a table keyed by `(contract, calldata)`.
	#[derive(Default)]
	struct Calls(BTreeMap<([u8; 20], Vec<u8>), Vec<u8>>, std::cell::Cell<u32>);

	impl Calls {
		fn on(&mut self, to: H160, selector: [u8; 4], args: &[[u8; 32]], out: Vec<[u8; 32]>) {
			let mut data = selector.to_vec();
			args.iter().for_each(|a| data.extend_from_slice(a));
			self.0.insert((to.0, data), out.concat());
		}
	}

	impl Transport for Calls {
		fn storage_many(&self, keys: &[Vec<u8>], _at: BlockHash) -> Result<Vec<Option<Vec<u8>>>, String> {
			Ok(vec![None; keys.len()])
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
	};
	const NONE: Ceilings = Ceilings {
		config: Action::Off,
		price: Action::Off,
		health: Action::Off,
		flow: Action::Off,
		exit: Action::Off,
		gain: Action::Off,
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
			before: None,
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
			before: None,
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
			before: None,
		};

		let s = screen(&t, H256::zero(), &m, &tx, &watch_with_history(), &cfg());

		let [Finding::Health { user, health, zone }] = &s.findings[..] else {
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
			before: None,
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
			before: None,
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
			before: None,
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
			before: None,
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
			},
			zone: Zone::Alarming,
		}
	}

	#[test]
	fn observe_should_find_alarming_price_step_when_imported_block_moved_the_price() {
		let m = market();
		let w = watch_with_history();
		let prices = vec![Some(1.0), None, Some(2_000_000_000.0)];
		let snap = w.snapshot(&m, &prices, 100, &cfg());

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

		let views = w.views(&m, &[Some(1.0), None, Some(738.96235349)], 101, &cfg());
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
		assert_eq!(w.flows.assess(&USDT.0, &USER.0, 100, 1_000, 0).window_share, 0.1);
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
			before: None,
		};

		let s = screen(&t, H256::zero(), &m, &tx, &w, &cfg());

		// The borrow didn't move the price, so only its health is found.
		let [Finding::Health { user, health, zone }] = &s.findings[..] else {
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
			before: None,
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
			before: None,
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
			before: None,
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
}
