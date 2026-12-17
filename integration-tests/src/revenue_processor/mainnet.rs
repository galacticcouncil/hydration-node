//! The HOLLAR interest stream end to end on mainnet state: every owner step goes through
//! `dispatcher.dispatch_as_aave_manager`, as a referendum would send it.

use super::*;
use frame_support::traits::OnInitialize;
use hex_literal::hex;
use hydradx_runtime::{RuntimeCall, Scheduler, System};
use pallet_evm::FeeCalculator;
use pallet_evm::{ExitError, ExitSucceed};
use pretty_assertions::assert_eq;
use sp_runtime::traits::Dispatchable;

const SNAPSHOT: &str = "snapshots/revenue/SNAPSHOT";

const HOLLAR_ATOKENS: [[u8; 20]; 3] = [
	hex!("8C0f3b9602374198974d2B2679d14a386f5b108e"),
	hex!("116D7Bb8E4e2a4C932B4d36c115D4122dc360462"),
	hex!("Ef313C2baf19cE58eEB6Df9c82aE41C7387AFE3E"),
];
const COLLECTOR: [u8; 20] = hex!("E52567fF06aCd6CBe7BA94dc777a3126e180B6d9");
/// HOLLAR interest waiting in the three aTokens at the snapshot block.
const WAITING_INTEREST: Balance =
	34_470_788_773_172_872_077_741 + 4_293_893_282_029_816_455_385 + 3_552_309_487_086_489_256_902;

/// aDOT and USDT the Collector holds at the snapshot block.
const COLLECTOR_ADOT: Balance = 37_595_429_551_600;
const COLLECTOR_USDT: Balance = 2_565_096_025;

const UPDATE_GHO_TREASURY: &str = "updateGhoTreasury(address)";
const DISTRIBUTE_FEES: &str = "distributeFeesToTreasury()";

const INTEREST_MAX_TRADE: Balance = 50 * HOLLAR_UNITS;
const INTEREST_TRADES: Balance = 847;
const INTEREST_SLIPPAGE: u32 = 30_000;
/// HDX the first trade of the interest returns at the snapshot block.
const INTEREST_FIRST_TRADE_OUT: Balance = 10_812_134_861_523_352;
/// What the processor pays for one callback at the snapshot block's fee multiplier.
const CALLBACK_FEE: Balance = 392_509_543_570;

const CONVERT_GAS_USED: u64 = 212_188;
const TRANSFER_AND_CONVERT_GAS_USED: u64 = 315_896;
/// `Currencies.transfer` of an ERC-20 asset declares 512 KiB of proof, which a transaction has to
/// cover with four gas per byte whatever it ends up using.
const ERC20_TRANSFER_GAS_LIMIT: u64 = 3_000_000;

fn aave_manager() -> EvmAddress {
	EVMAccounts::evm_address(&pallet_dispatcher::AaveManagerAccount::<Runtime>::get())
}

fn evm_call_as_aave_manager(target: EvmAddress, signature: &str, args: &[Token], gas_limit: u64) -> RuntimeCall {
	let mut input = sp_io::hashing::keccak_256(signature.as_bytes())[..4].to_vec();
	input.extend(encode(args));
	let (gas_price, _) = hydradx_runtime::DynamicEvmFee::min_gas_price();

	RuntimeCall::Dispatcher(pallet_dispatcher::Call::dispatch_as_aave_manager {
		call: Box::new(RuntimeCall::EVM(pallet_evm::Call::call {
			source: aave_manager(),
			target,
			input,
			value: U256::zero(),
			gas_limit,
			max_fee_per_gas: gas_price,
			max_priority_fee_per_gas: None,
			nonce: None,
			access_list: vec![],
			authorization_list: vec![],
		})),
	})
}

/// Makes an EVM call the way a referendum does and fails if the dispatch or the EVM call failed.
fn call_as_aave_manager(target: EvmAddress, signature: &str, args: &[Token]) {
	let mark = System::events().len();

	assert_ok!(evm_call_as_aave_manager(target, signature, args, 3_000_000).dispatch(RuntimeOrigin::root()));

	let events: Vec<RuntimeEvent> = System::events().into_iter().skip(mark).map(|r| r.event).collect();
	assert!(
		events.iter().any(|event| matches!(
			event,
			RuntimeEvent::Dispatcher(pallet_dispatcher::Event::AaveManagerCallDispatched { result: Ok(..), .. })
		)),
		"{signature}: dispatch failed: {events:?}"
	);
	assert!(
		!events
			.iter()
			.any(|event| matches!(event, RuntimeEvent::EVM(pallet_evm::Event::ExecutedFailed { .. }))),
		"{signature}: EVM call failed"
	);
}

/// A processor owned by the Aave manager account that converts everything into HDX, with the
/// three HOLLAR aTokens paying their interest to it.
fn processor_for_hollar_interest(default_actions: Vec<Token>) -> Processor {
	let deployer = alice();
	let owner = aave_manager();
	let implementation = deploy_contract("RevenueProcessor", deployer);
	let factory = deploy_contract_code(factory_code(owner, implementation), deployer);

	call_as_aave_manager(
		factory,
		CREATE,
		&[Token::FixedBytes(SALT.to_vec()), Token::Array(default_actions)],
	);
	let address = predicted_address(factory);
	let account = EVMAccounts::account_id(address);

	call_as_aave_manager(
		address,
		SET_PAYOUTS,
		&[
			uint(HDX),
			Token::Array(vec![
				payout(STAKERS, 5_000),
				payout(TREASURY, 3_000),
				payout(BURN_DESTINATION, 2_000),
			]),
		],
	);
	call_as_aave_manager(
		address,
		SET_CONVERSION,
		&[
			uint(HOLLAR),
			uint(HDX),
			Token::Tuple(vec![
				uint(INTEREST_MAX_TRADE),
				uint(HOLLAR_MIN_PRICE),
				uint(PERIOD),
				uint(INTEREST_SLIPPAGE),
			]),
		],
	);
	call_as_aave_manager(address, SET_MIN_AMOUNT, &[uint(HOLLAR), uint(HOLLAR_UNITS)]);
	call_as_aave_manager(address, SET_FEE_FLOAT, &[uint(FEE_FLOAT)]);
	assert_ok!(Currencies::transfer(
		RuntimeOrigin::signed(ALICE.into()),
		account.clone(),
		HDX,
		FEE_FLOAT
	));

	for atoken in HOLLAR_ATOKENS {
		call_as_aave_manager(atoken.into(), UPDATE_GHO_TREASURY, &[Token::Address(address)]);
	}

	Processor {
		address,
		account,
		owner,
		factory,
	}
}

fn convert_everything() -> Vec<Token> {
	vec![action(CONVERT, 10_000, BURN_DESTINATION, HDX)]
}

fn distribute_interest() {
	for atoken in HOLLAR_ATOKENS {
		assert_succeeded(call(atoken.into(), bob(), DISTRIBUTE_FEES, &[]));
	}
}

/// Lets ICE solve the block's intents, then runs queued callbacks up to the processor's own.
/// Returns the HDX the trade paid the processor and the fee it was charged for the callback.
fn execute_trade_and_callback(processor: &Processor) -> (Balance, Balance) {
	hydradx_run_to_next_block();
	let mark = System::events().len();
	run_and_submit_as::<V4Solver>(SolverMode::V4, "hollar interest trade");
	let fee = System::events()
		.into_iter()
		.skip(mark)
		.find_map(|record| match record.event {
			RuntimeEvent::LazyExecutor(pallet_lazy_executor::Event::Queued { who, fees, .. })
				if who == processor.account =>
			{
				Some(fees)
			}
			_ => None,
		})
		.expect("the processor's callback is queued");

	let mut id = LazyExecutor::dispatch_next_id();
	loop {
		let queued = LazyExecutor::call_queue(id).expect("the processor's callback is in the queue");
		let result = run_callback(id);
		if queued.owner == processor.account {
			assert_eq!(result, Ok(()));
			return (queued.action.amount_out, fee);
		}
		id += 1;
	}
}

fn run_on_mainnet(test: impl FnOnce()) {
	TestNet::reset();
	crate::driver::HydrationTestDriver::with_snapshot(SNAPSHOT)
		.endow_account(ALICE.into(), HDX, 1_000_000 * UNITS)
		.execute(|| {
			// The harness feeds its own relay chain data, which the relay block number, block window and
			// message queue heads scraped from mainnet all reject.
			let _ = frame_support::storage::unhashed::clear_prefix(
				&sp_io::hashing::twox_128(b"ParachainSystem"),
				None,
				None,
			);
			test()
		});
}

#[test]
#[ignore = "needs the gitignored snapshots/revenue/SNAPSHOT scrape of block 18,123,348"]
fn distribute_fees_should_send_waiting_hollar_interest_to_processor_when_treasury_is_repointed() {
	run_on_mainnet(|| {
		let processor = processor_for_hollar_interest(convert_everything());
		let collector = Currencies::free_balance(HOLLAR, &EVMAccounts::account_id(COLLECTOR.into()));

		distribute_interest();

		assert_eq!(Currencies::free_balance(HOLLAR, &processor.account), WAITING_INTEREST);
		assert_eq!(
			Currencies::free_balance(HOLLAR, &EVMAccounts::account_id(COLLECTOR.into())),
			collector
		);
	});
}

#[test]
#[ignore = "needs the gitignored snapshots/revenue/SNAPSHOT scrape of block 18,123,348"]
fn process_should_put_whole_hollar_interest_into_one_intent_on_mainnet_state() {
	run_on_mainnet(|| {
		let processor = processor_for_hollar_interest(convert_everything());
		distribute_interest();

		assert_succeeded(process(&processor, HOLLAR));

		let per_trade = WAITING_INTEREST / INTEREST_TRADES;
		let own = own_intents(&processor);
		assert_eq!(own.len(), 1);
		let IntentData::Dca(ref dca) = own[0].data else {
			panic!("expected a recurring intent");
		};
		assert_eq!(dca.amount_in, per_trade);
		assert_eq!(dca.remaining_budget, per_trade * INTEREST_TRADES);
		assert_eq!(
			Currencies::free_balance(HOLLAR, &processor.account),
			WAITING_INTEREST - per_trade * INTEREST_TRADES
		);
	});
}

#[test]
#[ignore = "needs the gitignored snapshots/revenue/SNAPSHOT scrape of block 18,123,348"]
fn callback_should_pay_hdx_to_destinations_when_hollar_interest_is_converted_on_mainnet_state() {
	run_on_mainnet(|| {
		let processor = processor_for_hollar_interest(convert_everything());
		distribute_interest();
		assert_succeeded(process(&processor, HOLLAR));

		let (out, fee) = execute_trade_and_callback(&processor);

		assert_eq!(out, INTEREST_FIRST_TRADE_OUT);
		assert_eq!(fee, CALLBACK_FEE);
		let paid = out - fee;
		assert_eq!(balance(HDX, STAKERS), paid * 5_000 / 10_000);
		assert_eq!(balance(HDX, TREASURY), paid * 3_000 / 10_000);
		assert_eq!(Currencies::free_balance(HDX, &processor.account), FEE_FLOAT);
	});
}

/// Sends `process(asset)` as a signed Ethereum transaction from a keeper with no rights on the processor.
/// Returns how the transaction ended and the gas it used, or `None` if it was not accepted into a block.
fn process_as_ethereum_transaction(processor: &Processor, asset: u32, gas_limit: u64) -> Option<(ExitReason, u64)> {
	use crate::utils::accounts::{alith_evm_account, alith_evm_address, alith_secret_key};
	use ethereum::{
		eip2930::TransactionSignature, EIP1559Transaction, EIP1559TransactionMessage, ReceiptV4, TransactionAction,
		TransactionV2,
	};
	use libsecp256k1::{sign, Message, SecretKey};
	use pallet_evm_accounts::EvmNonceProvider;
	use sp_core::Get;

	assert_ok!(Currencies::update_balance(
		RuntimeOrigin::root(),
		alith_evm_account(),
		crate::polkadot_test_net::WETH,
		crate::polkadot_test_net::to_ether(1) as i128,
	));
	let mut input = sp_io::hashing::keccak_256(PROCESS.as_bytes())[..4].to_vec();
	input.extend(encode(&[uint(asset)]));
	let (gas_price, _) = hydradx_runtime::DynamicEvmFee::min_gas_price();
	let message = EIP1559TransactionMessage {
		chain_id: <Runtime as pallet_evm::Config>::ChainId::get(),
		nonce: hydradx_runtime::evm::EvmNonceProvider::get_nonce(alith_evm_address()),
		max_priority_fee_per_gas: U256::zero(),
		max_fee_per_gas: gas_price * 2,
		gas_limit: gas_limit.into(),
		action: TransactionAction::Call(processor.address),
		value: U256::zero(),
		input,
		access_list: vec![],
	};
	let secret_key = SecretKey::parse(&alith_secret_key()).expect("valid secret key");
	let (signature, recovery_id) = sign(&Message::parse(&message.hash().0), &secret_key);
	let signature = TransactionSignature::new(
		recovery_id.serialize() != 0,
		sp_core::H256::from(signature.r.b32()),
		sp_core::H256::from(signature.s.b32()),
	)
	.expect("valid signature");
	let transaction = TransactionV2::EIP1559(EIP1559Transaction {
		chain_id: message.chain_id,
		nonce: message.nonce,
		max_priority_fee_per_gas: message.max_priority_fee_per_gas,
		max_fee_per_gas: message.max_fee_per_gas,
		gas_limit: message.gas_limit,
		action: message.action,
		value: message.value,
		input: message.input,
		access_list: message.access_list,
		signature,
	});

	let mark = System::events().len();
	let extrinsic =
		hydradx_runtime::HydraUncheckedExtrinsic::new_bare(RuntimeCall::Ethereum(pallet_ethereum::Call::transact {
			transaction: transaction.into(),
		}));
	hydradx_runtime::Executive::apply_extrinsic(extrinsic).ok()?.ok()?;

	let exit_reason = System::events()
		.into_iter()
		.skip(mark)
		.find_map(|record| match record.event {
			RuntimeEvent::Ethereum(pallet_ethereum::Event::Executed { exit_reason, .. }) => Some(exit_reason),
			_ => None,
		})
		.expect("the transaction was executed");
	let index = pallet_ethereum::Pending::<Runtime>::count() - 1;
	let (_, _, receipt) = pallet_ethereum::Pending::<Runtime>::get(index).expect("the receipt is stored");
	let (ReceiptV4::Legacy(data) | ReceiptV4::EIP2930(data) | ReceiptV4::EIP1559(data) | ReceiptV4::EIP7702(data)) =
		receipt;
	Some((exit_reason, data.used_gas.as_u64()))
}

fn own_intents(processor: &Processor) -> Vec<Intent> {
	open_intents()
		.into_iter()
		.filter(|(id, _)| pallet_intent::Pallet::<Runtime>::intent_owner(id) == Some(processor.account.clone()))
		.map(|(_, intent)| intent)
		.collect()
}

#[test]
#[ignore = "needs the gitignored snapshots/revenue/SNAPSHOT scrape of block 18,123,348"]
fn process_should_succeed_as_ethereum_transaction_when_actions_only_convert() {
	run_on_mainnet(|| {
		let processor = processor_for_hollar_interest(convert_everything());
		distribute_interest();

		let outcome = process_as_ethereum_transaction(&processor, HOLLAR, 300_000);

		assert_eq!(
			outcome,
			Some((ExitReason::Succeed(ExitSucceed::Returned), CONVERT_GAS_USED))
		);
		assert_eq!(own_intents(&processor).len(), 1);
	});
}

#[test]
#[ignore = "needs the gitignored snapshots/revenue/SNAPSHOT scrape of block 18,123,348"]
fn process_should_succeed_as_ethereum_transaction_when_gas_limit_covers_erc20_transfer_proof() {
	run_on_mainnet(|| {
		let processor = processor_for_hollar_interest(default_actions());
		distribute_interest();

		let outcome = process_as_ethereum_transaction(&processor, HOLLAR, ERC20_TRANSFER_GAS_LIMIT);

		assert_eq!(
			outcome,
			Some((
				ExitReason::Succeed(ExitSucceed::Returned),
				TRANSFER_AND_CONVERT_GAS_USED
			))
		);
		assert_eq!(balance(HOLLAR, INPUT_DESTINATION), WAITING_INTEREST * 2_000 / 10_000);
	});
}

#[test]
#[ignore = "needs the gitignored snapshots/revenue/SNAPSHOT scrape of block 18,123,348"]
fn process_should_run_out_of_gas_when_gas_limit_is_below_erc20_transfer_proof() {
	run_on_mainnet(|| {
		let processor = processor_for_hollar_interest(default_actions());
		distribute_interest();

		let outcome = process_as_ethereum_transaction(&processor, HOLLAR, 2_000_000);

		assert_eq!(outcome, Some((ExitReason::Error(ExitError::OutOfGas), 2_000_000)));
		assert_eq!(Currencies::free_balance(HOLLAR, &processor.account), WAITING_INTEREST);
	});
}

#[test]
#[ignore = "needs the gitignored snapshots/revenue/SNAPSHOT scrape of block 18,123,348"]
fn scheduled_call_should_collect_and_process_interest_when_no_keeper_runs() {
	run_on_mainnet(|| {
		let processor = processor_for_hollar_interest(convert_everything());
		let mut calls: Vec<RuntimeCall> = HOLLAR_ATOKENS
			.into_iter()
			.map(|atoken| evm_call_as_aave_manager(atoken.into(), DISTRIBUTE_FEES, &[], 300_000))
			.collect();
		calls.push(evm_call_as_aave_manager(
			processor.address,
			PROCESS,
			&[uint(HOLLAR)],
			300_000,
		));
		let when = System::block_number() + 2;
		assert_ok!(Scheduler::schedule(
			RuntimeOrigin::root(),
			when,
			Some((600, 100)),
			0,
			Box::new(RuntimeCall::Utility(pallet_utility::Call::batch { calls })),
		));

		hydradx_run_to_next_block();
		hydradx_run_to_next_block();
		Scheduler::on_initialize(when);

		let own = own_intents(&processor);
		assert_eq!(own.len(), 1);
		let IntentData::Dca(ref dca) = own[0].data else {
			panic!("expected a recurring intent");
		};
		assert_eq!(
			dca.remaining_budget,
			WAITING_INTEREST / INTEREST_TRADES * INTEREST_TRADES
		);
	});
}

const COLLECTOR_CONTROLLER: [u8; 20] = hex!("4Fe896bd708FC32A46Be234d5Ce0Beac59B825F5");
const CONTROLLER_APPROVE: &str = "approve(address,address,address,uint256)";
const ADOT: u32 = 1001;
const USDT: u32 = 10;

fn collector() -> AccountId {
	EVMAccounts::account_id(COLLECTOR.into())
}

/// The Collector lets the processor spend its balance of `asset`, set the way a referendum would.
fn approve_collector_asset(processor: &Processor, asset: u32) {
	call_as_aave_manager(
		COLLECTOR_CONTROLLER.into(),
		CONTROLLER_APPROVE,
		&[
			Token::Address(COLLECTOR.into()),
			Token::Address(asset_address(asset)),
			Token::Address(processor.address),
			uint(u128::MAX),
		],
	);
}

fn pull_from_collector(processor: &Processor, asset: u32) -> CallResult {
	call(
		processor.address,
		bob(),
		PULL,
		&[uint(asset), Token::Address(COLLECTOR.into())],
	)
}

#[test]
#[ignore = "needs the gitignored snapshots/revenue/SNAPSHOT scrape of block 18,123,348"]
fn pull_should_move_collector_atokens_to_processor_when_aave_manager_approved_them() {
	run_on_mainnet(|| {
		let processor = processor_for_hollar_interest(convert_everything());
		approve_collector_asset(&processor, ADOT);

		assert_succeeded(pull_from_collector(&processor, ADOT));

		assert_eq!(Currencies::free_balance(ADOT, &processor.account), COLLECTOR_ADOT);
		assert_eq!(Currencies::free_balance(ADOT, &collector()), 0);
	});
}

#[test]
#[ignore = "needs the gitignored snapshots/revenue/SNAPSHOT scrape of block 18,123,348"]
fn pull_should_move_collector_tokens_to_processor_when_aave_manager_approved_them() {
	run_on_mainnet(|| {
		let processor = processor_for_hollar_interest(convert_everything());
		approve_collector_asset(&processor, USDT);

		assert_succeeded(pull_from_collector(&processor, USDT));

		assert_eq!(Currencies::free_balance(USDT, &processor.account), COLLECTOR_USDT);
		assert_eq!(Currencies::free_balance(USDT, &collector()), 0);
	});
}

#[test]
#[ignore = "needs the gitignored snapshots/revenue/SNAPSHOT scrape of block 18,123,348"]
fn pull_should_fail_when_collector_has_not_approved_processor() {
	run_on_mainnet(|| {
		let processor = processor_for_hollar_interest(convert_everything());

		assert_reverted(pull_from_collector(&processor, ADOT), "nothing to pull");

		assert_eq!(Currencies::free_balance(ADOT, &collector()), COLLECTOR_ADOT);
	});
}

/// Below USDT's minimum balance of 0.01 USDT.
const USDT_DUST: Balance = 100;

/// The liquidation pallet pays its profit to the Collector with a plain transfer and fails with it,
/// so this is the state a liquidation with a small profit meets after a pull.
fn collector_emptied_of_usdt() {
	let processor = processor_for_hollar_interest(convert_everything());
	approve_collector_asset(&processor, USDT);
	assert_succeeded(pull_from_collector(&processor, USDT));
	assert_ok!(Currencies::update_balance(
		RuntimeOrigin::root(),
		ALICE.into(),
		USDT,
		1_000_000
	));
}

#[test]
#[ignore = "needs the gitignored snapshots/revenue/SNAPSHOT scrape of block 18,123,348"]
fn dust_transfer_to_collector_should_fail_when_pull_emptied_it() {
	run_on_mainnet(|| {
		collector_emptied_of_usdt();

		frame_support::assert_noop!(
			Currencies::transfer(RuntimeOrigin::signed(ALICE.into()), collector(), USDT, USDT_DUST),
			orml_tokens::Error::<Runtime>::ExistentialDeposit
		);
	});
}

#[test]
#[ignore = "needs the gitignored snapshots/revenue/SNAPSHOT scrape of block 18,123,348"]
fn dust_transfer_to_collector_should_succeed_when_collector_is_dust_whitelisted() {
	run_on_mainnet(|| {
		collector_emptied_of_usdt();
		assert_ok!(hydradx_runtime::Duster::whitelist_account(
			RuntimeOrigin::root(),
			collector()
		));

		assert_ok!(Currencies::transfer(
			RuntimeOrigin::signed(ALICE.into()),
			collector(),
			USDT,
			USDT_DUST
		));

		assert_eq!(Currencies::free_balance(USDT, &collector()), USDT_DUST);
	});
}
