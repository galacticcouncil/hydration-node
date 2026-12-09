//! Regression fixture: a solution that sold apyUSD into stableswap pool 146 while the pool refused
//! that direction. `Stableswap::AssetTradability(146, 46)` was `BUY | REMOVE_LIQUIDITY`, so the
//! pallet rejected the whole solution with `NotAllowed`, block after block.
//!
//! The fixture is the raw `IceSolverApi_solver_input` result at mainnet block 17915657 (spec 463).
//! The shipped snapshot carries no tradability; `storage` stands in for the node's storage read.

use amm_simulator::stableswap::Simulator as StableswapSimulator;
use amm_simulator::HydrationSimulator;
use codec::Decode;
use hydradx_runtime::{ice_simulator_provider, HydrationSimulators, Runtime, SimulatorPriceDenom, SmartRouteFinder};
use hydradx_traits::amm::{AmmSimulator, SimulatorConfig, SimulatorError, SimulatorSet, TradeResult};
use hydradx_traits::router::PoolType;
use ice_solver::{IceSolver, SolverOptions};
use ice_support::{AssetId, Balance, Intent, IntentData, IntentId, Partial, Solution, SwapData};
use pallet_ice_runtime_api::SolverInput;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::Arc;

const APYUSD: AssetId = 46;
const HOLLAR: AssetId = 222;
const POOL: AssetId = 146;
const ONE: Balance = 1_000_000_000_000_000_000;

const APYUSD_SELLERS: [IntentId; 4] = [
	33144046370632449282816344080435,
	33144089314652652878652506128445,
	33144115877964119020406833168453,
	33144129048939387649026686992456,
];
const BUYER: IntentId = 1;

/// `Stableswap::AssetTradability(146, 46)` as the mainnet node read it at the fixture block.
const APYUSD_TRADABILITY_KEY: &str = "58972220a05bbe4c157921de509b5316ac9cb06b4d9903a0e21485d4124268386d0f8cdefa33f6dc9c046e4d1c1dec65920000002da4f3c07ffd328074ef96b9354ff00e2e000000";
const BUY_AND_REMOVE_LIQUIDITY: u8 = 0x0a;

thread_local! {
	static ED: RefCell<BTreeMap<AssetId, Balance>> = const { RefCell::new(BTreeMap::new()) };
}

struct FixtureConfig;
impl SimulatorConfig for FixtureConfig {
	type Simulators = HydrationSimulators;
	type RouteDiscovery = SmartRouteFinder<HydrationSimulators>;
	type PriceDenominator = SimulatorPriceDenom;

	fn existential_deposit(asset_id: AssetId) -> Balance {
		ED.with(|m| m.borrow().get(&asset_id).copied().unwrap_or(0))
	}
}

type Solver = ice_solver::v4::Solver<HydrationSimulator<FixtureConfig>>;
type State = <HydrationSimulators as SimulatorSet>::State;
type Stableswap = StableswapSimulator<ice_simulator_provider::Stableswap<Runtime>>;

fn load() -> SolverInput {
	let bytes = hex::decode(include_str!("fixtures/mainnet_17915657_apyusd_sell_disabled.hex").trim()).unwrap();
	Option::<SolverInput>::decode(&mut &bytes[..]).unwrap().unwrap()
}

fn storage(key: &[u8]) -> Option<Vec<u8>> {
	(key == hex::decode(APYUSD_TRADABILITY_KEY).unwrap()).then(|| vec![BUY_AND_REMOVE_LIQUIDITY])
}

fn shipped_state(input: &SolverInput) -> State {
	State::decode(&mut &input.state[..]).unwrap()
}

fn state_with_flags(input: &SolverInput) -> State {
	let mut state = shipped_state(input);
	Arc::make_mut(&mut state.1).fill_asset_tradability::<Runtime>(storage);
	state
}

/// Sells 100 units of `asset_in` through the stableswap simulator alone.
fn pool_sell(asset_in: AssetId, asset_out: AssetId, state: &State) -> Result<TradeResult, SimulatorError> {
	<Stableswap as AmmSimulator>::simulate_sell(asset_in, asset_out, 100 * ONE, 0, &state.1).map(|(_, trade)| trade)
}

fn solve(input: SolverInput, state: State) -> Solution {
	ED.with(|m| *m.borrow_mut() = input.existential_deposits.iter().copied().collect());
	let min_outs = input.min_amount_out.iter().copied().collect();
	Solver::solve_with_options(input.intents, min_outs, state, input.fee, &SolverOptions::default()).unwrap()
}

fn resolved_ids(solution: &Solution) -> Vec<IntentId> {
	let mut ids: Vec<IntentId> = solution.resolved_intents.iter().map(|r| r.id).collect();
	ids.sort_unstable();
	ids
}

fn resolved(solution: &Solution, id: IntentId) -> Option<(Balance, Balance)> {
	solution
		.resolved_intents
		.iter()
		.find(|r| r.id == id)
		.map(|r| (r.data.amount_in(), r.data.amount_out()))
}

fn pool_146_hops(solution: &Solution, asset_in: AssetId, asset_out: AssetId) -> usize {
	solution
		.trades
		.iter()
		.flat_map(|trade| trade.route.iter())
		.filter(|hop| hop.pool == PoolType::Stableswap(POOL) && hop.asset_in == asset_in && hop.asset_out == asset_out)
		.count()
}

fn hollar_for_apyusd(amount_in: Balance) -> Intent {
	Intent {
		id: BUYER,
		data: IntentData::Swap(SwapData {
			asset_in: HOLLAR,
			asset_out: APYUSD,
			amount_in,
			amount_out: ONE,
			partial: Partial::No,
		}),
	}
}

#[test]
fn fill_asset_tradability_should_read_the_mainnet_entry_when_storage_holds_it() {
	let state = state_with_flags(&load());

	let restricted: Vec<((AssetId, AssetId), u8)> = state.1.tradability.iter().map(|(k, v)| (*k, v.bits())).collect();
	assert_eq!(restricted, vec![((POOL, APYUSD), BUY_AND_REMOVE_LIQUIDITY)]);
}

#[test]
fn simulate_sell_should_fail_when_apyusd_is_sold_into_pool_146() {
	let state = state_with_flags(&load());

	assert_eq!(pool_sell(APYUSD, HOLLAR, &state), Err(SimulatorError::Other));
}

#[test]
fn simulate_sell_should_fail_when_apyusd_is_added_as_liquidity_to_pool_146() {
	let state = state_with_flags(&load());

	assert_eq!(pool_sell(APYUSD, POOL, &state), Err(SimulatorError::Other));
}

#[test]
fn simulate_sell_should_price_apyusd_purchase_as_unrestricted_when_only_its_sale_is_disabled() {
	let input = load();
	let unrestricted = pool_sell(HOLLAR, APYUSD, &shipped_state(&input));
	assert!(unrestricted.is_ok());

	assert_eq!(pool_sell(HOLLAR, APYUSD, &state_with_flags(&input)), unrestricted);
}

#[test]
fn simulate_sell_should_price_apyusd_withdrawal_as_unrestricted_when_only_its_sale_is_disabled() {
	let input = load();
	let unrestricted = pool_sell(POOL, APYUSD, &shipped_state(&input));
	assert!(unrestricted.is_ok());

	assert_eq!(pool_sell(POOL, APYUSD, &state_with_flags(&input)), unrestricted);
}

const RESOLVED_WITHOUT_APYUSD_SELLERS: [IntentId; 9] = [
	33141371998570131019442159631737,
	33142603208056586689755217936140,
	33143229438124400981613477904240,
	33143229880846258750642716688241,
	33143251906258682759847346192243,
	33143961478716222071459807248380,
	33144135357725860857693339664458,
	33144162142398255883962286096465,
	33144164688048938055880409104466,
];

/// What the mainnet collator built from this state: the solution in block 17915658 that failed.
#[test]
fn solve_should_sell_apyusd_into_pool_146_when_tradability_is_not_filled() {
	let input = load();
	let state = shipped_state(&input);

	let solution = solve(input, state);

	let mut expected = [&RESOLVED_WITHOUT_APYUSD_SELLERS[..], &APYUSD_SELLERS[..]].concat();
	expected.sort_unstable();
	assert_eq!(resolved_ids(&solution), expected);
	assert_eq!(pool_146_hops(&solution, APYUSD, HOLLAR), 7);
}

#[test]
fn solve_should_leave_out_apyusd_sellers_when_sell_into_pool_146_is_disabled() {
	let input = load();
	let state = state_with_flags(&input);

	let solution = solve(input, state);

	assert_eq!(resolved_ids(&solution), RESOLVED_WITHOUT_APYUSD_SELLERS);
	assert_eq!(pool_146_hops(&solution, APYUSD, HOLLAR), 0);
}

#[test]
fn solve_should_buy_apyusd_from_pool_146_when_only_its_sale_is_disabled() {
	let mut input = load();
	input.intents.retain(|i| !APYUSD_SELLERS.contains(&i.id));
	input.intents.push(hollar_for_apyusd(1_000 * ONE));
	let state = state_with_flags(&input);

	let solution = solve(input, state);

	assert_eq!(
		resolved(&solution, BUYER),
		Some((1_000 * ONE, 752_539_820_641_054_162_199))
	);
	assert_eq!(pool_146_hops(&solution, HOLLAR, APYUSD), 3);
}

#[test]
fn solve_should_not_sell_apyusd_into_pool_146_when_a_larger_buyer_meets_the_sellers() {
	let mut input = load();
	input.intents.push(hollar_for_apyusd(5_000 * ONE));
	let state = state_with_flags(&input);

	let solution = solve(input, state);

	// The sellers are matched against the buyer, so nothing has to be sold into the pool.
	let mut expected = [&[BUYER][..], &RESOLVED_WITHOUT_APYUSD_SELLERS[..], &APYUSD_SELLERS[..]].concat();
	expected.sort_unstable();
	assert_eq!(resolved_ids(&solution), expected);
	assert_eq!(pool_146_hops(&solution, APYUSD, HOLLAR), 0);
}

#[test]
fn solve_should_not_sell_apyusd_into_pool_146_when_a_smaller_buyer_meets_the_sellers() {
	let mut input = load();
	input.intents.push(hollar_for_apyusd(100 * ONE));
	let state = state_with_flags(&input);

	let solution = solve(input, state);

	let mut expected = [&[BUYER][..], &RESOLVED_WITHOUT_APYUSD_SELLERS[..]].concat();
	expected.sort_unstable();
	assert_eq!(resolved_ids(&solution), expected);
	assert_eq!(pool_146_hops(&solution, APYUSD, HOLLAR), 0);
}
