#![cfg(test)]

//! The revenue processor contract driven against the runtime: it splits its own balance, opens a
//! recurring ICE intent as itself and pays the converted HDX out when ICE calls it back.
//! The contract's source is in the money-market repository (`revenue-processor/`); only its compiled
//! artifact is kept here, under `scripts/test-contracts/artifacts/`.

use crate::ice::harness::{run_and_submit_as, V4Solver};
use crate::ice::PATH_TO_SNAPSHOT;
use crate::polkadot_test_net::{hydradx_run_to_next_block, last_hydra_events, TestNet, ALICE, BOB};
use crate::utils::contracts::{deploy_contract, deploy_contract_code, get_contract_bytecode};
use ethabi::{encode, ParamType, Token};
use fp_rpc::runtime_decl_for_ethereum_runtime_rpc_api::EthereumRuntimeRPCApiV6;
use frame_support::{assert_ok, BoundedVec};
use hydradx_runtime::evm::Executor;
use hydradx_runtime::{Currencies, EVMAccounts, LazyExecutor, Runtime, RuntimeEvent, RuntimeOrigin};
use hydradx_traits::evm::{CallContext, CallResult, InspectEvmAccounts, EVM};
use ice_support::{DcaData, IntentData, IntentId, SolverMode};
use orml_traits::{MultiCurrency, MultiReservableCurrency};
use pallet_evm::ExitReason;
use pallet_intent::types::{Intent, OnResolved};
use pretty_assertions::assert_eq;
use primitives::{AccountId, Balance, EvmAddress};
use sp_core::U256;
use sp_runtime::Permill;
use xcm_emulator::Network;

mod mainnet;

const HDX: u32 = 0;
const BNC: u32 = 14;
const HOLLAR: u32 = 222;
const DOT: u32 = 5;
const UNITS: Balance = 1_000_000_000_000;

const REVENUE: Balance = 10 * UNITS;
const TRANSFERRED: Balance = 2 * UNITS;
const MAX_TRADE: Balance = 4 * UNITS;
const PERIOD: u32 = 15;
const SLIPPAGE: u32 = 100_000;
/// HDX base units per 10^18 BNC base units: 10 HDX for 1 BNC.
const MIN_PRICE: u128 = 10_000_000_000_000_000_000;
const MIN_OUT: Balance = 40 * UNITS;
/// DOT base units per 10^18 BNC base units: 0.01 DOT for 1 BNC.
const DOT_MIN_PRICE: u128 = 100_000_000_000_000;
/// HOLLAR base units per 10^18 BNC base units: 0.01 HOLLAR for 1 BNC.
const BNC_HOLLAR_MIN_PRICE: u128 = 10_000_000_000_000_000_000_000;
/// HOLLAR the first 4 BNC trade returns on the snapshot.
const HOLLAR_FROM_BNC_FIRST_TRADE_OUT: Balance = 100_408_121_727_648_778;
/// DOT the first 4 BNC trade returns on the snapshot.
const DOT_FIRST_TRADE_OUT: Balance = 780_435_234;
const FEE_FLOAT: Balance = 100 * UNITS;
/// HDX the first 4 BNC trade returns on this snapshot.
const FIRST_TRADE_OUT: Balance = 58_957_248_380_777;
/// HDX the first 10 HOLLAR trade returns after Alice's HOLLAR purchase.
const HOLLAR_FIRST_TRADE_OUT: Balance = 4_882_821_670_137_241;

const HOLLAR_UNITS: Balance = 1_000_000_000_000_000_000;
const HOLLAR_REVENUE: Balance = 25 * HOLLAR_UNITS;
const HOLLAR_MAX_TRADE: Balance = 10 * HOLLAR_UNITS;
/// HDX base units per 10^18 HOLLAR base units: 100 HDX for 1 HOLLAR.
const HOLLAR_MIN_PRICE: u128 = 100 * UNITS;

const TRANSFER: u8 = 0;
const BURN: u8 = 1;
const CONVERT: u8 = 2;
const BURN_DESTINATION: [u8; 32] = [0; 32];
const INPUT_DESTINATION: [u8; 32] = [0xA1; 32];
const OVERRIDE_DESTINATION: [u8; 32] = [0xA2; 32];
const STAKERS: [u8; 32] = [0xB2; 32];
const TREASURY: [u8; 32] = [0xC3; 32];

const CREATE: &str = "create(bytes32,(uint8,uint16,bytes32,uint32)[])";
const PREDICT: &str = "predict(bytes32)";
const PROCESSORS: &str = "processors(uint256)";
const SET_IMPLEMENTATION: &str = "setImplementation(address)";
const TRANSFER_OWNERSHIP: &str = "transferOwnership(address)";
const ACCEPT_OWNERSHIP: &str = "acceptOwnership()";
const INITIALIZE: &str = "initialize((uint8,uint16,bytes32,uint32)[])";
const SET_PAUSED: &str = "setPaused(bool)";
const SALT: [u8; 32] = [0x11; 32];

const SET_DEFAULT_ACTIONS: &str = "setDefaultActions((uint8,uint16,bytes32,uint32)[])";
const SET_ACTIONS: &str = "setActions(uint32,(uint8,uint16,bytes32,uint32)[])";
const SET_PAYOUTS: &str = "setPayouts(uint32,(bytes32,uint16)[])";
const SET_CONVERSION: &str = "setConversion(uint32,uint32,(uint128,uint128,uint32,uint32))";
const SET_MIN_AMOUNT: &str = "setMinAmount(uint32,uint128)";
const SET_FEE_FLOAT: &str = "setFeeFloat(uint128)";
const CANCEL_INTENT: &str = "cancelIntent(uint128,uint32)";
const SET_OUTSTANDING: &str = "setOutstanding(uint32,uint256)";
const GET_DEFAULT_ACTIONS: &str = "getDefaultActions()";
const GET_ACTIONS: &str = "getActions(uint32)";
const GET_PAYOUTS: &str = "getPayouts(uint32)";
const PROCESS: &str = "process(uint32)";
const PULL: &str = "pull(uint32,address)";
const APPROVE: &str = "approve(address,uint256)";
const EXECUTE: &str = "execute(address,uint256,address,uint256,address,uint256,bytes)";

struct Processor {
	address: EvmAddress,
	account: AccountId,
	owner: EvmAddress,
	factory: EvmAddress,
}

fn uint(value: impl Into<U256>) -> Token {
	Token::Uint(value.into())
}

fn action(kind: u8, share: u16, destination: [u8; 32], target: u32) -> Token {
	Token::Tuple(vec![
		uint(kind),
		uint(share),
		Token::FixedBytes(destination.to_vec()),
		uint(target),
	])
}

fn payout(destination: [u8; 32], share: u16) -> Token {
	Token::Tuple(vec![Token::FixedBytes(destination.to_vec()), uint(share)])
}

fn call(to: EvmAddress, from: EvmAddress, signature: &str, args: &[Token]) -> CallResult {
	let mut data = sp_io::hashing::keccak_256(signature.as_bytes())[..4].to_vec();
	data.extend(encode(args));
	Executor::<Runtime>::call(CallContext::new_call(to, from), data, U256::zero(), 3_000_000)
}

fn revert_reason(result: &CallResult) -> String {
	result
		.value
		.get(4..)
		.and_then(|data| ethabi::decode(&[ParamType::String], data).ok())
		.and_then(|tokens| tokens.into_iter().next())
		.and_then(Token::into_string)
		.unwrap_or_default()
}

fn assert_succeeded(result: CallResult) {
	assert!(
		matches!(result.exit_reason, ExitReason::Succeed(_)),
		"{:?}: {}",
		result.exit_reason,
		revert_reason(&result)
	);
}

fn assert_reverted(result: CallResult, reason: &str) {
	assert!(
		matches!(result.exit_reason, ExitReason::Revert(_)),
		"{:?}",
		result.exit_reason
	);
	assert_eq!(revert_reason(&result), reason);
}

fn default_actions() -> Vec<Token> {
	vec![
		action(TRANSFER, 2_000, INPUT_DESTINATION, 0),
		action(CONVERT, 8_000, BURN_DESTINATION, HDX),
	]
}

fn factory_code(owner: EvmAddress, implementation: EvmAddress) -> Vec<u8> {
	let mut code = get_contract_bytecode("RevenueProcessorFactory");
	code.extend(encode(&[Token::Address(owner), Token::Address(implementation)]));
	code
}

fn deploy_factory(owner: EvmAddress) -> EvmAddress {
	let implementation = deploy_contract("RevenueProcessor", owner);
	deploy_contract_code(factory_code(owner, implementation), owner)
}

fn create_processor(factory: EvmAddress, caller: EvmAddress, default_actions: Vec<Token>) -> CallResult {
	call(
		factory,
		caller,
		CREATE,
		&[Token::FixedBytes(SALT.to_vec()), Token::Array(default_actions)],
	)
}

fn address_from(result: CallResult) -> EvmAddress {
	EvmAddress::from_slice(&result.value[12..32])
}

fn predicted_address(factory: EvmAddress) -> EvmAddress {
	address_from(call(factory, factory, PREDICT, &[Token::FixedBytes(SALT.to_vec())]))
}

/// Deploys a processor owned by Alice whose default actions send 20% of what arrives to an account
/// and convert 80% into HDX, paid 50 : 30 : 20 to two accounts and Burn. It then receives its fee
/// float and the revenue in `input`.
fn processor_with(input: u32, revenue: Balance, max_trade: Balance, min_price: u128) -> Processor {
	let alice: AccountId = ALICE.into();
	let owner = EVMAccounts::evm_address(&alice);

	let factory = deploy_factory(owner);
	assert_succeeded(create_processor(factory, owner, default_actions()));
	let address = predicted_address(factory);
	let account = EVMAccounts::account_id(address);

	assert_succeeded(call(
		address,
		owner,
		SET_PAYOUTS,
		&[
			uint(HDX),
			Token::Array(vec![
				payout(STAKERS, 5_000),
				payout(TREASURY, 3_000),
				payout(BURN_DESTINATION, 2_000),
			]),
		],
	));
	assert_succeeded(call(
		address,
		owner,
		SET_CONVERSION,
		&[
			uint(input),
			uint(HDX),
			Token::Tuple(vec![uint(max_trade), uint(min_price), uint(PERIOD), uint(SLIPPAGE)]),
		],
	));
	assert_succeeded(call(address, owner, SET_MIN_AMOUNT, &[uint(input), uint(revenue / 10)]));
	assert_succeeded(call(address, owner, SET_FEE_FLOAT, &[uint(FEE_FLOAT)]));

	assert_ok!(Currencies::transfer(
		RuntimeOrigin::signed(alice.clone()),
		account.clone(),
		HDX,
		FEE_FLOAT
	));
	assert_ok!(Currencies::transfer(
		RuntimeOrigin::signed(alice),
		account.clone(),
		input,
		revenue
	));

	Processor {
		address,
		account,
		owner,
		factory,
	}
}

fn processor_with_revenue() -> Processor {
	processor_with(BNC, REVENUE, MAX_TRADE, MIN_PRICE)
}

/// HOLLAR is an ERC-20, so its reserve and its transfers go through the token contract.
fn processor_with_hollar_revenue() -> Processor {
	// The snapshot's oracle entries were written in the snapshot block; a trade there cannot update them.
	hydradx_run_to_next_block();
	assert_ok!(hydradx_runtime::Router::sell(
		RuntimeOrigin::signed(ALICE.into()),
		HDX,
		HOLLAR,
		100_000 * UNITS,
		HOLLAR_REVENUE,
		BoundedVec::new(),
	));
	processor_with(HOLLAR, HOLLAR_REVENUE, HOLLAR_MAX_TRADE, HOLLAR_MIN_PRICE)
}

fn process(processor: &Processor, asset: u32) -> CallResult {
	call(processor.address, processor.owner, PROCESS, &[uint(asset)])
}

fn open_intents() -> Vec<(IntentId, Intent)> {
	pallet_intent::Intents::<Runtime>::iter().collect()
}

fn balance(asset: u32, who: [u8; 32]) -> Balance {
	Currencies::free_balance(asset, &who.into())
}

/// Lets ICE execute the trade that is due. Returns the HDX it paid the processor and the fee the
/// processor was charged for the callback queued under `callback_id`.
fn execute_trade(callback_id: u128) -> (Balance, Balance) {
	hydradx_run_to_next_block();
	run_and_submit_as::<V4Solver>(SolverMode::V4, "revenue processor trade");
	let out = LazyExecutor::call_queue(callback_id)
		.expect("a queued callback")
		.action
		.amount_out;
	let fee = last_hydra_events(50)
		.into_iter()
		.rev()
		.find_map(|event| match event {
			RuntimeEvent::LazyExecutor(pallet_lazy_executor::Event::Queued { fees, .. }) => Some(fees),
			_ => None,
		})
		.expect("a queued callback");
	(out, fee)
}

fn run_callback(id: u128) -> Result<(), sp_runtime::DispatchError> {
	assert_ok!(LazyExecutor::dispatch_top(RuntimeOrigin::none(), id));
	last_hydra_events(20)
		.into_iter()
		.rev()
		.find_map(|event| match event {
			RuntimeEvent::LazyExecutor(pallet_lazy_executor::Event::Executed { result, .. }) => Some(result),
			_ => None,
		})
		.expect("an executed callback")
}

fn run(test: impl FnOnce()) {
	TestNet::reset();
	let alice: AccountId = ALICE.into();

	crate::driver::HydrationTestDriver::with_snapshot(PATH_TO_SNAPSHOT)
		.endow_account(alice.clone(), HDX, 1_000_000 * UNITS)
		.endow_account(alice, BNC, 100 * UNITS)
		.execute(|| {
			crate::ice::harness::enable_slip_fees();
			test()
		});
}

#[test]
fn process_should_transfer_share_to_destination_when_action_is_transfer() {
	run(|| {
		let processor = processor_with_revenue();

		assert_succeeded(process(&processor, BNC));

		assert_eq!(balance(BNC, INPUT_DESTINATION), TRANSFERRED);
	});
}

#[test]
fn process_should_open_recurring_intent_with_callback_when_action_is_convert() {
	run(|| {
		let processor = processor_with_revenue();

		assert_succeeded(process(&processor, BNC));

		let intents = open_intents();
		assert_eq!(intents.len(), 1);
		let (id, intent) = intents[0].clone();
		assert_eq!(
			pallet_intent::Pallet::<Runtime>::intent_owner(id),
			Some(processor.account.clone())
		);
		assert_eq!(
			intent,
			Intent {
				data: IntentData::Dca(DcaData {
					asset_in: BNC,
					asset_out: HDX,
					amount_in: MAX_TRADE,
					amount_out: MIN_OUT,
					slippage: Permill::from_parts(SLIPPAGE),
					budget: Some(2 * MAX_TRADE),
					remaining_budget: 2 * MAX_TRADE,
					period: PERIOD,
					last_execution_block: hydradx_runtime::System::block_number() - PERIOD,
				}),
				deadline: None,
				on_resolved: Some(OnResolved::Forward {
					contract: processor.address,
					data: BoundedVec::truncate_from(encode(&[uint(HDX), uint(BNC)])),
				}),
			}
		);
	});
}

#[test]
fn process_should_leave_no_free_input_when_convert_share_is_reserved() {
	run(|| {
		let processor = processor_with_revenue();

		assert_succeeded(process(&processor, BNC));

		assert_eq!(Currencies::free_balance(BNC, &processor.account), 0);
		assert_eq!(Currencies::reserved_balance(BNC, &processor.account), 2 * MAX_TRADE);
	});
}

#[test]
fn process_should_fail_when_previous_conversion_is_still_running() {
	run(|| {
		let processor = processor_with_revenue();
		assert_succeeded(process(&processor, BNC));
		assert_ok!(Currencies::transfer(
			RuntimeOrigin::signed(ALICE.into()),
			processor.account.clone(),
			BNC,
			REVENUE
		));

		assert_reverted(process(&processor, BNC), "conversion is still running");

		assert_eq!(open_intents().len(), 1);
	});
}

#[test]
fn process_should_fail_when_balance_is_below_minimum() {
	run(|| {
		let processor = processor_with_revenue();
		assert_succeeded(call(
			processor.address,
			processor.owner,
			SET_MIN_AMOUNT,
			&[uint(BNC), uint(REVENUE + 1)],
		));

		assert_reverted(process(&processor, BNC), "below minimum");

		assert_eq!(Currencies::free_balance(BNC, &processor.account), REVENUE);
	});
}

#[test]
fn callback_should_pay_destinations_by_payout_list_when_trade_is_executed() {
	run(|| {
		let processor = processor_with_revenue();
		assert_succeeded(process(&processor, BNC));
		let (out, fee) = execute_trade(0);
		assert_eq!(out, FIRST_TRADE_OUT);

		assert_eq!(run_callback(0), Ok(()));

		let paid = out - fee;
		assert_eq!(balance(HDX, STAKERS), paid * 5_000 / 10_000);
		assert_eq!(balance(HDX, TREASURY), paid * 3_000 / 10_000);
	});
}

#[test]
fn callback_should_burn_hdx_when_payout_destination_is_burn() {
	run(|| {
		let processor = processor_with_revenue();
		assert_succeeded(process(&processor, BNC));
		let (out, fee) = execute_trade(0);
		let issuance = pallet_balances::TotalIssuance::<Runtime>::get();

		assert_eq!(run_callback(0), Ok(()));

		let paid = out - fee;
		let burned = paid - paid * 5_000 / 10_000 - paid * 3_000 / 10_000;
		assert_eq!(issuance - pallet_balances::TotalIssuance::<Runtime>::get(), burned);
	});
}

#[test]
fn callback_should_leave_fee_float_when_paying_out() {
	run(|| {
		let processor = processor_with_revenue();
		assert_succeeded(process(&processor, BNC));
		execute_trade(0);

		assert_eq!(run_callback(0), Ok(()));

		assert_eq!(Currencies::free_balance(HDX, &processor.account), FEE_FLOAT);
	});
}

#[test]
fn callback_should_fit_its_gas_limit_when_payout_list_is_full() {
	run(|| {
		let processor = processor_with_revenue();
		let destinations: Vec<[u8; 32]> = (1..=10u8).map(|i| [0xD0 + i; 32]).collect();
		assert_succeeded(call(
			processor.address,
			processor.owner,
			SET_PAYOUTS,
			&[
				uint(HDX),
				Token::Array(destinations.iter().map(|d| payout(*d, 1_000)).collect()),
			],
		));
		assert_succeeded(process(&processor, BNC));
		let (out, fee) = execute_trade(0);

		assert_eq!(run_callback(0), Ok(()));

		let paid = out - fee;
		for destination in &destinations[..9] {
			assert_eq!(balance(HDX, *destination), paid / 10);
		}
		assert_eq!(balance(HDX, destinations[9]), paid - 9 * (paid / 10));
	});
}

#[test]
fn process_should_pay_out_target_when_callback_has_not_run() {
	run(|| {
		let processor = processor_with_revenue();
		assert_succeeded(process(&processor, BNC));
		let (out, fee) = execute_trade(0);

		assert_succeeded(process(&processor, HDX));

		let paid = out - fee;
		assert_eq!(balance(HDX, STAKERS), paid * 5_000 / 10_000);
		assert_eq!(Currencies::free_balance(HDX, &processor.account), FEE_FLOAT);
	});
}

#[test]
fn callback_should_pay_nothing_when_output_was_already_paid_out() {
	run(|| {
		let processor = processor_with_revenue();
		assert_succeeded(process(&processor, BNC));
		execute_trade(0);
		assert_succeeded(process(&processor, HDX));
		let stakers = balance(HDX, STAKERS);

		assert_eq!(run_callback(0), Ok(()));

		assert_eq!(balance(HDX, STAKERS), stakers);
		assert_eq!(Currencies::free_balance(HDX, &processor.account), FEE_FLOAT);
	});
}

#[test]
fn recurring_intent_should_end_when_budget_is_used() {
	run(|| {
		let processor = processor_with_revenue();
		assert_succeeded(process(&processor, BNC));
		execute_trade(0);

		for _ in 0..PERIOD {
			hydradx_run_to_next_block();
		}
		run_and_submit_as::<V4Solver>(SolverMode::V4, "revenue processor second trade");

		assert_eq!(open_intents().len(), 0);
		assert_eq!(Currencies::reserved_balance(BNC, &processor.account), 0);
	});
}

#[test]
fn execute_should_fail_when_caller_is_not_the_processor() {
	run(|| {
		let processor = processor_with_revenue();
		let bob = bob();

		let result = call(
			processor.address,
			bob,
			EXECUTE,
			&[
				Token::Address(processor.address),
				uint(1u32),
				Token::Address(EvmAddress::zero()),
				uint(1u32),
				Token::Address(EvmAddress::zero()),
				uint(1u32),
				Token::Bytes(encode(&[uint(HDX)])),
			],
		);

		assert_reverted(result, "caller is not the processor");
	});
}

#[test]
fn cancel_intent_should_return_budget_when_called_by_owner() {
	run(|| {
		let processor = processor_with_revenue();
		assert_succeeded(process(&processor, BNC));
		let (id, _) = open_intents()[0].clone();

		assert_succeeded(call(
			processor.address,
			processor.owner,
			CANCEL_INTENT,
			&[uint(id), uint(BNC)],
		));

		assert_eq!(open_intents().len(), 0);
		assert_eq!(Currencies::free_balance(BNC, &processor.account), 2 * MAX_TRADE);
	});
}

#[test]
fn cancel_intent_should_fail_when_caller_is_not_owner() {
	run(|| {
		let processor = processor_with_revenue();
		assert_succeeded(process(&processor, BNC));
		let (id, _) = open_intents()[0].clone();
		let bob = bob();

		assert_reverted(
			call(processor.address, bob, CANCEL_INTENT, &[uint(id), uint(BNC)]),
			"caller is not the owner",
		);
	});
}

#[test]
fn set_actions_should_fail_when_shares_do_not_total_100_percent() {
	run(|| {
		let processor = processor_with_revenue();

		let result = call(
			processor.address,
			processor.owner,
			SET_ACTIONS,
			&[
				uint(BNC),
				Token::Array(vec![
					action(TRANSFER, 2_000, INPUT_DESTINATION, 0),
					action(CONVERT, 7_000, BURN_DESTINATION, HDX),
				]),
			],
		);

		assert_reverted(result, "shares must total 100%");
	});
}

#[test]
fn process_should_transfer_share_to_destination_when_input_is_erc20() {
	run(|| {
		let processor = processor_with_hollar_revenue();

		assert_succeeded(process(&processor, HOLLAR));

		assert_eq!(balance(HOLLAR, INPUT_DESTINATION), 5 * HOLLAR_UNITS);
	});
}

#[test]
fn process_should_leave_no_free_input_when_input_is_erc20() {
	run(|| {
		let processor = processor_with_hollar_revenue();

		assert_succeeded(process(&processor, HOLLAR));

		assert_eq!(Currencies::free_balance(HOLLAR, &processor.account), 0);
		let IntentData::Dca(DcaData { remaining_budget, .. }) = open_intents()[0].1.data else {
			panic!("expected a recurring intent");
		};
		assert_eq!(remaining_budget, 2 * HOLLAR_MAX_TRADE);
	});
}

#[test]
fn callback_should_pay_destinations_by_payout_list_when_input_is_erc20() {
	run(|| {
		let processor = processor_with_hollar_revenue();
		assert_succeeded(process(&processor, HOLLAR));
		let (out, fee) = execute_trade(0);
		assert_eq!(out, HOLLAR_FIRST_TRADE_OUT);

		assert_eq!(run_callback(0), Ok(()));

		let paid = out - fee;
		assert_eq!(balance(HDX, STAKERS), paid * 5_000 / 10_000);
		assert_eq!(balance(HDX, TREASURY), paid * 3_000 / 10_000);
	});
}

#[test]
fn cancel_intent_should_return_budget_when_input_is_erc20() {
	run(|| {
		let processor = processor_with_hollar_revenue();
		assert_succeeded(process(&processor, HOLLAR));
		let (id, _) = open_intents()[0].clone();

		assert_succeeded(call(
			processor.address,
			processor.owner,
			CANCEL_INTENT,
			&[uint(id), uint(HOLLAR)],
		));

		assert_eq!(
			Currencies::free_balance(HOLLAR, &processor.account),
			2 * HOLLAR_MAX_TRADE
		);
	});
}

fn bob() -> EvmAddress {
	EVMAccounts::evm_address(&AccountId::from(BOB))
}

fn alice() -> EvmAddress {
	EVMAccounts::evm_address(&AccountId::from(ALICE))
}

#[test]
fn factory_deploy_should_fail_when_owner_is_zero_address() {
	run(|| {
		let implementation = deploy_contract("RevenueProcessor", alice());

		let exit_reason = hydradx_runtime::Runtime::create(
			alice(),
			factory_code(EvmAddress::zero(), implementation),
			U256::zero(),
			U256::from(15_000_000u64),
			None,
			None,
			None,
			false,
			None,
			None,
		)
		.expect("creation is executed")
		.exit_reason;

		assert!(matches!(exit_reason, ExitReason::Revert(_)), "{exit_reason:?}");
	});
}

#[test]
fn create_should_deploy_processor_at_predicted_address() {
	run(|| {
		let factory = deploy_factory(alice());
		let predicted = predicted_address(factory);

		assert_succeeded(create_processor(factory, alice(), default_actions()));

		assert!(!hydradx_runtime::Runtime::account_code_at(predicted).is_empty());
		assert_eq!(
			address_from(call(factory, alice(), PROCESSORS, &[uint(0u32)])),
			predicted
		);
	});
}

#[test]
fn create_should_fail_when_default_actions_are_missing() {
	run(|| {
		let factory = deploy_factory(alice());

		assert_reverted(create_processor(factory, alice(), vec![]), "shares must total 100%");
	});
}

#[test]
fn create_should_fail_when_caller_is_not_owner() {
	run(|| {
		let factory = deploy_factory(alice());

		assert_reverted(
			create_processor(factory, bob(), default_actions()),
			"caller is not the owner",
		);
	});
}

#[test]
fn initialize_should_fail_when_processor_is_already_initialised() {
	run(|| {
		let processor = processor_with_revenue();

		let result = call(processor.address, bob(), INITIALIZE, &[Token::Array(default_actions())]);

		assert_reverted(result, "already initialised");
	});
}

#[test]
fn initialize_should_fail_when_called_on_implementation() {
	run(|| {
		let implementation = deploy_contract("RevenueProcessor", alice());

		let result = call(implementation, bob(), INITIALIZE, &[Token::Array(default_actions())]);

		assert_reverted(result, "already initialised");
	});
}

#[test]
fn set_implementation_should_keep_processor_state_when_upgraded() {
	run(|| {
		let processor = processor_with_revenue();
		let upgraded = deploy_contract("RevenueProcessor", processor.owner);

		assert_succeeded(call(
			processor.factory,
			processor.owner,
			SET_IMPLEMENTATION,
			&[Token::Address(upgraded)],
		));

		assert_succeeded(process(&processor, BNC));
		assert_eq!(balance(BNC, INPUT_DESTINATION), TRANSFERRED);
		assert_eq!(open_intents().len(), 1);
	});
}

#[test]
fn set_implementation_should_fail_when_caller_is_not_owner() {
	run(|| {
		let processor = processor_with_revenue();
		let upgraded = deploy_contract("RevenueProcessor", processor.owner);

		assert_reverted(
			call(
				processor.factory,
				bob(),
				SET_IMPLEMENTATION,
				&[Token::Address(upgraded)],
			),
			"caller is not the owner",
		);
	});
}

#[test]
fn set_implementation_should_fail_when_address_has_no_code() {
	run(|| {
		let processor = processor_with_revenue();

		assert_reverted(
			call(
				processor.factory,
				processor.owner,
				SET_IMPLEMENTATION,
				&[Token::Address(EvmAddress::repeat_byte(0xEE))],
			),
			"implementation has no code",
		);
	});
}

#[test]
fn accept_ownership_should_give_processor_control_to_new_owner() {
	run(|| {
		let processor = processor_with_revenue();
		assert_succeeded(call(
			processor.factory,
			processor.owner,
			TRANSFER_OWNERSHIP,
			&[Token::Address(bob())],
		));

		assert_succeeded(call(processor.factory, bob(), ACCEPT_OWNERSHIP, &[]));

		assert_succeeded(call(processor.address, bob(), SET_FEE_FLOAT, &[uint(UNITS)]));
		assert_reverted(
			call(processor.address, processor.owner, SET_FEE_FLOAT, &[uint(UNITS)]),
			"caller is not the owner",
		);
	});
}

#[test]
fn transfer_ownership_should_leave_owner_in_control_when_not_accepted() {
	run(|| {
		let processor = processor_with_revenue();

		assert_succeeded(call(
			processor.factory,
			processor.owner,
			TRANSFER_OWNERSHIP,
			&[Token::Address(bob())],
		));

		assert_succeeded(call(processor.address, processor.owner, SET_FEE_FLOAT, &[uint(UNITS)]));
		assert_reverted(
			call(processor.address, bob(), SET_FEE_FLOAT, &[uint(UNITS)]),
			"caller is not the owner",
		);
	});
}

#[test]
fn accept_ownership_should_fail_when_caller_is_not_pending_owner() {
	run(|| {
		let processor = processor_with_revenue();

		assert_reverted(
			call(processor.factory, bob(), ACCEPT_OWNERSHIP, &[]),
			"caller is not the pending owner",
		);
	});
}

#[test]
fn owner_functions_should_fail_when_caller_is_not_owner() {
	run(|| {
		let processor = processor_with_revenue();
		let conversion = Token::Tuple(vec![uint(MAX_TRADE), uint(MIN_PRICE), uint(PERIOD), uint(SLIPPAGE)]);
		let calls: Vec<(&str, Vec<Token>)> = vec![
			(SET_DEFAULT_ACTIONS, vec![Token::Array(default_actions())]),
			(SET_ACTIONS, vec![uint(BNC), Token::Array(default_actions())]),
			(
				SET_PAYOUTS,
				vec![uint(HDX), Token::Array(vec![payout(STAKERS, 10_000)])],
			),
			(SET_CONVERSION, vec![uint(BNC), uint(HDX), conversion]),
			(SET_MIN_AMOUNT, vec![uint(BNC), uint(1u32)]),
			(SET_FEE_FLOAT, vec![uint(1u32)]),
			(SET_PAUSED, vec![Token::Bool(true)]),
			(SET_OUTSTANDING, vec![uint(BNC), uint(0u32)]),
		];

		for (signature, args) in calls {
			assert_reverted(
				call(processor.address, bob(), signature, &args),
				"caller is not the owner",
			);
		}
	});
}

#[test]
fn process_should_fail_when_paused() {
	run(|| {
		let processor = processor_with_revenue();
		assert_succeeded(call(
			processor.address,
			processor.owner,
			SET_PAUSED,
			&[Token::Bool(true)],
		));

		assert_reverted(process(&processor, BNC), "paused");

		assert_eq!(Currencies::free_balance(BNC, &processor.account), REVENUE);
	});
}

#[test]
fn callback_should_pay_nothing_when_paused() {
	run(|| {
		let processor = processor_with_revenue();
		assert_succeeded(process(&processor, BNC));
		assert_succeeded(call(
			processor.address,
			processor.owner,
			SET_PAUSED,
			&[Token::Bool(true)],
		));
		execute_trade(0);

		assert_eq!(run_callback(0), Ok(()));

		assert_eq!(balance(HDX, STAKERS), 0);
	});
}

#[test]
fn process_should_pay_out_held_output_when_unpaused() {
	run(|| {
		let processor = processor_with_revenue();
		assert_succeeded(process(&processor, BNC));
		assert_succeeded(call(
			processor.address,
			processor.owner,
			SET_PAUSED,
			&[Token::Bool(true)],
		));
		let (out, fee) = execute_trade(0);
		assert_eq!(run_callback(0), Ok(()));
		assert_succeeded(call(
			processor.address,
			processor.owner,
			SET_PAUSED,
			&[Token::Bool(false)],
		));

		assert_succeeded(process(&processor, HDX));

		assert_eq!(balance(HDX, STAKERS), (out - fee) * 5_000 / 10_000);
	});
}

#[test]
fn process_should_burn_share_when_arriving_asset_is_hdx() {
	run(|| {
		let processor = processor_with_revenue();
		assert_succeeded(call(
			processor.address,
			processor.owner,
			SET_PAYOUTS,
			&[uint(HDX), Token::Array(vec![])],
		));
		assert_succeeded(call(
			processor.address,
			processor.owner,
			SET_ACTIONS,
			&[
				uint(HDX),
				Token::Array(vec![
					action(BURN, 4_000, BURN_DESTINATION, 0),
					action(TRANSFER, 6_000, TREASURY, 0),
				]),
			],
		));
		assert_ok!(Currencies::transfer(
			RuntimeOrigin::signed(ALICE.into()),
			processor.account.clone(),
			HDX,
			50 * UNITS
		));
		let issuance = pallet_balances::TotalIssuance::<Runtime>::get();

		assert_succeeded(process(&processor, HDX));

		assert_eq!(issuance - pallet_balances::TotalIssuance::<Runtime>::get(), 20 * UNITS);
		assert_eq!(balance(HDX, TREASURY), 30 * UNITS);
	});
}

/// Under 1 HDX: the processor can take it because it holds its fee float.
const TRANSACTION_FEE: Balance = 109_720_283_161;

fn pay_transaction_fee(who: [u8; 32]) {
	use sp_runtime::traits::{DispatchTransaction, TransactionExtension};
	let call = hydradx_runtime::RuntimeCall::System(frame_system::Call::remark { remark: vec![] });
	let info = frame_support::dispatch::DispatchInfo::default();
	let len = 10;
	let (pre, _) = pallet_transaction_payment::ChargeTransactionPayment::<Runtime>::from(0)
		.validate_and_prepare(Some(AccountId::from(who)).into(), &call, &info, len, 0)
		.expect("the fee can be paid");
	assert_ok!(
		pallet_transaction_payment::ChargeTransactionPayment::<Runtime>::post_dispatch(
			pre,
			&info,
			&mut Default::default(),
			len,
			&Ok(())
		)
	);
}

#[test]
fn process_should_burn_transaction_fees_when_processor_is_their_receiver() {
	run(|| {
		let processor = processor_with_revenue();
		assert_succeeded(call(
			processor.address,
			processor.owner,
			SET_PAYOUTS,
			&[uint(HDX), Token::Array(vec![])],
		));
		assert_succeeded(call(
			processor.address,
			processor.owner,
			SET_ACTIONS,
			&[uint(HDX), Token::Array(vec![action(BURN, 10_000, BURN_DESTINATION, 0)])],
		));
		assert_ok!(hydradx_runtime::Parameters::set_fee_receiver(
			RuntimeOrigin::root(),
			pallet_parameters::FeeStream::Transaction,
			Some(processor.account.clone())
		));
		pay_transaction_fee(ALICE);
		assert_eq!(
			Currencies::free_balance(HDX, &processor.account),
			FEE_FLOAT + TRANSACTION_FEE
		);
		let issuance = pallet_balances::TotalIssuance::<Runtime>::get();

		assert_succeeded(process(&processor, HDX));

		assert_eq!(
			issuance - pallet_balances::TotalIssuance::<Runtime>::get(),
			TRANSACTION_FEE
		);
		assert_eq!(Currencies::free_balance(HDX, &processor.account), FEE_FLOAT);
	});
}

#[test]
fn set_actions_should_replace_existing_list() {
	run(|| {
		let processor = processor_with_revenue();
		assert_succeeded(call(
			processor.address,
			processor.owner,
			SET_ACTIONS,
			&[
				uint(BNC),
				Token::Array(vec![action(TRANSFER, 10_000, INPUT_DESTINATION, 0)]),
			],
		));

		assert_succeeded(call(
			processor.address,
			processor.owner,
			SET_ACTIONS,
			&[
				uint(BNC),
				Token::Array(vec![action(TRANSFER, 10_000, OVERRIDE_DESTINATION, 0)]),
			],
		));

		assert_succeeded(process(&processor, BNC));
		assert_eq!(balance(BNC, OVERRIDE_DESTINATION), REVENUE);
		assert_eq!(balance(BNC, INPUT_DESTINATION), 0);
	});
}

#[test]
fn process_should_open_one_intent_per_convert_action() {
	run(|| {
		let processor = processor_with_revenue();
		assert_succeeded(call(
			processor.address,
			processor.owner,
			SET_PAYOUTS,
			&[uint(DOT), Token::Array(vec![payout(TREASURY, 10_000)])],
		));
		assert_succeeded(call(
			processor.address,
			processor.owner,
			SET_CONVERSION,
			&[
				uint(BNC),
				uint(DOT),
				Token::Tuple(vec![uint(MAX_TRADE), uint(DOT_MIN_PRICE), uint(PERIOD), uint(SLIPPAGE)]),
			],
		));
		assert_succeeded(call(
			processor.address,
			processor.owner,
			SET_DEFAULT_ACTIONS,
			&[Token::Array(vec![
				action(CONVERT, 5_000, BURN_DESTINATION, HDX),
				action(CONVERT, 5_000, BURN_DESTINATION, DOT),
			])],
		));

		assert_succeeded(process(&processor, BNC));

		let mut budgets: Vec<(u32, Balance)> = open_intents()
			.into_iter()
			.map(|(_, intent)| match intent.data {
				IntentData::Dca(dca) => (dca.asset_out, dca.remaining_budget),
				_ => panic!("expected a recurring intent"),
			})
			.collect();
		budgets.sort();
		assert_eq!(budgets, vec![(HDX, REVENUE / 2), (DOT, REVENUE / 2)]);
	});
}

#[test]
fn set_actions_should_fail_when_transfer_destination_is_zero() {
	run(|| {
		let processor = processor_with_revenue();

		let result = call(
			processor.address,
			processor.owner,
			SET_ACTIONS,
			&[uint(BNC), Token::Array(vec![action(TRANSFER, 10_000, [0; 32], 0)])],
		);

		assert_reverted(result, "transfer needs a destination");
	});
}

#[test]
fn process_should_use_asset_actions_when_asset_has_its_own_list() {
	run(|| {
		let processor = processor_with_revenue();
		assert_succeeded(call(
			processor.address,
			processor.owner,
			SET_ACTIONS,
			&[
				uint(BNC),
				Token::Array(vec![action(TRANSFER, 10_000, OVERRIDE_DESTINATION, 0)]),
			],
		));

		assert_succeeded(process(&processor, BNC));

		assert_eq!(balance(BNC, OVERRIDE_DESTINATION), REVENUE);
		assert_eq!(balance(BNC, INPUT_DESTINATION), 0);
	});
}

#[test]
fn process_should_use_default_actions_when_asset_list_is_removed() {
	run(|| {
		let processor = processor_with_revenue();
		assert_succeeded(call(
			processor.address,
			processor.owner,
			SET_ACTIONS,
			&[
				uint(BNC),
				Token::Array(vec![action(TRANSFER, 10_000, OVERRIDE_DESTINATION, 0)]),
			],
		));
		assert_succeeded(call(
			processor.address,
			processor.owner,
			SET_ACTIONS,
			&[uint(BNC), Token::Array(vec![])],
		));

		assert_succeeded(process(&processor, BNC));

		assert_eq!(balance(BNC, INPUT_DESTINATION), TRANSFERRED);
	});
}

#[test]
fn process_should_fail_when_default_actions_burn_asset_other_than_hdx() {
	run(|| {
		let processor = processor_with_revenue();
		assert_succeeded(call(
			processor.address,
			processor.owner,
			SET_DEFAULT_ACTIONS,
			&[Token::Array(vec![action(BURN, 10_000, BURN_DESTINATION, 0)])],
		));

		assert_reverted(process(&processor, BNC), "only HDX can be burned");

		assert_eq!(Currencies::free_balance(BNC, &processor.account), REVENUE);
	});
}

#[test]
fn process_should_fail_when_convert_target_has_no_payout_list() {
	run(|| {
		let processor = processor_with_revenue();
		assert_succeeded(call(
			processor.address,
			processor.owner,
			SET_PAYOUTS,
			&[uint(HDX), Token::Array(vec![])],
		));

		assert_reverted(process(&processor, BNC), "target has no payouts");

		assert_eq!(Currencies::free_balance(BNC, &processor.account), REVENUE);
	});
}

fn read_list(processor: &Processor, signature: &str, args: &[Token], item: Vec<ParamType>) -> Vec<Token> {
	let result = call(processor.address, bob(), signature, args);
	let list = ethabi::decode(&[ParamType::Array(Box::new(ParamType::Tuple(item)))], &result.value)
		.expect("a list")
		.remove(0);
	list.into_array().expect("a list")
}

fn action_type() -> Vec<ParamType> {
	vec![
		ParamType::Uint(8),
		ParamType::Uint(16),
		ParamType::FixedBytes(32),
		ParamType::Uint(32),
	]
}

/// Makes the processor convert all its BNC into DOT, paid to one destination.
fn convert_into_dot(processor: &Processor) {
	assert_succeeded(call(
		processor.address,
		processor.owner,
		SET_PAYOUTS,
		&[uint(DOT), Token::Array(vec![payout(TREASURY, 10_000)])],
	));
	assert_succeeded(call(
		processor.address,
		processor.owner,
		SET_CONVERSION,
		&[
			uint(BNC),
			uint(DOT),
			Token::Tuple(vec![uint(MAX_TRADE), uint(DOT_MIN_PRICE), uint(PERIOD), uint(SLIPPAGE)]),
		],
	));
	assert_succeeded(call(
		processor.address,
		processor.owner,
		SET_DEFAULT_ACTIONS,
		&[Token::Array(vec![action(CONVERT, 10_000, BURN_DESTINATION, DOT)])],
	));
}

#[test]
fn get_default_actions_should_return_list_set_at_creation() {
	run(|| {
		let processor = processor_with_revenue();

		assert_eq!(
			read_list(&processor, GET_DEFAULT_ACTIONS, &[], action_type()),
			default_actions()
		);
	});
}

#[test]
fn get_actions_should_return_list_of_asset() {
	run(|| {
		let processor = processor_with_revenue();
		let list = vec![action(TRANSFER, 10_000, OVERRIDE_DESTINATION, 0)];
		assert_succeeded(call(
			processor.address,
			processor.owner,
			SET_ACTIONS,
			&[uint(BNC), Token::Array(list.clone())],
		));

		assert_eq!(read_list(&processor, GET_ACTIONS, &[uint(BNC)], action_type()), list);
	});
}

#[test]
fn get_payouts_should_return_list_of_asset() {
	run(|| {
		let processor = processor_with_revenue();

		assert_eq!(
			read_list(
				&processor,
				GET_PAYOUTS,
				&[uint(HDX)],
				vec![ParamType::FixedBytes(32), ParamType::Uint(16)]
			),
			vec![
				payout(STAKERS, 5_000),
				payout(TREASURY, 3_000),
				payout(BURN_DESTINATION, 2_000)
			]
		);
	});
}

#[test]
fn process_should_fail_when_converted_asset_has_no_minimum_amount() {
	run(|| {
		let processor = processor_with_revenue();
		assert_succeeded(call(
			processor.address,
			processor.owner,
			SET_MIN_AMOUNT,
			&[uint(BNC), uint(0u32)],
		));

		assert_reverted(process(&processor, BNC), "no minimum amount");
	});
}

#[test]
fn cancel_intent_should_let_asset_be_processed_again() {
	run(|| {
		let processor = processor_with_revenue();
		assert_succeeded(process(&processor, BNC));
		let (id, _) = open_intents().remove(0);

		assert_succeeded(call(
			processor.address,
			processor.owner,
			CANCEL_INTENT,
			&[uint(id), uint(BNC)],
		));

		assert_succeeded(process(&processor, BNC));
	});
}

#[test]
fn set_actions_should_fail_when_list_is_too_long() {
	run(|| {
		let processor = processor_with_revenue();
		let mut list = vec![action(TRANSFER, 909, INPUT_DESTINATION, 0); 10];
		list.push(action(TRANSFER, 910, INPUT_DESTINATION, 0));

		assert_reverted(
			call(
				processor.address,
				processor.owner,
				SET_ACTIONS,
				&[uint(BNC), Token::Array(list)],
			),
			"too many actions",
		);
	});
}

#[test]
fn callback_should_pay_target_when_target_is_not_hdx() {
	run(|| {
		let processor = processor_with_revenue();
		convert_into_dot(&processor);
		assert_succeeded(process(&processor, BNC));

		let (out, fee) = execute_trade(0);
		assert_eq!(run_callback(0), Ok(()));

		assert_eq!(out, DOT_FIRST_TRADE_OUT);
		assert_eq!(balance(DOT, TREASURY), out);
		assert_eq!(Currencies::free_balance(HDX, &processor.account), FEE_FLOAT - fee);
	});
}

#[test]
fn process_should_pay_out_target_when_callback_fee_cannot_be_paid() {
	run(|| {
		let processor = processor_with_revenue();
		// The smallest float is less than the callback fee.
		assert_succeeded(call(processor.address, processor.owner, SET_FEE_FLOAT, &[uint(UNITS)]));
		assert_succeeded(process(&processor, HDX));
		assert_eq!(Currencies::free_balance(HDX, &processor.account), UNITS);
		convert_into_dot(&processor);
		assert_succeeded(process(&processor, BNC));
		let (id, _) = open_intents().remove(0);

		hydradx_run_to_next_block();
		run_and_submit_as::<V4Solver>(SolverMode::V4, "trade without callback");
		assert!(last_hydra_events(50).into_iter().any(|event| matches!(
			event,
			RuntimeEvent::Intent(pallet_intent::Event::FailedToQueueCallback { id: failed, .. }) if failed == id
		)));
		assert_eq!(balance(DOT, TREASURY), 0);

		assert_succeeded(process(&processor, DOT));

		assert_eq!(balance(DOT, TREASURY), DOT_FIRST_TRADE_OUT);
	});
}

#[test]
fn callback_should_pay_target_when_target_is_erc20() {
	run(|| {
		let processor = processor_with_revenue();
		assert_succeeded(call(
			processor.address,
			processor.owner,
			SET_PAYOUTS,
			&[uint(HOLLAR), Token::Array(vec![payout(TREASURY, 10_000)])],
		));
		assert_succeeded(call(
			processor.address,
			processor.owner,
			SET_CONVERSION,
			&[
				uint(BNC),
				uint(HOLLAR),
				Token::Tuple(vec![
					uint(MAX_TRADE),
					uint(BNC_HOLLAR_MIN_PRICE),
					uint(PERIOD),
					uint(SLIPPAGE),
				]),
			],
		));
		assert_succeeded(call(
			processor.address,
			processor.owner,
			SET_DEFAULT_ACTIONS,
			&[Token::Array(vec![action(CONVERT, 10_000, BURN_DESTINATION, HOLLAR)])],
		));
		assert_succeeded(process(&processor, BNC));

		let (out, _) = execute_trade(0);
		assert_eq!(run_callback(0), Ok(()));

		assert_eq!(out, HOLLAR_FROM_BNC_FIRST_TRADE_OUT);
		assert_eq!(balance(HOLLAR, TREASURY), out);
	});
}

const SOURCE: [u8; 20] = [0x51; 20];
const SOURCE_BALANCE: Balance = 7 * UNITS;

fn asset_address(asset: u32) -> EvmAddress {
	use hydradx_runtime::evm::precompiles::erc20_mapping::HydraErc20Mapping;
	use hydradx_traits::evm::Erc20Encoding;
	HydraErc20Mapping::encode_evm_address(asset)
}

/// An account that holds `amount` of `asset` and lets the processor spend `allowance` of it.
fn source_with(processor: &Processor, asset: u32, amount: Balance, allowance: Balance) -> AccountId {
	let source = EvmAddress::from(SOURCE);
	let account = EVMAccounts::account_id(source);
	assert_ok!(Currencies::transfer(
		RuntimeOrigin::signed(ALICE.into()),
		account.clone(),
		asset,
		amount
	));
	assert_succeeded(call(
		asset_address(asset),
		source,
		APPROVE,
		&[Token::Address(processor.address), uint(allowance)],
	));
	account
}

fn pull(processor: &Processor, asset: u32) -> CallResult {
	call(
		processor.address,
		bob(),
		PULL,
		&[uint(asset), Token::Address(SOURCE.into())],
	)
}

#[test]
fn pull_should_move_whole_balance_to_processor_when_allowance_covers_it() {
	run(|| {
		let processor = processor_with_revenue();
		let source = source_with(&processor, BNC, SOURCE_BALANCE, Balance::MAX);

		assert_succeeded(pull(&processor, BNC));

		assert_eq!(Currencies::free_balance(BNC, &source), 0);
		assert_eq!(
			Currencies::free_balance(BNC, &processor.account),
			REVENUE + SOURCE_BALANCE
		);
	});
}

#[test]
fn pull_should_move_only_the_allowance_when_balance_is_larger() {
	run(|| {
		let processor = processor_with_revenue();
		let source = source_with(&processor, BNC, SOURCE_BALANCE, 3 * UNITS);

		assert_succeeded(pull(&processor, BNC));

		assert_eq!(Currencies::free_balance(BNC, &source), SOURCE_BALANCE - 3 * UNITS);
		assert_eq!(Currencies::free_balance(BNC, &processor.account), REVENUE + 3 * UNITS);
	});
}

#[test]
fn pull_should_fail_when_source_has_not_approved_processor() {
	run(|| {
		let processor = processor_with_revenue();
		let source = source_with(&processor, BNC, SOURCE_BALANCE, 0);

		assert_reverted(pull(&processor, BNC), "nothing to pull");

		assert_eq!(Currencies::free_balance(BNC, &source), SOURCE_BALANCE);
	});
}

#[test]
fn pull_should_move_erc20_asset_when_source_approved_its_asset_address() {
	run(|| {
		let processor = processor_with_hollar_revenue();
		let source = source_with(&processor, HOLLAR, 5 * HOLLAR_UNITS, Balance::MAX);

		assert_succeeded(pull(&processor, HOLLAR));

		assert_eq!(Currencies::free_balance(HOLLAR, &source), 0);
		assert_eq!(
			Currencies::free_balance(HOLLAR, &processor.account),
			HOLLAR_REVENUE + 5 * HOLLAR_UNITS
		);
	});
}

#[test]
fn fee_float_should_be_one_hdx_when_processor_is_created() {
	run(|| {
		let alice: AccountId = ALICE.into();
		let owner = EVMAccounts::evm_address(&alice);
		let factory = deploy_factory(owner);
		assert_succeeded(create_processor(factory, owner, default_actions()));

		let result = call(predicted_address(factory), bob(), "feeFloat()", &[]);

		assert_eq!(U256::from_big_endian(&result.value), U256::from(UNITS));
	});
}

#[test]
fn set_fee_float_should_fail_when_below_one_hdx() {
	run(|| {
		let processor = processor_with_revenue();

		assert_reverted(
			call(processor.address, processor.owner, SET_FEE_FLOAT, &[uint(UNITS - 1)]),
			"fee float below 1 HDX",
		);
	});
}

const H2O: u32 = 1;
const PROTOCOL_FEE_H2O: Balance = 62_494_848_281;
/// 1,000 HDX for one H2O, so the least a trade may return is above 1 HDX.
const H2O_MIN_PRICE: u128 = 1_000_000_000_000_000_000_000;
const ASSET_FEE_BNC: Balance = 8_421_830_575_177;

fn set_fee_receiver(stream: pallet_parameters::FeeStream, processor: &Processor) {
	assert_ok!(hydradx_runtime::Parameters::set_fee_receiver(
		RuntimeOrigin::root(),
		stream,
		Some(processor.account.clone())
	));
}

#[test]
fn callback_should_burn_hdx_bought_for_protocol_fee_when_processor_is_omnipool_protocol_fee_receiver() {
	run(|| {
		let processor = processor_with_revenue();
		set_fee_receiver(pallet_parameters::FeeStream::OmnipoolProtocol, &processor);
		hydradx_run_to_next_block();
		assert_ok!(hydradx_runtime::Omnipool::sell(
			RuntimeOrigin::signed(ALICE.into()),
			HDX,
			BNC,
			100_000 * UNITS,
			0
		));
		assert_eq!(Currencies::free_balance(H2O, &processor.account), PROTOCOL_FEE_H2O);
		assert_succeeded(call(
			processor.address,
			processor.owner,
			SET_PAYOUTS,
			&[uint(HDX), Token::Array(vec![payout(BURN_DESTINATION, 10_000)])],
		));
		assert_succeeded(call(
			processor.address,
			processor.owner,
			SET_ACTIONS,
			&[
				uint(H2O),
				Token::Array(vec![action(CONVERT, 10_000, BURN_DESTINATION, HDX)]),
			],
		));
		assert_succeeded(call(
			processor.address,
			processor.owner,
			SET_CONVERSION,
			&[
				uint(H2O),
				uint(HDX),
				Token::Tuple(vec![
					uint(PROTOCOL_FEE_H2O),
					uint(H2O_MIN_PRICE),
					uint(PERIOD),
					uint(SLIPPAGE),
				]),
			],
		));
		assert_succeeded(call(
			processor.address,
			processor.owner,
			SET_MIN_AMOUNT,
			&[uint(H2O), uint(PROTOCOL_FEE_H2O / 2)],
		));

		assert_succeeded(process(&processor, H2O));
		let (out, fee) = execute_trade(0);
		let issuance = pallet_balances::TotalIssuance::<Runtime>::get();
		assert_eq!(run_callback(0), Ok(()));

		assert_eq!(Currencies::free_balance(H2O, &processor.account), 0);
		assert_eq!(Currencies::reserved_balance(H2O, &processor.account), 0);
		assert_eq!(issuance - pallet_balances::TotalIssuance::<Runtime>::get(), out - fee);
		assert_eq!(Currencies::free_balance(HDX, &processor.account), FEE_FLOAT);
	});
}

#[test]
fn process_should_convert_asset_fee_when_processor_is_omnipool_asset_fee_receiver() {
	run(|| {
		let processor = processor_with_revenue();
		set_fee_receiver(pallet_parameters::FeeStream::OmnipoolAsset, &processor);
		let pot = Currencies::free_balance(BNC, &hydradx_runtime::FeeProcessor::pot_account_id());
		hydradx_run_to_next_block();

		assert_ok!(hydradx_runtime::Omnipool::sell(
			RuntimeOrigin::signed(ALICE.into()),
			HDX,
			BNC,
			100_000 * UNITS,
			0
		));

		assert_eq!(
			Currencies::free_balance(BNC, &processor.account),
			REVENUE + ASSET_FEE_BNC
		);
		assert_eq!(
			Currencies::free_balance(BNC, &hydradx_runtime::FeeProcessor::pot_account_id()),
			pot
		);
		assert_succeeded(process(&processor, BNC));
		assert_eq!(open_intents().len(), 1);
		assert_eq!(
			Currencies::free_balance(BNC, &INPUT_DESTINATION.into()),
			(REVENUE + ASSET_FEE_BNC) * 2_000 / 10_000
		);
	});
}

/// Input of `asset` the processor counts as still held by its open intents.
fn outstanding(processor: &Processor, asset: u32) -> Balance {
	let result = call(processor.address, bob(), "outstanding(uint32)", &[uint(asset)]);
	assert!(matches!(result.exit_reason, ExitReason::Succeed(_)));
	U256::from_big_endian(&result.value).as_u128()
}

fn add_revenue(processor: &Processor) {
	assert_ok!(Currencies::transfer(
		RuntimeOrigin::signed(ALICE.into()),
		processor.account.clone(),
		BNC,
		REVENUE
	));
}

/// Makes the processor convert half of its BNC into HDX and half into DOT.
fn convert_into_hdx_and_dot(processor: &Processor) {
	convert_into_dot(processor);
	assert_succeeded(call(
		processor.address,
		processor.owner,
		SET_DEFAULT_ACTIONS,
		&[Token::Array(vec![
			action(CONVERT, 5_000, BURN_DESTINATION, HDX),
			action(CONVERT, 5_000, BURN_DESTINATION, DOT),
		])],
	));
}

fn intent_into(target: u32) -> IntentId {
	open_intents()
		.into_iter()
		.find_map(|(id, intent)| (intent.data.asset_out() == target).then_some(id))
		.expect("an open intent")
}

#[test]
fn process_should_count_converted_input_as_outstanding() {
	run(|| {
		let processor = processor_with_revenue();

		assert_succeeded(process(&processor, BNC));

		assert_eq!(outstanding(&processor, BNC), 2 * MAX_TRADE);
	});
}

#[test]
fn process_should_fail_when_conversion_is_still_open_after_its_expected_duration() {
	run(|| {
		let processor = processor_with_revenue();
		assert_succeeded(process(&processor, BNC));
		// Two trades one period apart; nothing settles them here.
		for _ in 0..=2 * PERIOD {
			hydradx_run_to_next_block();
		}
		add_revenue(&processor);

		assert_reverted(process(&processor, BNC), "conversion is still running");

		assert_eq!(open_intents().len(), 1);
	});
}

#[test]
fn process_should_open_next_conversion_when_every_trade_of_previous_one_called_back() {
	run(|| {
		let processor = processor_with_revenue();
		assert_succeeded(process(&processor, BNC));
		execute_trade(0);
		assert_eq!(run_callback(0), Ok(()));
		assert_eq!(outstanding(&processor, BNC), MAX_TRADE);
		for _ in 0..PERIOD {
			hydradx_run_to_next_block();
		}
		run_and_submit_as::<V4Solver>(SolverMode::V4, "revenue processor second trade");
		assert_eq!(run_callback(1), Ok(()));
		assert_eq!(outstanding(&processor, BNC), 0);
		add_revenue(&processor);

		assert_succeeded(process(&processor, BNC));

		assert_eq!(open_intents().len(), 1);
	});
}

#[test]
fn set_outstanding_should_let_asset_be_processed_when_a_callback_was_lost() {
	run(|| {
		let processor = processor_with_revenue();
		assert_succeeded(process(&processor, BNC));
		execute_trade(0);
		for _ in 0..PERIOD {
			hydradx_run_to_next_block();
		}
		run_and_submit_as::<V4Solver>(SolverMode::V4, "revenue processor second trade");
		assert_eq!(run_callback(1), Ok(()));
		assert_eq!(open_intents().len(), 0);
		assert_eq!(outstanding(&processor, BNC), MAX_TRADE);
		add_revenue(&processor);
		assert_reverted(process(&processor, BNC), "conversion is still running");

		assert_succeeded(call(
			processor.address,
			processor.owner,
			SET_OUTSTANDING,
			&[uint(BNC), uint(0u32)],
		));

		assert_succeeded(process(&processor, BNC));
	});
}

#[test]
fn callback_should_reduce_outstanding_when_its_payout_fails() {
	run(|| {
		let processor = processor_with_revenue();
		convert_into_dot(&processor);
		// One hundredth of a percent of a trade's output is below DOT's minimum balance.
		assert_succeeded(call(
			processor.address,
			processor.owner,
			SET_PAYOUTS,
			&[
				uint(DOT),
				Token::Array(vec![payout(STAKERS, 1), payout(TREASURY, 9_999)]),
			],
		));
		assert_succeeded(process(&processor, BNC));
		assert_eq!(outstanding(&processor, BNC), 3 * (REVENUE / 3));
		let (out, _) = execute_trade(0);

		assert_eq!(run_callback(0), Ok(()));

		assert_eq!(outstanding(&processor, BNC), 2 * (REVENUE / 3));
		assert_eq!(balance(DOT, TREASURY), 0);
		assert_eq!(Currencies::free_balance(DOT, &processor.account), out);
	});
}

#[test]
fn cancel_intent_should_keep_asset_locked_when_another_conversion_of_it_is_open() {
	run(|| {
		let processor = processor_with_revenue();
		convert_into_hdx_and_dot(&processor);
		assert_succeeded(process(&processor, BNC));
		assert_eq!(outstanding(&processor, BNC), REVENUE);

		assert_succeeded(call(
			processor.address,
			processor.owner,
			CANCEL_INTENT,
			&[uint(intent_into(HDX)), uint(BNC)],
		));

		assert_eq!(outstanding(&processor, BNC), REVENUE / 2);
		assert_reverted(process(&processor, BNC), "conversion is still running");
	});
}

#[test]
fn cancel_intent_should_leave_outstanding_unchanged_when_asset_is_not_the_intents_input() {
	run(|| {
		let processor = processor_with_revenue();
		assert_succeeded(process(&processor, BNC));
		let (id, _) = open_intents().remove(0);

		assert_succeeded(call(
			processor.address,
			processor.owner,
			CANCEL_INTENT,
			&[uint(id), uint(DOT)],
		));

		assert_eq!(outstanding(&processor, BNC), 2 * MAX_TRADE);
	});
}

#[test]
fn process_should_fail_when_largest_trade_is_below_twice_the_minimum() {
	run(|| {
		let processor = processor_with_revenue();
		assert_succeeded(call(
			processor.address,
			processor.owner,
			SET_MIN_AMOUNT,
			&[uint(BNC), uint(MAX_TRADE / 2 + 1)],
		));

		assert_reverted(process(&processor, BNC), "largest trade below twice the minimum");

		assert_eq!(Currencies::free_balance(BNC, &processor.account), REVENUE);
	});
}

#[test]
fn process_should_fail_when_converted_share_is_below_minimum() {
	run(|| {
		// 80% of the revenue is converted: 8 BNC against a minimum of 9.
		let processor = processor_with(BNC, REVENUE, 2 * REVENUE, MIN_PRICE);
		assert_succeeded(call(
			processor.address,
			processor.owner,
			SET_MIN_AMOUNT,
			&[uint(BNC), uint(9 * UNITS)],
		));

		assert_reverted(process(&processor, BNC), "share below minimum");

		assert_eq!(Currencies::free_balance(BNC, &processor.account), REVENUE);
	});
}

#[test]
fn process_should_round_minimum_output_up_when_minimum_price_gives_a_fraction() {
	run(|| {
		let processor = processor_with(BNC, REVENUE, MAX_TRADE, MIN_PRICE + 1);

		assert_succeeded(process(&processor, BNC));

		let (_, intent) = open_intents().remove(0);
		assert_eq!(intent.data.amount_out(), MIN_OUT + 1);
	});
}

#[test]
fn set_actions_should_fail_when_a_share_is_zero() {
	run(|| {
		let processor = processor_with_revenue();

		let result = call(
			processor.address,
			processor.owner,
			SET_ACTIONS,
			&[
				uint(BNC),
				Token::Array(vec![
					action(TRANSFER, 10_000, INPUT_DESTINATION, 0),
					action(CONVERT, 0, BURN_DESTINATION, HDX),
				]),
			],
		);

		assert_reverted(result, "zero share");
	});
}

#[test]
fn set_payouts_should_fail_when_a_share_is_zero() {
	run(|| {
		let processor = processor_with_revenue();

		let result = call(
			processor.address,
			processor.owner,
			SET_PAYOUTS,
			&[
				uint(HDX),
				Token::Array(vec![payout(STAKERS, 10_000), payout(TREASURY, 0)]),
			],
		);

		assert_reverted(result, "zero share");
	});
}
