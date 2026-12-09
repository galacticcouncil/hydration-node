//! Stableswap tradability in the ICE solver and the liquidation worker: the simulator must refuse
//! exactly the hops the pallet refuses with `NotAllowed`, and keep trading the directions the flags
//! leave open.
//!
//! Pool 112 holds HOLLAR and sUSDS, and sUSDS has no other venue. Solutions are built the way a
//! collator builds them: the shipped snapshot, decoded, with the flags read from raw storage.

use super::harness::{CombinedSimulatorState, V4Solver};
use super::PATH_TO_SNAPSHOT;
use crate::driver::HydrationTestDriver;
use crate::polkadot_test_net::{TestNet, ALICE, BOB, CHARLIE};
use amm_simulator::stableswap::Simulator as StableswapSimulator;
use codec::{Decode, Encode};
use frame_support::storage::unhashed;
use frame_support::{assert_ok, BoundedVec};
use hydradx_runtime::{ice_simulator_provider, Currencies, Router, Runtime, RuntimeOrigin, Stableswap, System};
use hydradx_traits::amm::{AmmSimulator, RouteDiscovery, SimulatorConfig, SimulatorError, SimulatorSet, TradeResult};
use hydradx_traits::router::{PoolType, Trade};
use hydradx_traits::stableswap::AssetAmount;
use ice_support::{AssetId, Balance, Solution};
use orml_traits::MultiCurrency;
use pallet_stableswap::types::Tradability;
use primitives::AccountId;
use sp_runtime::DispatchResult;
use std::sync::Arc;
use xcm_emulator::Network;

type Sim = StableswapSimulator<ice_simulator_provider::Stableswap<Runtime>>;
type Simulators = <hydradx_runtime::HydrationSimulatorConfig as SimulatorConfig>::Simulators;
type Routes = <hydradx_runtime::HydrationSimulatorConfig as SimulatorConfig>::RouteDiscovery;

const HDX: AssetId = 0;
const BNC: AssetId = 14;
const HOLLAR: AssetId = 222;
const SUSDS: AssetId = 1000745;
const SUSDE: AssetId = 1000625;
const AUSDC: AssetId = 1003;
const POOL: AssetId = 112;
const SUSDE_POOL: AssetId = 113;
const AUSDC_POOL: AssetId = 110;
/// Pool 105 holds USDT (21), USDC (23) and HOLLAR; both stablecoins have six decimals.
const TRI_POOL: AssetId = 105;
const USDT: AssetId = 21;
const USDC: AssetId = 23;
const STABLE_AMOUNT: Balance = 1_000 * 1_000_000;
const ONE: Balance = 1_000_000_000_000_000_000;
const AMOUNT: Balance = 1_000 * ONE;

#[derive(Clone, Copy)]
enum Side {
	Sell,
	Buy,
}

fn all_but(operation: Tradability) -> Tradability {
	Tradability::default() - operation
}

/// The state of apyUSD in mainnet pool 146: it can be bought and withdrawn, not sold or added.
fn buy_and_remove_only() -> Tradability {
	Tradability::BUY | Tradability::REMOVE_LIQUIDITY
}

fn set_tradability(pool_id: AssetId, asset_id: AssetId, state: Tradability) {
	assert_ok!(Stableswap::set_asset_tradable_state(
		RuntimeOrigin::root(),
		pool_id,
		asset_id,
		state
	));
}

fn mint(who: &AccountId, asset_id: AssetId, amount: Balance) {
	assert_ok!(Currencies::update_balance(
		RuntimeOrigin::root(),
		who.clone(),
		asset_id,
		amount as i128
	));
}

/// HOLLAR is an ERC20 and cannot be minted here, so it is bought with sUSDe in pool 113.
fn fund_hollar(who: &AccountId, susde: Balance) {
	mint(who, SUSDE, susde);
	assert_ok!(Stableswap::sell(
		RuntimeOrigin::signed(who.clone()),
		SUSDE_POOL,
		SUSDE,
		HOLLAR,
		susde,
		0
	));
}

fn node_state() -> CombinedSimulatorState {
	let shipped = Simulators::initial_state().encode();
	let mut state = CombinedSimulatorState::decode(&mut &shipped[..]).expect("shipped snapshot decodes");
	Arc::make_mut(&mut state.1).fill_asset_tradability::<Runtime>(unhashed::get_raw);
	state
}

fn solve_with(state: CombinedSimulatorState) -> Solution {
	let call = pallet_ice::Pallet::<Runtime>::run(
		System::block_number(),
		|intents: Vec<ice_support::Intent>,
		 limits: Vec<(ice_support::IntentId, Balance)>,
		 _state: CombinedSimulatorState| {
			V4Solver::solve_with_limits(
				intents,
				limits.into_iter().collect(),
				state,
				pallet_ice::ProtocolFee::<Runtime>::get(),
			)
			.ok()
		},
	)
	.expect("solver must produce a solution");
	let pallet_ice::Call::submit_solution { solution, .. } = call else {
		panic!("expected submit_solution call");
	};
	solution
}

fn solve_on_node_path() -> Solution {
	solve_with(node_state())
}

fn submit(solution: Solution) -> DispatchResult {
	pallet_ice::Pallet::<Runtime>::submit_solution(RuntimeOrigin::none(), solution)
		.map(|_| ())
		.map_err(|e| e.error)
}

/// (asset_in, asset_out, amount_in, amount_out) of every resolved intent.
fn fills(solution: &Solution) -> Vec<(AssetId, AssetId, Balance, Balance)> {
	let mut fills: Vec<_> = solution
		.resolved_intents
		.iter()
		.map(|r| {
			(
				r.data.asset_in(),
				r.data.asset_out(),
				r.data.amount_in(),
				r.data.amount_out(),
			)
		})
		.collect();
	fills.sort_unstable();
	fills
}

/// Hops of the solution's trades that take `asset_in` into stableswap pool `pool_id`.
fn hops_into(solution: &Solution, pool_id: AssetId, asset_in: AssetId) -> usize {
	solution
		.trades
		.iter()
		.flat_map(|trade| trade.route.iter())
		.filter(|hop| hop.pool == PoolType::Stableswap(pool_id) && hop.asset_in == asset_in)
		.count()
}

/// (asset_in, asset_out) of the intents still stored.
fn open_intents() -> Vec<(AssetId, AssetId)> {
	let mut pairs: Vec<_> = pallet_intent::Pallet::<Runtime>::get_valid_intents()
		.iter()
		.map(|(_, intent)| (intent.data.asset_in(), intent.data.asset_out()))
		.collect();
	pairs.sort_unstable();
	pairs
}

/// `amount` is sold on `Side::Sell` and bought on `Side::Buy`.
fn simulate(side: Side, asset_in: AssetId, asset_out: AssetId, amount: Balance) -> Result<TradeResult, SimulatorError> {
	let state = node_state();
	match side {
		Side::Sell => <Sim as AmmSimulator>::simulate_sell(asset_in, asset_out, amount, 0, &state.1),
		Side::Buy => <Sim as AmmSimulator>::simulate_buy(asset_in, asset_out, amount, Balance::MAX, &state.1),
	}
	.map(|(_, trade)| trade)
}

fn execute(side: Side, pool_id: AssetId, asset_in: AssetId, asset_out: AssetId, amount: Balance) -> DispatchResult {
	let origin = RuntimeOrigin::signed(ALICE.into());
	let route = BoundedVec::truncate_from(vec![Trade {
		pool: PoolType::Stableswap(pool_id),
		asset_in,
		asset_out,
	}]);
	match side {
		Side::Sell => Router::sell(origin, asset_in, asset_out, amount, 0, route),
		Side::Buy => Router::buy(origin, asset_in, asset_out, amount, Balance::MAX, route),
	}
}

fn assert_hop_refused(side: Side, asset_in: AssetId, asset_out: AssetId) {
	assert_hop_refused_in(POOL, side, asset_in, asset_out, AMOUNT)
}

fn assert_hop_refused_in(pool_id: AssetId, side: Side, asset_in: AssetId, asset_out: AssetId, amount: Balance) {
	assert_eq!(simulate(side, asset_in, asset_out, amount), Err(SimulatorError::Other));
	assert_eq!(
		execute(side, pool_id, asset_in, asset_out, amount),
		Err(pallet_stableswap::Error::<Runtime>::NotAllowed.into())
	);
}

fn assert_hop_matches_pallet(side: Side, asset_in: AssetId, asset_out: AssetId) {
	assert_hop_matches_pallet_in(POOL, side, asset_in, asset_out, AMOUNT)
}

fn assert_hop_matches_pallet_in(pool_id: AssetId, side: Side, asset_in: AssetId, asset_out: AssetId, amount: Balance) {
	let alice: AccountId = ALICE.into();
	let simulated = simulate(side, asset_in, asset_out, amount).expect("the allowed hop simulates");
	let in_before = Currencies::free_balance(asset_in, &alice);
	let out_before = Currencies::free_balance(asset_out, &alice);

	assert_ok!(execute(side, pool_id, asset_in, asset_out, amount));

	let executed = TradeResult::new(
		in_before - Currencies::free_balance(asset_in, &alice),
		Currencies::free_balance(asset_out, &alice) - out_before,
	);
	assert_eq!(simulated, executed);
}

/// Runs `test` on the snapshot with Alice holding sUSDS, HOLLAR and shares of pool 112.
fn with_funded_alice(test: impl FnOnce()) {
	TestNet::reset();
	HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT).execute(|| {
		let alice: AccountId = ALICE.into();
		mint(&alice, SUSDS, 100_000 * ONE);
		assert_ok!(Stableswap::add_assets_liquidity(
			RuntimeOrigin::signed(alice.clone()),
			POOL,
			BoundedVec::truncate_from(vec![AssetAmount::new(SUSDS, 50_000 * ONE)]),
			0
		));
		fund_hollar(&alice, 10_000 * ONE);
		test();
	});
}

#[test]
fn sell_hop_should_be_refused_by_simulator_and_pallet_when_asset_in_lacks_sell() {
	with_funded_alice(|| {
		set_tradability(POOL, SUSDS, all_but(Tradability::SELL));

		assert_hop_refused(Side::Sell, SUSDS, HOLLAR);
	});
}

#[test]
fn buy_hop_should_be_refused_by_simulator_and_pallet_when_asset_in_lacks_sell() {
	with_funded_alice(|| {
		set_tradability(POOL, SUSDS, all_but(Tradability::SELL));

		assert_hop_refused(Side::Buy, SUSDS, HOLLAR);
	});
}

#[test]
fn sell_hop_should_be_refused_by_simulator_and_pallet_when_asset_out_lacks_buy() {
	with_funded_alice(|| {
		set_tradability(POOL, SUSDS, all_but(Tradability::BUY));

		assert_hop_refused(Side::Sell, HOLLAR, SUSDS);
	});
}

#[test]
fn buy_hop_should_be_refused_by_simulator_and_pallet_when_asset_out_lacks_buy() {
	with_funded_alice(|| {
		set_tradability(POOL, SUSDS, all_but(Tradability::BUY));

		assert_hop_refused(Side::Buy, HOLLAR, SUSDS);
	});
}

#[test]
fn sell_hop_should_be_refused_by_simulator_and_pallet_when_deposited_asset_lacks_add_liquidity() {
	with_funded_alice(|| {
		set_tradability(POOL, SUSDS, all_but(Tradability::ADD_LIQUIDITY));

		assert_hop_refused(Side::Sell, SUSDS, POOL);
	});
}

#[test]
fn buy_hop_should_be_refused_by_simulator_and_pallet_when_deposited_asset_lacks_add_liquidity() {
	with_funded_alice(|| {
		set_tradability(POOL, SUSDS, all_but(Tradability::ADD_LIQUIDITY));

		assert_hop_refused(Side::Buy, SUSDS, POOL);
	});
}

#[test]
fn sell_hop_should_be_refused_by_simulator_and_pallet_when_withdrawn_asset_lacks_remove_liquidity() {
	with_funded_alice(|| {
		set_tradability(POOL, SUSDS, all_but(Tradability::REMOVE_LIQUIDITY));

		assert_hop_refused(Side::Sell, POOL, SUSDS);
	});
}

#[test]
fn buy_hop_should_be_refused_by_simulator_and_pallet_when_withdrawn_asset_lacks_remove_liquidity() {
	with_funded_alice(|| {
		set_tradability(POOL, SUSDS, all_but(Tradability::REMOVE_LIQUIDITY));

		assert_hop_refused(Side::Buy, POOL, SUSDS);
	});
}

#[test]
fn sell_hop_should_match_pallet_when_buying_an_asset_that_cannot_be_sold() {
	with_funded_alice(|| {
		set_tradability(POOL, SUSDS, buy_and_remove_only());

		assert_hop_matches_pallet(Side::Sell, HOLLAR, SUSDS);
	});
}

#[test]
fn buy_hop_should_match_pallet_when_buying_an_asset_that_cannot_be_sold() {
	with_funded_alice(|| {
		set_tradability(POOL, SUSDS, buy_and_remove_only());

		assert_hop_matches_pallet(Side::Buy, HOLLAR, SUSDS);
	});
}

#[test]
fn sell_hop_should_match_pallet_when_withdrawing_an_asset_that_cannot_be_sold() {
	with_funded_alice(|| {
		set_tradability(POOL, SUSDS, buy_and_remove_only());

		assert_hop_matches_pallet(Side::Sell, POOL, SUSDS);
	});
}

#[test]
fn buy_hop_should_match_pallet_when_withdrawing_an_asset_that_cannot_be_sold() {
	with_funded_alice(|| {
		set_tradability(POOL, SUSDS, buy_and_remove_only());

		assert_hop_matches_pallet(Side::Buy, POOL, SUSDS);
	});
}

#[test]
fn sell_hop_should_match_pallet_when_only_liquidity_flags_are_disabled() {
	with_funded_alice(|| {
		set_tradability(POOL, SUSDS, Tradability::SELL | Tradability::BUY);

		assert_hop_matches_pallet(Side::Sell, SUSDS, HOLLAR);
	});
}

#[test]
fn sell_hop_should_match_pallet_when_depositing_an_asset_that_cannot_be_swapped() {
	with_funded_alice(|| {
		set_tradability(POOL, SUSDS, Tradability::ADD_LIQUIDITY | Tradability::REMOVE_LIQUIDITY);

		assert_hop_matches_pallet(Side::Sell, SUSDS, POOL);
	});
}

#[test]
fn fill_asset_tradability_should_read_every_stored_entry_when_flags_are_set_on_chain() {
	TestNet::reset();
	HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT).execute(|| {
		set_tradability(POOL, SUSDS, buy_and_remove_only());
		set_tradability(AUSDC_POOL, HOLLAR, Tradability::FROZEN);

		let stored: Vec<((AssetId, AssetId), u8)> = node_state()
			.1
			.tradability
			.iter()
			.map(|(key, state)| (*key, state.bits()))
			.collect();

		// Pool 690 carries two entries in the snapshot, both fully tradable.
		assert_eq!(
			stored,
			vec![
				((AUSDC_POOL, HOLLAR), 0x00),
				((POOL, SUSDS), 0x0a),
				((690, 15), 0x0f),
				((690, 1001), 0x0f),
			]
		);
	});
}

#[test]
fn shipped_snapshot_should_not_change_when_tradability_is_filled() {
	TestNet::reset();
	HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT).execute(|| {
		set_tradability(POOL, SUSDS, buy_and_remove_only());
		let shipped = Simulators::initial_state().encode();

		assert_eq!(node_state().encode(), shipped);
	});
}

/// The mainnet stall: one intent whose only route sells an asset the pool refuses.
#[test]
fn solution_should_execute_without_the_seller_when_its_only_route_sells_an_asset_that_cannot_be_sold() {
	TestNet::reset();
	let alice: AccountId = ALICE.into();
	let charlie: AccountId = CHARLIE.into();
	let hdx_amount: Balance = 2_000_000_000_000_000;

	HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT)
		.endow_account(alice.clone(), SUSDS, 10 * AMOUNT)
		.endow_account(charlie.clone(), HDX, 10 * hdx_amount)
		.submit_swap_intent(alice.clone(), SUSDS, HOLLAR, AMOUNT, 900 * ONE, Some(10))
		.submit_swap_intent(charlie.clone(), HDX, BNC, hdx_amount, 20_000_000_000_000, Some(10))
		.execute(|| {
			set_tradability(POOL, SUSDS, buy_and_remove_only());
			let routes = Routes::discover_routes(SUSDS, HOLLAR, &node_state()).expect("sUSDS has a route");
			assert!(routes
				.iter()
				.all(|route| route[0].pool == PoolType::Stableswap(POOL) && route[0].asset_in == SUSDS));

			let solution = solve_on_node_path();

			assert_eq!(fills(&solution), vec![(HDX, BNC, hdx_amount, 134_855_833_027_664)]);
			assert_eq!(hops_into(&solution, POOL, SUSDS), 0);
			assert_ok!(submit(solution));
			assert_eq!(open_intents(), vec![(SUSDS, HOLLAR)]);
		});
}

/// What a client without the flags builds from the same state.
#[test]
fn solution_should_fail_with_not_allowed_when_tradability_is_not_filled() {
	TestNet::reset();
	let alice: AccountId = ALICE.into();

	HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT)
		.endow_account(alice.clone(), SUSDS, 10 * AMOUNT)
		.submit_swap_intent(alice.clone(), SUSDS, HOLLAR, AMOUNT, 900 * ONE, Some(10))
		.execute(|| {
			set_tradability(POOL, SUSDS, buy_and_remove_only());

			let solution = solve_with(Simulators::initial_state());

			assert_eq!(hops_into(&solution, POOL, SUSDS), 1);
			assert_eq!(
				submit(solution),
				Err(pallet_stableswap::Error::<Runtime>::NotAllowed.into())
			);
		});
}

#[test]
fn solution_should_execute_when_an_intent_buys_an_asset_that_cannot_be_sold() {
	TestNet::reset();
	let bob: AccountId = BOB.into();

	HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT)
		.execute(|| fund_hollar(&bob, 10_000 * ONE))
		.submit_swap_intent(bob.clone(), HOLLAR, SUSDS, AMOUNT, 600 * ONE, Some(10))
		.execute(|| {
			set_tradability(POOL, SUSDS, buy_and_remove_only());
			let susds_before = Currencies::free_balance(SUSDS, &bob);

			let solution = solve_on_node_path();

			assert_eq!(
				fills(&solution),
				vec![(HOLLAR, SUSDS, AMOUNT, 912_769_694_369_834_956_236)]
			);
			assert_eq!(hops_into(&solution, POOL, HOLLAR), 1);
			assert_ok!(submit(solution));
			assert_eq!(
				Currencies::free_balance(SUSDS, &bob) - susds_before,
				912_770_607_140_442_096_680
			);
			assert_eq!(open_intents(), vec![]);
		});
}

#[test]
fn solution_should_execute_when_a_larger_buyer_meets_the_seller_of_an_asset_that_cannot_be_sold() {
	TestNet::reset();
	let alice: AccountId = ALICE.into();
	let bob: AccountId = BOB.into();

	HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT)
		.endow_account(alice.clone(), SUSDS, 10 * AMOUNT)
		.execute(|| fund_hollar(&bob, 10_000 * ONE))
		.submit_swap_intent(alice.clone(), SUSDS, HOLLAR, AMOUNT, 900 * ONE, Some(10))
		.submit_swap_intent(bob.clone(), HOLLAR, SUSDS, 5 * AMOUNT, 3_000 * ONE, Some(10))
		.execute(|| {
			set_tradability(POOL, SUSDS, buy_and_remove_only());

			let solution = solve_on_node_path();

			// The seller is matched against the buyer, so no sUSDS is sold into the pool.
			assert_eq!(
				fills(&solution),
				vec![
					(HOLLAR, SUSDS, 5 * AMOUNT, 4_564_257_420_015_050_005_034),
					(SUSDS, HOLLAR, AMOUNT, 1_094_447_971_354_125_678_163),
				]
			);
			assert_eq!(hops_into(&solution, POOL, SUSDS), 0);
			assert_ok!(submit(solution));
			assert_eq!(open_intents(), vec![]);
		});
}

#[test]
fn solution_should_execute_when_a_smaller_buyer_meets_the_seller_of_an_asset_that_cannot_be_sold() {
	TestNet::reset();
	let alice: AccountId = ALICE.into();
	let bob: AccountId = BOB.into();

	HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT)
		.endow_account(alice.clone(), SUSDS, 10 * AMOUNT)
		.execute(|| fund_hollar(&bob, 10_000 * ONE))
		.submit_swap_intent(alice.clone(), SUSDS, HOLLAR, AMOUNT, 900 * ONE, Some(10))
		.submit_swap_intent(bob.clone(), HOLLAR, SUSDS, 100 * ONE, 60 * ONE, Some(10))
		.execute(|| {
			set_tradability(POOL, SUSDS, buy_and_remove_only());

			let solution = solve_on_node_path();

			assert_eq!(
				fills(&solution),
				vec![(HOLLAR, SUSDS, 100 * ONE, 91_278_645_601_366_380_875)]
			);
			assert_eq!(hops_into(&solution, POOL, SUSDS), 0);
			assert_ok!(submit(solution));
			assert_eq!(open_intents(), vec![(SUSDS, HOLLAR)]);
		});
}

#[test]
fn solution_should_execute_when_only_liquidity_flags_are_disabled_for_the_sold_asset() {
	TestNet::reset();
	let alice: AccountId = ALICE.into();

	HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT)
		.endow_account(alice.clone(), SUSDS, 10 * AMOUNT)
		.submit_swap_intent(alice.clone(), SUSDS, HOLLAR, AMOUNT, 900 * ONE, Some(10))
		.execute(|| {
			set_tradability(POOL, SUSDS, Tradability::SELL | Tradability::BUY);

			let solution = solve_on_node_path();

			assert_eq!(
				fills(&solution),
				vec![(SUSDS, HOLLAR, AMOUNT, 1_094_641_414_975_655_568_182)]
			);
			assert_eq!(hops_into(&solution, POOL, SUSDS), 1);
			assert_ok!(submit(solution));
			assert_eq!(open_intents(), vec![]);
		});
}

/// HOLLAR reaches aUSDC directly through pool 110 and over three longer routes.
#[test]
fn solution_should_route_around_the_pool_when_the_sold_asset_cannot_be_sold_into_it() {
	TestNet::reset();
	let alice: AccountId = ALICE.into();

	HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT)
		.execute(|| fund_hollar(&alice, 10_000 * ONE))
		.submit_swap_intent(alice.clone(), HOLLAR, AUSDC, AMOUNT, 900_000_000, Some(10))
		.execute(|| {
			set_tradability(AUSDC_POOL, HOLLAR, all_but(Tradability::SELL));

			let solution = solve_on_node_path();

			assert_eq!(fills(&solution), vec![(HOLLAR, AUSDC, AMOUNT, 997_387_823)]);
			assert_eq!(hops_into(&solution, AUSDC_POOL, HOLLAR), 0);
			assert_ok!(submit(solution));
			assert_eq!(open_intents(), vec![]);
		});
}

fn with_stables_and_frozen_usdt(test: impl FnOnce()) {
	TestNet::reset();
	HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT).execute(|| {
		let alice: AccountId = ALICE.into();
		mint(&alice, USDT, 100 * STABLE_AMOUNT);
		mint(&alice, USDC, 100 * STABLE_AMOUNT);
		fund_hollar(&alice, 10_000 * ONE);
		set_tradability(TRI_POOL, USDT, Tradability::FROZEN);
		test();
	});
}

#[test]
fn sell_hop_should_match_pallet_when_another_asset_of_the_pool_is_frozen() {
	with_stables_and_frozen_usdt(|| {
		assert_hop_matches_pallet_in(TRI_POOL, Side::Sell, USDC, HOLLAR, STABLE_AMOUNT);
	});
}

#[test]
fn buy_hop_should_match_pallet_when_another_asset_of_the_pool_is_frozen() {
	with_stables_and_frozen_usdt(|| {
		assert_hop_matches_pallet_in(TRI_POOL, Side::Buy, HOLLAR, USDC, STABLE_AMOUNT);
	});
}

#[test]
fn sell_hop_should_be_refused_by_simulator_and_pallet_when_asset_in_is_frozen() {
	with_stables_and_frozen_usdt(|| {
		assert_hop_refused_in(TRI_POOL, Side::Sell, USDT, HOLLAR, STABLE_AMOUNT);
	});
}

#[test]
fn sell_hop_should_be_refused_by_simulator_and_pallet_when_asset_out_is_frozen() {
	with_stables_and_frozen_usdt(|| {
		assert_hop_refused_in(TRI_POOL, Side::Sell, HOLLAR, USDT, AMOUNT);
	});
}

#[test]
fn solution_should_trade_the_other_assets_of_the_pool_when_one_asset_is_frozen() {
	TestNet::reset();
	let alice: AccountId = ALICE.into();

	HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT)
		.endow_account(alice.clone(), USDC, 10 * STABLE_AMOUNT)
		.submit_swap_intent(alice.clone(), USDC, HOLLAR, STABLE_AMOUNT, 900 * ONE, Some(10))
		.execute(|| {
			set_tradability(TRI_POOL, USDT, Tradability::FROZEN);

			let solution = solve_on_node_path();

			assert_eq!(
				fills(&solution),
				vec![(USDC, HOLLAR, STABLE_AMOUNT, 1_002_369_227_594_637_454_291)]
			);
			assert_eq!(hops_into(&solution, TRI_POOL, USDC), 1);
			assert_ok!(submit(solution));
			assert_eq!(open_intents(), vec![]);
		});
}

#[test]
fn solution_should_execute_without_the_frozen_asset_when_the_other_assets_of_the_pool_trade() {
	TestNet::reset();
	let alice: AccountId = ALICE.into();
	let bob: AccountId = BOB.into();

	HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT)
		.endow_account(alice.clone(), USDC, 10 * STABLE_AMOUNT)
		.endow_account(bob.clone(), USDT, 10 * STABLE_AMOUNT)
		.submit_swap_intent(alice.clone(), USDC, HOLLAR, STABLE_AMOUNT, 900 * ONE, Some(10))
		.submit_swap_intent(bob.clone(), USDT, HOLLAR, STABLE_AMOUNT, 900 * ONE, Some(10))
		.execute(|| {
			set_tradability(TRI_POOL, USDT, Tradability::FROZEN);

			let solution = solve_on_node_path();

			assert_eq!(
				fills(&solution),
				vec![(USDC, HOLLAR, STABLE_AMOUNT, 1_002_369_227_594_637_454_291)]
			);
			assert_eq!(hops_into(&solution, TRI_POOL, USDT), 0);
			assert_ok!(submit(solution));
			assert_eq!(open_intents(), vec![(USDT, HOLLAR)]);
		});
}

/// The liquidity snapshot as the liquidation worker builds it: the runtime API result, decoded,
/// with what it does not ship read from raw storage.
fn worker_state() -> pepl_worker::routing::LiquidityState {
	let mut state = worker_state_without_flags();
	pepl_worker::routing::fill_from_storage(&mut state, unhashed::get_raw);
	state
}

fn worker_state_without_flags() -> pepl_worker::routing::LiquidityState {
	let (raw, _) = pallet_ice::Pallet::<Runtime>::liquidity_state();
	pepl_worker::routing::decode_liquidity_state(&raw, "test").expect("snapshot decodes")
}

fn worker_route(
	state: &pepl_worker::routing::LiquidityState,
	asset_in: AssetId,
	asset_out: AssetId,
	amount: Balance,
) -> Option<(Vec<Trade<AssetId>>, Balance)> {
	pepl_worker::routing::best_sell_route(state, asset_in, asset_out, amount).map(|(route, out)| (route.to_vec(), out))
}

fn stableswap_hop(pool_id: AssetId, asset_in: AssetId, asset_out: AssetId) -> Trade<AssetId> {
	Trade {
		pool: PoolType::Stableswap(pool_id),
		asset_in,
		asset_out,
	}
}

fn aave_hop(asset_in: AssetId, asset_out: AssetId) -> Trade<AssetId> {
	Trade {
		pool: PoolType::Aave,
		asset_in,
		asset_out,
	}
}

/// Sells Alice's `amount` along `route`, as the liquidation pallet sells seized collateral.
/// Returns what she received.
fn sell_on_route(
	asset_in: AssetId,
	asset_out: AssetId,
	amount: Balance,
	route: Vec<Trade<AssetId>>,
) -> Result<Balance, sp_runtime::DispatchError> {
	let alice: AccountId = ALICE.into();
	let before = Currencies::free_balance(asset_out, &alice);
	Router::sell(
		RuntimeOrigin::signed(alice.clone()),
		asset_in,
		asset_out,
		amount,
		0,
		BoundedVec::truncate_from(route),
	)?;
	Ok(Currencies::free_balance(asset_out, &alice) - before)
}

#[test]
fn route_decision_should_return_no_route_when_collateral_can_only_be_sold_into_a_pool_that_refuses_it() {
	with_funded_alice(|| {
		set_tradability(POOL, SUSDS, buy_and_remove_only());
		let decision = pepl_worker::LiquidationDecision {
			collateral_asset: SUSDS,
			debt_asset: HOLLAR,
			user: Default::default(),
			debt_to_cover: AMOUNT / 2,
			priority: 0,
			collateral_amount: AMOUNT,
			route: Default::default(),
			valid_until: None,
		};

		assert_eq!(
			pepl_worker::routing::route_decision(
				pepl_worker::InstanceKind::Generic,
				Some(&worker_state()),
				decision,
				"test"
			),
			Err(pepl_worker::routing::Unroutable::NoRoute)
		);
	});
}

// Guard: the route a worker that does not read the flags attaches, and what the chain does with it.
#[test]
fn liquidation_route_should_fail_on_chain_with_not_allowed_when_tradability_is_not_filled() {
	with_funded_alice(|| {
		set_tradability(POOL, SUSDS, buy_and_remove_only());

		let (route, _) = worker_route(&worker_state_without_flags(), SUSDS, HOLLAR, AMOUNT).expect("route found");

		assert_eq!(route, vec![stableswap_hop(POOL, SUSDS, HOLLAR)]);
		assert_eq!(
			sell_on_route(SUSDS, HOLLAR, AMOUNT, route),
			Err(pallet_stableswap::Error::<Runtime>::NotAllowed.into())
		);
	});
}

#[test]
fn liquidation_route_should_execute_for_the_simulated_amount_when_the_debt_asset_cannot_be_sold_into_the_pool() {
	with_funded_alice(|| {
		set_tradability(POOL, SUSDS, buy_and_remove_only());

		let (route, simulated) = worker_route(&worker_state(), HOLLAR, SUSDS, AMOUNT).expect("route found");

		assert_eq!(route, vec![stableswap_hop(POOL, HOLLAR, SUSDS)]);
		assert_eq!(simulated, 913_839_403_530_043_930_338);
		assert_eq!(sell_on_route(HOLLAR, SUSDS, AMOUNT, route), Ok(simulated));
	});
}

#[test]
fn liquidation_route_should_avoid_the_pool_when_collateral_cannot_be_sold_into_it() {
	TestNet::reset();
	HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT).execute(|| {
		fund_hollar(&ALICE.into(), 10_000 * ONE);
		let (direct, _) = worker_route(&worker_state(), HOLLAR, AUSDC, AMOUNT).expect("route found");
		assert_eq!(direct, vec![stableswap_hop(AUSDC_POOL, HOLLAR, AUSDC)]);
		set_tradability(AUSDC_POOL, HOLLAR, all_but(Tradability::SELL));

		let (route, simulated) = worker_route(&worker_state(), HOLLAR, AUSDC, AMOUNT).expect("route found");

		assert_eq!(
			route,
			vec![
				stableswap_hop(111, HOLLAR, 1002),
				aave_hop(1002, 10),
				stableswap_hop(102, 10, 22),
				aave_hop(22, AUSDC),
			]
		);
		assert_eq!(simulated, 997_389_825);
		assert_eq!(sell_on_route(HOLLAR, AUSDC, AMOUNT, route), Ok(simulated));
	});
}

#[test]
fn liquidation_route_should_use_the_pool_when_another_of_its_assets_is_frozen() {
	with_stables_and_frozen_usdt(|| {
		let (route, simulated) = worker_route(&worker_state(), USDC, HOLLAR, STABLE_AMOUNT).expect("route found");

		assert_eq!(route, vec![stableswap_hop(TRI_POOL, USDC, HOLLAR)]);
		assert_eq!(simulated, 1_002_370_229_964_867_419_160);
		assert_eq!(sell_on_route(USDC, HOLLAR, STABLE_AMOUNT, route), Ok(simulated));
	});
}
