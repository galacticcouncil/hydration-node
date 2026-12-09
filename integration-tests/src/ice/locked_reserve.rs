//! An intent's reserved HDX that a balance lock covers cannot leave the owner's account, and one
//! short move fails a whole strict solution. Such an intent is not offered to the solver.

use crate::polkadot_test_net::{TestNet, ALICE, BOB, CHARLIE};
use frame_support::pallet_prelude::{TransactionSource, ValidateUnsigned};
use frame_support::{assert_noop, assert_ok};
use hydradx_runtime::{Balances, ConvictionVoting, Currencies, Runtime, RuntimeOrigin, System};
use ice_support::{Balance, IntentId, Solution, SolverMode};
use orml_traits::MultiReservableCurrency;
use pallet_conviction_voting::Conviction;
use primitives::{AccountId, AssetId};
use xcm_emulator::Network;

use super::harness::{enable_slip_fees, is_resolved, set_solver_mode, solve_as, PassthroughSolver, V4Solver};
use super::PATH_TO_SNAPSHOT;

const HDX: AssetId = 0;
const DOT: AssetId = 5;
const BNC: AssetId = 14;

const HDX_UNIT: Balance = 1_000_000_000_000;
const BNC_UNIT: Balance = 1_000_000_000_000;
const DOT_UNIT: Balance = 10_000_000_000;

const ALICE_AMOUNT_IN: Balance = 10_000 * HDX_UNIT;
const BOB_AMOUNT_IN: Balance = 5_000 * HDX_UNIT;

fn submit_swap(who: &AccountId, asset_out: AssetId, amount_in: Balance, min_out: Balance) -> IntentId {
	assert_ok!(hydradx_runtime::Intent::submit_intent(
		RuntimeOrigin::signed(who.clone()),
		pallet_intent::types::IntentInput {
			data: ice_support::IntentDataInput::Swap(ice_support::SwapParams {
				asset_in: HDX,
				asset_out,
				amount_in,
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

enum Pin {
	None,
	/// ALICE delegates her free balance plus this much after placing the intent.
	VoteAfterIntent(Balance),
	/// ALICE delegates first, leaving twice the intent amount unlocked, and transfers that much
	/// out once the intent is placed. The transfer passes: the lock counts the reserve as cover.
	TransferAfterIntent,
}

fn delegate(who: &AccountId, amount: Balance) {
	assert_ok!(ConvictionVoting::delegate(
		RuntimeOrigin::signed(who.clone()),
		0,
		CHARLIE.into(),
		Conviction::None,
		amount,
	));
	assert_eq!(System::account(who).data.frozen, amount);
}

/// ALICE and BOB each sell HDX with no deadline. Hands `(alice_intent, bob_intent)` to `check`.
fn with_two_hdx_intents(pin: Pin, check: impl FnOnce(IntentId, IntentId)) {
	TestNet::reset();
	let driver = crate::driver::HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT);
	driver.endow_account(ALICE.into(), HDX, 10 * ALICE_AMOUNT_IN);
	driver.endow_account(BOB.into(), HDX, 10 * BOB_AMOUNT_IN);

	driver.execute(|| {
		enable_slip_fees();
		let alice: AccountId = ALICE.into();
		if let Pin::TransferAfterIntent = pin {
			delegate(&alice, Balances::free_balance(&alice) - 2 * ALICE_AMOUNT_IN);
		}
		let alice_intent = submit_swap(&alice, BNC, ALICE_AMOUNT_IN, BNC_UNIT / 2);
		let bob_intent = submit_swap(&BOB.into(), DOT, BOB_AMOUNT_IN, DOT_UNIT);

		match pin {
			Pin::None => {}
			Pin::VoteAfterIntent(above_free) => delegate(&alice, Balances::free_balance(&alice) + above_free),
			Pin::TransferAfterIntent => {
				assert_ok!(Currencies::transfer(
					RuntimeOrigin::signed(alice.clone()),
					CHARLIE.into(),
					HDX,
					2 * ALICE_AMOUNT_IN,
				));
				let account = System::account(&alice).data;
				assert_eq!(account.frozen - account.free, ALICE_AMOUNT_IN);
			}
		}

		check(alice_intent, bob_intent);
	});
}

fn offered_to_solver(id: IntentId) -> bool {
	pallet_ice::Pallet::<Runtime>::solver_input().is_some_and(|input| input.0.iter().any(|intent| intent.id == id))
}

fn accepted_by_pool(solution: &Solution) {
	let call = pallet_ice::Call::<Runtime>::submit_solution {
		solution: solution.clone(),
	};
	assert_ok!(pallet_ice::Pallet::<Runtime>::validate_unsigned(
		TransactionSource::Local,
		&call
	));
}

fn strict_solution_should_settle_only_bob(pin: Pin) {
	with_two_hdx_intents(pin, |alice_intent, bob_intent| {
		assert!(!offered_to_solver(alice_intent));
		assert!(offered_to_solver(bob_intent));

		set_solver_mode(SolverMode::V4);
		let solution = solve_as::<V4Solver>().expect("solver must produce a solution");
		assert!(!is_resolved(&solution, alice_intent));
		assert!(is_resolved(&solution, bob_intent));

		assert_ok!(pallet_ice::Pallet::<Runtime>::submit_solution(
			RuntimeOrigin::none(),
			solution
		));
		assert_eq!(pallet_intent::Pallet::<Runtime>::get_intent(bob_intent), None);
		assert!(pallet_intent::Pallet::<Runtime>::get_intent(alice_intent).is_some());
		assert_eq!(Currencies::reserved_balance(HDX, &ALICE.into()), ALICE_AMOUNT_IN);
	});
}

fn strict_solution_should_settle_both(pin: Pin) {
	with_two_hdx_intents(pin, |alice_intent, bob_intent| {
		assert!(offered_to_solver(alice_intent));

		set_solver_mode(SolverMode::V4);
		let solution = solve_as::<V4Solver>().expect("solver must produce a solution");
		assert!(is_resolved(&solution, alice_intent));
		assert!(is_resolved(&solution, bob_intent));

		assert_ok!(pallet_ice::Pallet::<Runtime>::submit_solution(
			RuntimeOrigin::none(),
			solution
		));
		assert_eq!(pallet_intent::Pallet::<Runtime>::get_intent(alice_intent), None);
		assert_eq!(pallet_intent::Pallet::<Runtime>::get_intent(bob_intent), None);
	});
}

#[test]
fn solver_input_should_withhold_intent_when_owner_locks_whole_balance() {
	strict_solution_should_settle_only_bob(Pin::VoteAfterIntent(ALICE_AMOUNT_IN));
}

#[test]
fn solver_input_should_withhold_intent_when_lock_exceeds_free_balance_by_one() {
	strict_solution_should_settle_only_bob(Pin::VoteAfterIntent(1));
}

#[test]
fn solver_input_should_withhold_intent_when_owner_transfers_free_balance_below_an_earlier_lock() {
	strict_solution_should_settle_only_bob(Pin::TransferAfterIntent);
}

#[test]
fn submit_solution_should_settle_both_intents_when_lock_equals_free_balance() {
	strict_solution_should_settle_both(Pin::VoteAfterIntent(0));
}

/// Guard: the same batch settles when nothing is locked.
#[test]
fn submit_solution_should_settle_both_intents_when_no_balance_is_locked() {
	strict_solution_should_settle_both(Pin::None);
}

/// Guard: what withholding prevents. It also shows the gap left open - a lock that lands between
/// solving and settlement still fails that one solution.
#[test]
fn submit_solution_should_fail_when_balance_is_locked_after_the_solution_is_built() {
	with_two_hdx_intents(Pin::None, |alice_intent, bob_intent| {
		set_solver_mode(SolverMode::V4);
		let solution = solve_as::<V4Solver>().expect("solver must produce a solution");
		assert!(is_resolved(&solution, alice_intent));
		assert!(is_resolved(&solution, bob_intent));

		let alice: AccountId = ALICE.into();
		delegate(&alice, Balances::free_balance(&alice) + ALICE_AMOUNT_IN);
		accepted_by_pool(&solution);

		assert_noop!(
			pallet_ice::Pallet::<Runtime>::submit_solution(RuntimeOrigin::none(), solution),
			pallet_intent::Error::<Runtime>::InsufficientReservedBalance
		);
	});
}

#[test]
fn submit_solution_should_settle_other_intents_when_mode_is_passthrough_and_one_owner_locks_whole_balance() {
	with_two_hdx_intents(Pin::VoteAfterIntent(ALICE_AMOUNT_IN), |alice_intent, bob_intent| {
		set_solver_mode(SolverMode::Passthrough);
		let solution = solve_as::<PassthroughSolver>().expect("solver must produce a solution");

		assert_ok!(pallet_ice::Pallet::<Runtime>::submit_solution(
			RuntimeOrigin::none(),
			solution
		));
		assert_eq!(pallet_intent::Pallet::<Runtime>::get_intent(bob_intent), None);
		assert!(pallet_intent::Pallet::<Runtime>::get_intent(alice_intent).is_some());
		assert_eq!(Currencies::reserved_balance(HDX, &ALICE.into()), ALICE_AMOUNT_IN);
	});
}
