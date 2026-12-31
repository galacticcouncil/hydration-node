//! One intent that cannot execute fails a whole strict solution. The node worker's selection must
//! hold it back and submit a solution that settles the others.

// Compiled from source: the node crate is a binary's worth of dependencies this crate does not need.
#[path = "../../../node/src/ice_dry_run.rs"]
mod worker;

use super::harness::{enable_slip_fees, set_solver_mode, CombinedSimulatorState, V4Solver};
use super::PATH_TO_SNAPSHOT;
use crate::driver::HydrationTestDriver;
use crate::polkadot_test_net::{TestNet, ALICE, BOB};
use codec::Decode;
use frame_support::traits::ReservableCurrency;
use frame_support::{assert_err_ignore_postinfo, assert_ok};
use hydradx_runtime::{Balances, Currencies, Runtime, RuntimeCall, RuntimeOrigin};
use ice_support::{AssetId, Balance, IntentId, Solution, SolverMode};
use orml_traits::NamedMultiReservableCurrency;
use pepl_worker::DryRun;
use primitives::AccountId;
use sp_runtime::traits::Dispatchable;
use sp_runtime::TransactionOutcome;
use std::collections::BTreeSet;
use worker::{select_solution, Holds, SEARCH_BUDGET};
use xcm_emulator::Network;

const HDX: AssetId = 0;
const DOT: AssetId = 5;
const BNC: AssetId = 14;
const UNIT: Balance = 1_000_000_000_000;
const AMOUNT_IN: Balance = 10_000 * UNIT;

fn sell_hdx(who: &AccountId, asset_out: AssetId, min_out: Balance) -> IntentId {
	assert_ok!(hydradx_runtime::Intent::submit_intent(
		RuntimeOrigin::signed(who.clone()),
		pallet_intent::types::IntentInput {
			data: ice_support::IntentDataInput::Swap(ice_support::SwapParams {
				asset_in: HDX,
				asset_out,
				amount_in: AMOUNT_IN,
				amount_out: min_out,
				partial: false,
			}),
			deadline: None,
			on_resolved: None,
		}
	));
	pallet_intent::Intents::<Runtime>::iter_keys()
		.max()
		.expect("intent to be stored")
}

/// Takes the intent's named reserve away but keeps the account's total, so the solver is still
/// offered the intent and settlement fails with `InsufficientReservedBalance`.
fn replace_intent_reserve(who: &AccountId) {
	let reserve_id = pallet_intent::NAMED_RESERVE_ID;
	assert_eq!(Currencies::unreserve_named(&reserve_id, HDX, who, AMOUNT_IN), 0);
	assert_ok!(Balances::reserve(who, AMOUNT_IN));
}

fn dry_run(solution: &Solution) -> DryRun {
	let call = RuntimeCall::ICE(pallet_ice::Call::submit_solution {
		solution: solution.clone(),
	});
	let result = frame_support::storage::with_transaction(|| {
		TransactionOutcome::Rollback(Ok::<_, sp_runtime::DispatchError>(call.dispatch(RuntimeOrigin::none())))
	});
	match result {
		Ok(Ok(_)) => DryRun::WouldSucceed,
		Ok(Err(e)) => DryRun::WouldFail(e.error),
		Err(e) => DryRun::WouldFail(e),
	}
}

fn solve(ids: &BTreeSet<IntentId>) -> Option<Solution> {
	let (mut intents, state, _, min_outs, fee, _) = pallet_ice::Pallet::<Runtime>::solver_input()?;
	intents.retain(|intent| ids.contains(&intent.id));
	let state = CombinedSimulatorState::decode(&mut &state[..]).expect("snapshot decodes");
	V4Solver::solve_with_limits(intents, min_outs.into_iter().collect(), state, fee)
		.ok()
		.filter(|solution| !solution.resolved_intents.is_empty())
}

#[test]
fn worker_should_settle_the_other_intent_when_one_reserve_is_short() {
	TestNet::reset();
	let driver = HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT);
	driver.endow_account(ALICE.into(), HDX, 10 * AMOUNT_IN);
	driver.endow_account(BOB.into(), HDX, 10 * AMOUNT_IN);

	driver.execute(|| {
		enable_slip_fees();
		set_solver_mode(SolverMode::V4);
		let alice_intent = sell_hdx(&ALICE.into(), BNC, UNIT / 2);
		let bob_intent = sell_hdx(&BOB.into(), DOT, 10_000_000_000);
		replace_intent_reserve(&ALICE.into());

		let both = solve(&BTreeSet::from([alice_intent, bob_intent])).expect("a solution");
		assert_eq!(both.resolved_intents.len(), 2);
		assert_err_ignore_postinfo!(
			pallet_ice::Pallet::<Runtime>::submit_solution(RuntimeOrigin::none(), both),
			pallet_intent::Error::<Runtime>::InsufficientReservedBalance
		);

		let selected = select_solution(
			1,
			&[alice_intent, bob_intent],
			&mut Holds::default(),
			SEARCH_BUDGET,
			solve,
			dry_run,
		)
		.expect("a solution");
		assert_ok!(pallet_ice::Pallet::<Runtime>::submit_solution(
			RuntimeOrigin::none(),
			selected
		));
		assert_eq!(pallet_intent::Pallet::<Runtime>::get_intent(bob_intent), None);
		assert!(pallet_intent::Pallet::<Runtime>::get_intent(alice_intent).is_some());
	});
}
