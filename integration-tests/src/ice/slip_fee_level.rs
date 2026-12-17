//! Omnipool slip fee level per asset: the ICE simulator must price a lowered asset exactly as
//! the pallet executes it, and the node-side fill must read the same storage the pallet writes.

use super::harness::{enable_slip_fees, set_solver_mode, CombinedSimulatorState, V4Solver};
use super::PATH_TO_SNAPSHOT;
use crate::polkadot_test_net::{TestNet, ALICE, BOB};
use amm_simulator::omnipool::Simulator as OmnipoolSimulator;
use frame_support::assert_ok;
use hydradx_runtime::{ice_simulator_provider, Currencies, Omnipool, Runtime, RuntimeOrigin, System};
use hydradx_traits::amm::AmmSimulator;
use ice_support::{Balance, SolverMode};
use orml_traits::MultiCurrency;
use pallet_omnipool::types::{SlipFeeConfig, SlipFeeLevels};
use primitives::AccountId;
use sp_runtime::Permill;
use std::collections::BTreeMap;
use std::sync::Arc;
use xcm_emulator::Network;

type Sim = OmnipoolSimulator<ice_simulator_provider::Omnipool<Runtime>>;

const HDX: u32 = 0;
const H2O: u32 = 1;
const DOT: u32 = 5;
const BNC: u32 = 14;
const VDOT: u32 = 15;
const VDOT_AMOUNT: Balance = 1_000 * 10_000_000_000;
const BNC_AMOUNT: Balance = 1_000 * 1_000_000_000_000;

fn set_levels(asset_id: u32, level_in: u8, level_out: u8) {
	assert_ok!(Omnipool::set_asset_slip_fee_level(
		RuntimeOrigin::root(),
		asset_id,
		level_in,
		level_out
	));
}

fn levels(level_in: u8, level_out: u8) -> SlipFeeLevels {
	SlipFeeLevels { level_in, level_out }
}

fn endow(asset_id: u32, amount: Balance) {
	assert_ok!(Currencies::update_balance(
		RuntimeOrigin::root(),
		ALICE.into(),
		asset_id,
		amount as i128,
	));
}

/// Sells `asset_in` for `asset_out` once per entry of `trades`, all in one block, each simulated on
/// the snapshot the previous simulation returned and then executed. Returns (simulated, executed)
/// amount out per sell.
fn sell_in_one_block(trades: &[(u32, u32, Balance)]) -> Vec<(Balance, Balance)> {
	let alice: AccountId = ALICE.into();
	let mut state = Sim::snapshot();
	let mut outs = Vec::new();
	for &(asset_in, asset_out, amount) in trades {
		endow(asset_in, amount);
		let (next, simulated) =
			<Sim as AmmSimulator>::simulate_sell(asset_in, asset_out, amount, 0, &state).expect("sell should simulate");
		state = next;
		let before = Currencies::free_balance(asset_out, &alice);
		assert_ok!(Omnipool::sell(
			RuntimeOrigin::signed(alice.clone()),
			asset_in,
			asset_out,
			amount,
			0
		));
		outs.push((
			simulated.amount_out,
			Currencies::free_balance(asset_out, &alice) - before,
		));
	}
	outs
}

fn sell_vdot_for_bnc(count: usize) -> Vec<(Balance, Balance)> {
	sell_in_one_block(&vec![(VDOT, BNC, VDOT_AMOUNT); count])
}

/// Buys `amount_out` of `asset_out`. Returns (simulated, executed) amount in.
fn buy(asset_in: u32, asset_out: u32, amount_out: Balance, endowment: Balance) -> (Balance, Balance) {
	endow(asset_in, endowment);
	let alice: AccountId = ALICE.into();
	let (_, simulated) =
		<Sim as AmmSimulator>::simulate_buy(asset_in, asset_out, amount_out, Balance::MAX, &Sim::snapshot())
			.expect("buy should simulate");
	let before = Currencies::free_balance(asset_in, &alice);
	assert_ok!(Omnipool::buy(
		RuntimeOrigin::signed(alice.clone()),
		asset_out,
		asset_in,
		amount_out,
		Balance::MAX
	));
	(simulated.amount_in, before - Currencies::free_balance(asset_in, &alice))
}

fn rollback<R>(f: impl FnOnce() -> R) -> R {
	frame_support::storage::with_transaction(|| {
		sp_runtime::TransactionOutcome::Rollback(Ok::<_, sp_runtime::DispatchError>(f()))
	})
	.expect("rollback returns the closure's result")
}

/// (vDOT levels, BNC levels): each asset raised on one side and lowered on the other, both ways,
/// plus the boundary corners.
const MIXED_LEVELS: [((u8, u8), (u8, u8)); 4] = [
	((200, 10), (10, 200)),
	((10, 200), (200, 10)),
	((0, 255), (255, 0)),
	((255, 0), (0, 255)),
];

/// Both directions between vDOT and BNC, so each asset is traded as `asset_in` and as `asset_out`.
const SELLS: [(u32, u32, Balance); 2] = [(VDOT, BNC, VDOT_AMOUNT), (BNC, VDOT, BNC_AMOUNT)];

#[test]
fn simulate_sell_should_match_pallet_when_no_level_is_set() {
	TestNet::reset();
	crate::driver::HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT).execute(|| {
		enable_slip_fees();
		assert!(Sim::snapshot().slip_fee_levels.is_empty());
		let outs = sell_vdot_for_bnc(1);
		assert_eq!(outs[0].0, outs[0].1);
	});
}

#[test]
fn simulate_sell_should_match_pallet_when_asset_in_level_is_lowered() {
	TestNet::reset();
	crate::driver::HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT).execute(|| {
		enable_slip_fees();
		set_levels(VDOT, 50, 50);
		let outs = sell_vdot_for_bnc(1);
		assert_eq!(outs[0].0, outs[0].1);
	});
}

#[test]
fn simulate_sell_should_match_pallet_when_both_levels_are_lowered() {
	TestNet::reset();
	crate::driver::HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT).execute(|| {
		enable_slip_fees();
		set_levels(VDOT, 50, 50);
		set_levels(BNC, 10, 10);
		let outs = sell_vdot_for_bnc(1);
		assert_eq!(outs[0].0, outs[0].1);
	});
}

#[test]
fn simulate_sell_should_match_pallet_when_level_is_zero() {
	TestNet::reset();
	crate::driver::HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT).execute(|| {
		enable_slip_fees();
		set_levels(VDOT, 0, 0);
		set_levels(BNC, 0, 0);
		let outs = sell_vdot_for_bnc(1);
		assert_eq!(outs[0].0, outs[0].1);
	});
}

#[test]
fn simulate_buy_should_match_pallet_when_level_is_lowered() {
	TestNet::reset();
	crate::driver::HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT).execute(|| {
		enable_slip_fees();
		set_levels(VDOT, 50, 50);
		set_levels(BNC, 10, 10);
		endow(VDOT, 10 * VDOT_AMOUNT);
		let alice: AccountId = ALICE.into();
		let (_, simulated) = <Sim as AmmSimulator>::simulate_buy(VDOT, BNC, BNC_AMOUNT, Balance::MAX, &Sim::snapshot())
			.expect("buy should simulate");
		let before = Currencies::free_balance(VDOT, &alice);
		assert_ok!(Omnipool::buy(
			RuntimeOrigin::signed(alice.clone()),
			BNC,
			VDOT,
			BNC_AMOUNT,
			Balance::MAX
		));
		assert_eq!(simulated.amount_in, before - Currencies::free_balance(VDOT, &alice));
	});
}

#[test]
fn simulate_sell_should_match_pallet_when_both_levels_are_raised() {
	TestNet::reset();
	crate::driver::HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT).execute(|| {
		enable_slip_fees();
		set_levels(VDOT, 255, 255);
		set_levels(BNC, 150, 150);
		let outs = sell_vdot_for_bnc(1);
		assert_eq!(outs[0].0, outs[0].1);
	});
}

#[test]
fn simulate_buy_should_match_pallet_when_levels_are_raised() {
	TestNet::reset();
	crate::driver::HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT).execute(|| {
		enable_slip_fees();
		set_levels(VDOT, 255, 255);
		set_levels(BNC, 150, 150);
		endow(VDOT, 10 * VDOT_AMOUNT);
		let alice: AccountId = ALICE.into();
		let (_, simulated) = <Sim as AmmSimulator>::simulate_buy(VDOT, BNC, BNC_AMOUNT, Balance::MAX, &Sim::snapshot())
			.expect("buy should simulate");
		let before = Currencies::free_balance(VDOT, &alice);
		assert_ok!(Omnipool::buy(
			RuntimeOrigin::signed(alice.clone()),
			BNC,
			VDOT,
			BNC_AMOUNT,
			Balance::MAX
		));
		assert_eq!(simulated.amount_in, before - Currencies::free_balance(VDOT, &alice));
	});
}

#[test]
fn simulate_sell_should_match_pallet_when_lowered_asset_is_traded_twice_in_one_block() {
	TestNet::reset();
	crate::driver::HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT).execute(|| {
		enable_slip_fees();
		set_levels(VDOT, 50, 50);
		let outs = sell_vdot_for_bnc(2);
		assert_eq!(outs[0].0, outs[0].1);
		// The trade-fee hooks' cut of the first sell's BNC fee leaves the pool and is not in the
		// snapshot; a level applied twice would move the second sell by far more than that.
		assert_eq!(outs[1], (61_457_096_803_937_468, 61_457_084_211_222_172));
	});
}

#[test]
fn simulate_sell_should_keep_raw_q0_in_snapshot_when_asset_level_is_lowered() {
	TestNet::reset();
	crate::driver::HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT).execute(|| {
		enable_slip_fees();
		set_levels(VDOT, 50, 50);
		endow(VDOT, VDOT_AMOUNT);
		let (after_first, _) = <Sim as AmmSimulator>::simulate_sell(VDOT, BNC, VDOT_AMOUNT, 0, &Sim::snapshot())
			.expect("sell should simulate");
		assert_ok!(Omnipool::sell(
			RuntimeOrigin::signed(ALICE.into()),
			VDOT,
			BNC,
			VDOT_AMOUNT,
			0
		));
		// A scaled Q₀ here would make the next trade apply the level twice.
		assert_eq!(
			after_first.slip_fee_hubreserve_at_block_start.get(&VDOT).copied(),
			pallet_omnipool::SlipFeeHubReserveAtBlockStart::<Runtime>::get(VDOT)
		);
	});
}

#[test]
fn simulate_sell_should_match_pallet_when_hub_asset_is_sold_twice_for_lowered_asset() {
	TestNet::reset();
	crate::driver::HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT).execute(|| {
		enable_slip_fees();
		set_levels(HDX, 50, 50);
		let amount: Balance = 25 * 1_000_000_000_000;
		endow(H2O, 2 * amount);
		let alice: AccountId = ALICE.into();
		let mut state = Sim::snapshot();
		let mut outs = Vec::new();
		for _ in 0..2 {
			let (next, simulated) =
				<Sim as AmmSimulator>::simulate_sell(H2O, HDX, amount, 0, &state).expect("sell should simulate");
			state = next;
			let before = Currencies::free_balance(HDX, &alice);
			assert_ok!(Omnipool::sell(
				RuntimeOrigin::signed(alice.clone()),
				H2O,
				HDX,
				amount,
				0
			));
			outs.push((simulated.amount_out, Currencies::free_balance(HDX, &alice) - before));
		}
		// As above, the hooks' cut of the first sell's HDX fee is not in the snapshot.
		assert_eq!(
			outs,
			vec![
				(88_925_378_620_228_963, 88_925_378_620_228_963),
				(88_861_664_010_275_986, 88_861_664_002_059_478),
			]
		);
		assert_eq!(
			state.slip_fee_hubreserve_at_block_start.get(&HDX).copied(),
			pallet_omnipool::SlipFeeHubReserveAtBlockStart::<Runtime>::get(HDX)
		);
	});
}

#[test]
fn fill_slip_fee_levels_should_match_snapshot_levels_when_read_from_raw_storage() {
	TestNet::reset();
	crate::driver::HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT).execute(|| {
		set_levels(VDOT, 50, 50);
		set_levels(BNC, 0, 0);
		let snapshot = Sim::snapshot();
		assert_eq!(
			snapshot.slip_fee_levels,
			BTreeMap::from([(BNC, levels(0, 0)), (VDOT, levels(50, 50))])
		);

		let mut refilled = snapshot.clone();
		refilled.slip_fee_levels.clear();
		refilled.fill_slip_fee_levels::<Runtime>(frame_support::storage::unhashed::get_raw);
		assert_eq!(refilled.slip_fee_levels, snapshot.slip_fee_levels);
	});
}

#[test]
fn fill_slip_fee_levels_should_match_snapshot_levels_when_level_is_raised() {
	TestNet::reset();
	crate::driver::HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT).execute(|| {
		set_levels(VDOT, 255, 255);
		let snapshot = Sim::snapshot();
		assert_eq!(snapshot.slip_fee_levels, BTreeMap::from([(VDOT, levels(255, 255))]));

		let mut refilled = snapshot.clone();
		refilled.slip_fee_levels.clear();
		refilled.fill_slip_fee_levels::<Runtime>(frame_support::storage::unhashed::get_raw);
		assert_eq!(refilled.slip_fee_levels, snapshot.slip_fee_levels);
	});
}

/// A client that does not know the levels prices every asset at the full slip fee. Two intents
/// buying DOT, one selling a lowered asset: the solution is built without the levels and must
/// still execute on chain, where the lowered level applies.
#[test]
fn solution_should_execute_when_snapshot_has_no_slip_fee_levels() {
	TestNet::reset();
	let alice: AccountId = ALICE.into();
	let bob: AccountId = BOB.into();
	let bnc_amount: Balance = 10_000 * 1_000_000_000_000;

	crate::driver::HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT)
		.endow_account(alice.clone(), VDOT, VDOT_AMOUNT * 10)
		.endow_account(bob.clone(), BNC, bnc_amount * 10)
		.submit_swap_intent(alice.clone(), VDOT, DOT, VDOT_AMOUNT, 10_000_000_000, Some(10))
		.submit_swap_intent(bob.clone(), BNC, DOT, bnc_amount, 100_000_000, Some(10))
		.execute(|| {
			enable_slip_fees();
			set_levels(VDOT, 0, 0);
			set_solver_mode(SolverMode::V4);

			let call = pallet_ice::Pallet::<Runtime>::run(
				System::block_number(),
				|intents: Vec<ice_support::Intent>,
				 limits: Vec<(ice_support::IntentId, ice_support::Balance)>,
				 mut state: CombinedSimulatorState| {
					Arc::make_mut(&mut state.0).slip_fee_levels.clear();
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
			assert_eq!(solution.resolved_intents.len(), 2);
			assert_ok!(pallet_ice::Pallet::<Runtime>::submit_solution(
				RuntimeOrigin::none(),
				solution
			));
		});
}

#[test]
fn simulate_sell_should_match_pallet_when_in_and_out_levels_differ() {
	TestNet::reset();
	crate::driver::HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT).execute(|| {
		enable_slip_fees();
		let mut executed = Vec::new();
		for ((vdot_in, vdot_out), (bnc_in, bnc_out)) in MIXED_LEVELS {
			for trade in SELLS {
				let (simulated, out) = rollback(|| {
					set_levels(VDOT, vdot_in, vdot_out);
					set_levels(BNC, bnc_in, bnc_out);
					sell_in_one_block(&[trade])[0]
				});
				assert_eq!(simulated, out);
				executed.push(out);
			}
		}
		assert_eq!(
			executed,
			vec![
				63_788_070_683_352_746,
				144_748_245_586,
				66_802_689_168_155_129,
				144_648_172_278,
				66_966_178_010_607_984,
				144_619_212_472,
				62_946_107_769_857_264,
				144_753_513_907,
			]
		);
	});
}

#[test]
fn simulate_buy_should_match_pallet_when_in_and_out_levels_differ() {
	TestNet::reset();
	crate::driver::HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT).execute(|| {
		enable_slip_fees();
		let buys = [
			(VDOT, BNC, BNC_AMOUNT, 10 * VDOT_AMOUNT),
			(BNC, VDOT, VDOT_AMOUNT, 1_000 * BNC_AMOUNT),
		];
		let mut executed = Vec::new();
		for ((vdot_in, vdot_out), (bnc_in, bnc_out)) in MIXED_LEVELS {
			for (asset_in, asset_out, amount_out, endowment) in buys {
				let (simulated, paid) = rollback(|| {
					set_levels(VDOT, vdot_in, vdot_out);
					set_levels(BNC, bnc_in, bnc_out);
					buy(asset_in, asset_out, amount_out, endowment)
				});
				assert_eq!(simulated, paid);
				executed.push(paid);
			}
		}
		assert_eq!(
			executed,
			vec![
				145_838_365_725,
				71_021_888_048_263_928,
				145_737_122_110,
				74_844_636_828_983_522,
				145_731_798_807,
				76_092_159_026_553_175,
				145_867_708_913,
				70_838_403_896_666_642,
			]
		);
	});
}

/// Independent of the simulator: the pallet must charge `asset_in` at its in level and `asset_out`
/// at its out level, so mixed levels give exactly the result of each asset at that one level.
#[test]
fn sell_should_match_single_level_result_when_in_and_out_levels_differ() {
	TestNet::reset();
	crate::driver::HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT).execute(|| {
		enable_slip_fees();
		for (vdot, bnc) in MIXED_LEVELS {
			for trade @ (asset_in, asset_out, _) in SELLS {
				let (in_side, out_side) = if asset_in == VDOT { (vdot, bnc) } else { (bnc, vdot) };
				let mixed = rollback(|| {
					set_levels(VDOT, vdot.0, vdot.1);
					set_levels(BNC, bnc.0, bnc.1);
					sell_in_one_block(&[trade])[0].1
				});
				let single = rollback(|| {
					set_levels(asset_in, in_side.0, in_side.0);
					set_levels(asset_out, out_side.1, out_side.1);
					sell_in_one_block(&[trade])[0].1
				});
				assert_eq!(mixed, single);
			}
		}
	});
}

#[test]
fn simulate_sell_should_match_pallet_when_asset_is_sold_then_bought_in_one_block_with_differing_levels() {
	TestNet::reset();
	crate::driver::HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT).execute(|| {
		enable_slip_fees();
		set_levels(VDOT, 200, 10);
		set_levels(BNC, 10, 200);
		let outs = sell_in_one_block(&[(VDOT, BNC, VDOT_AMOUNT), (BNC, VDOT, BNC_AMOUNT)]);
		assert_eq!(outs[0].0, outs[0].1);
		// The hooks' cut of the first sell's BNC fee is not in the snapshot.
		assert_eq!(outs[1], (151_532_302_138, 151_532_301_649));
	});
}

#[test]
fn simulate_sell_should_match_pallet_when_hub_asset_is_sold_for_asset_with_differing_levels() {
	TestNet::reset();
	crate::driver::HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT).execute(|| {
		enable_slip_fees();
		let amount: Balance = 25 * 1_000_000_000_000;
		let sell_h2o = |level_in, level_out| {
			rollback(|| {
				set_levels(HDX, level_in, level_out);
				sell_in_one_block(&[(H2O, HDX, amount)])[0]
			})
		};
		let raised_in = sell_h2o(255, 10);
		let raised_out = sell_h2o(10, 255);
		assert_eq!(raised_in.0, raised_in.1);
		assert_eq!(raised_out.0, raised_out.1);
		assert_eq!(raised_in, sell_h2o(10, 10));
		assert_eq!(raised_out, sell_h2o(255, 255));
		assert_eq!(
			(raised_in.1, raised_out.1),
			(88_935_577_345_112_929, 88_873_146_846_323_050)
		);
	});
}

#[test]
fn fill_slip_fee_levels_should_match_snapshot_levels_when_in_and_out_levels_differ() {
	TestNet::reset();
	crate::driver::HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT).execute(|| {
		set_levels(VDOT, 200, 10);
		set_levels(BNC, 0, 255);
		let snapshot = Sim::snapshot();
		assert_eq!(
			snapshot.slip_fee_levels,
			BTreeMap::from([(BNC, levels(0, 255)), (VDOT, levels(200, 10))])
		);

		let mut refilled = snapshot.clone();
		refilled.slip_fee_levels.clear();
		refilled.fill_slip_fee_levels::<Runtime>(frame_support::storage::unhashed::get_raw);
		assert_eq!(refilled.slip_fee_levels, snapshot.slip_fee_levels);
	});
}

const HDX_FOR_BNC: Balance = 100_000 * 1_000_000_000_000;
const ONE_BNC: Balance = 1_000_000_000_000;

/// Two intents buying BNC through the Omnipool, with BNC at `bnc_levels` on chain, solved on a
/// snapshot that `adjust` rewrites first. Returns the outcome of submitting the solution.
fn submit_bnc_buys(
	bnc_levels: (u8, u8),
	adjust: fn(&mut amm_simulator::omnipool::OmnipoolSnapshot),
) -> sp_runtime::DispatchResultWithInfo<frame_support::dispatch::PostDispatchInfo> {
	let alice: AccountId = ALICE.into();
	let bob: AccountId = BOB.into();
	let mut result = None;
	crate::driver::HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT)
		.endow_account(alice.clone(), VDOT, VDOT_AMOUNT * 10)
		.endow_account(bob.clone(), HDX, HDX_FOR_BNC * 10)
		.submit_swap_intent(alice, VDOT, BNC, VDOT_AMOUNT, ONE_BNC, Some(10))
		.submit_swap_intent(bob, HDX, BNC, HDX_FOR_BNC, ONE_BNC, Some(10))
		.execute(|| {
			enable_slip_fees();
			set_levels(BNC, bnc_levels.0, bnc_levels.1);
			set_solver_mode(SolverMode::V4);

			let call = pallet_ice::Pallet::<Runtime>::run(
				System::block_number(),
				|intents: Vec<ice_support::Intent>,
				 limits: Vec<(ice_support::IntentId, ice_support::Balance)>,
				 mut state: CombinedSimulatorState| {
					adjust(Arc::make_mut(&mut state.0));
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
			assert_eq!(solution.resolved_intents.len(), 2);
			System::reset_events();
			let outcome = pallet_ice::Pallet::<Runtime>::submit_solution(RuntimeOrigin::none(), solution);
			if outcome.is_ok() {
				assert!(bnc_bought_in_omnipool());
			}
			result = Some(outcome);
		});
	result.expect("solution was submitted")
}

fn bnc_bought_in_omnipool() -> bool {
	System::events().into_iter().any(|record| {
		matches!(
			record.event,
			hydradx_runtime::RuntimeEvent::Omnipool(
				pallet_omnipool::Event::SellExecuted { asset_out: BNC, .. }
					| pallet_omnipool::Event::BuyExecuted { asset_out: BNC, .. }
			)
		)
	})
}

/// What a node binary that predates per-direction levels builds: the first byte for both directions.
fn old_binary_levels(snapshot: &mut amm_simulator::omnipool::OmnipoolSnapshot) {
	for levels in snapshot.slip_fee_levels.values_mut() {
		levels.level_out = levels.level_in;
	}
}

fn keep_levels(_: &mut amm_simulator::omnipool::OmnipoolSnapshot) {}

#[test]
fn solution_should_execute_when_old_binary_overprices_bought_asset() {
	TestNet::reset();
	assert_ok!(submit_bnc_buys((200, 10), old_binary_levels));
}

#[test]
fn solution_should_fail_when_old_binary_underprices_bought_asset() {
	TestNet::reset();
	assert_eq!(
		submit_bnc_buys((10, 200), old_binary_levels).map_err(|e| e.error),
		Err(pallet_route_executor::Error::<Runtime>::TradingLimitReached.into())
	);
}

#[test]
fn solution_should_execute_when_bought_asset_has_lowered_out_level() {
	TestNet::reset();
	assert_ok!(submit_bnc_buys((200, 10), keep_levels));
}

#[test]
fn solution_should_execute_when_bought_asset_has_raised_out_level() {
	TestNet::reset();
	assert_ok!(submit_bnc_buys((10, 200), keep_levels));
}

const CAP: Permill = Permill::from_percent(5);
const RAISED_CAP: Permill = Permill::from_percent(90);

fn set_cap(max_slip_fee: Permill) {
	assert_ok!(Omnipool::set_slip_fee(
		RuntimeOrigin::root(),
		Some(SlipFeeConfig { max_slip_fee })
	));
}

/// vDOT sold for about 3% of its hub reserve: a rate above the 5% cap at in level 255, below it at 100.
#[test]
fn simulate_sell_should_match_pallet_when_raised_in_level_makes_cap_bind() {
	TestNet::reset();
	crate::driver::HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT).execute(|| {
		let amount = Omnipool::load_asset_state(VDOT).unwrap().reserve * 3 / 97;
		let sell = |vdot: (u8, u8), cap| {
			rollback(|| {
				set_cap(cap);
				set_levels(VDOT, vdot.0, vdot.1);
				set_levels(BNC, 0, 0);
				sell_in_one_block(&[(VDOT, BNC, amount)])[0]
			})
		};
		let capped = sell((255, 10), CAP);
		assert_eq!(capped.0, capped.1);
		assert_ne!(capped, sell((255, 10), RAISED_CAP));
		assert_eq!(sell((100, 10), CAP), sell((100, 10), RAISED_CAP));
		assert_eq!((amount, capped.1), (28_959_736_724_295, 176_412_744_956_560_337));
	});
}

/// BNC bought for about 3% of its hub reserve: a rate above the 5% cap at out level 255, below it at 100.
#[test]
fn simulate_buy_should_match_pallet_when_raised_out_level_makes_cap_bind() {
	TestNet::reset();
	crate::driver::HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT).execute(|| {
		let amount_out = Omnipool::load_asset_state(BNC).unwrap().reserve * 3 / 103;
		let endowment = Omnipool::load_asset_state(VDOT).unwrap().reserve;
		let buy_bnc = |bnc: (u8, u8), cap| {
			rollback(|| {
				set_cap(cap);
				set_levels(BNC, bnc.0, bnc.1);
				set_levels(VDOT, 0, 0);
				buy(VDOT, BNC, amount_out, endowment)
			})
		};
		let capped = buy_bnc((10, 255), CAP);
		assert_eq!(capped.0, capped.1);
		assert_ne!(capped, buy_bnc((10, 255), RAISED_CAP));
		assert_eq!(buy_bnc((10, 100), CAP), buy_bnc((10, 100), RAISED_CAP));
		assert_eq!((amount_out, capped.1), (139_393_979_689_252_183, 22_548_641_156_745));
	});
}

fn set_protocol_fee_receiver() {
	let receiver: AccountId = [0x77; 32].into();
	assert_ok!(Currencies::deposit(HDX, &receiver, 1_000_000_000_000));
	assert_ok!(hydradx_runtime::Parameters::set_fee_receiver(
		RuntimeOrigin::root(),
		pallet_parameters::FeeStream::OmnipoolProtocol,
		Some(receiver)
	));
}

fn hdx_hub_reserve() -> Balance {
	Omnipool::load_asset_state(HDX).unwrap().hub_reserve
}

#[test]
fn simulate_sell_should_match_pallet_hdx_hub_reserve_when_no_protocol_fee_receiver_is_set() {
	TestNet::reset();
	crate::driver::HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT).execute(|| {
		endow(VDOT, VDOT_AMOUNT);
		let state = Sim::snapshot();
		let before = hdx_hub_reserve();

		let (next, _) =
			<Sim as AmmSimulator>::simulate_sell(VDOT, BNC, VDOT_AMOUNT, 0, &state).expect("sell should simulate");
		assert_ok!(Omnipool::sell(
			RuntimeOrigin::signed(ALICE.into()),
			VDOT,
			BNC,
			VDOT_AMOUNT,
			0
		));

		assert!(!state.protocol_fee_consumed);
		assert_eq!(hdx_hub_reserve() - before, PROTOCOL_FEE_OF_VDOT_SELL);
		assert_eq!(next.assets[&HDX].hub_reserve, hdx_hub_reserve());
	});
}

const PROTOCOL_FEE_OF_VDOT_SELL: Balance = 7_030_568_290_804;

#[test]
fn simulate_sell_should_match_pallet_hdx_hub_reserve_when_protocol_fee_receiver_is_set() {
	TestNet::reset();
	crate::driver::HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT).execute(|| {
		set_protocol_fee_receiver();
		endow(VDOT, VDOT_AMOUNT);
		let state = Sim::snapshot();
		let before = hdx_hub_reserve();

		let (next, _) =
			<Sim as AmmSimulator>::simulate_sell(VDOT, BNC, VDOT_AMOUNT, 0, &state).expect("sell should simulate");
		assert_ok!(Omnipool::sell(
			RuntimeOrigin::signed(ALICE.into()),
			VDOT,
			BNC,
			VDOT_AMOUNT,
			0
		));

		assert!(state.protocol_fee_consumed);
		assert_eq!(hdx_hub_reserve(), before);
		assert_eq!(next.assets[&HDX].hub_reserve, before);
	});
}

#[test]
fn fill_protocol_fee_consumed_should_match_snapshot_flag_when_read_from_raw_storage() {
	TestNet::reset();
	crate::driver::HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT).execute(|| {
		let mut decoded = Sim::snapshot();
		decoded.fill_protocol_fee_consumed::<Runtime>(frame_support::storage::unhashed::get_raw);
		assert!(!decoded.protocol_fee_consumed);

		set_protocol_fee_receiver();
		decoded.fill_protocol_fee_consumed::<Runtime>(frame_support::storage::unhashed::get_raw);

		assert!(decoded.protocol_fee_consumed);
		assert!(Sim::snapshot().protocol_fee_consumed);
	});
}
