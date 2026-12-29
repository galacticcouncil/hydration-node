#![cfg(test)]

use crate::evm::init_omnipool_with_oracle_for_block_10;
use crate::polkadot_test_net::*;
use frame_support::dispatch::{DispatchInfo, PostDispatchInfo};
use frame_support::{assert_noop, assert_ok, weights::Weight};
use hydradx_runtime::evm::precompiles::DISPATCH_ADDR;
use hydradx_runtime::{
	Currencies, Duster, EVMAccounts, FeeProcessor, MultiTransactionPayment, Omnipool, Parameters, Referrals, Runtime,
	RuntimeCall, RuntimeEvent, RuntimeOrigin, System, Treasury, EVM,
};
use hydradx_traits::evm::InspectEvmAccounts;
use orml_traits::MultiCurrency;
use pallet_broadcast::types::{Destination, Fee};
use pallet_evm::FeeCalculator;
use pallet_parameters::FeeStream;
use pallet_transaction_payment::ChargeTransactionPayment;
use pretty_assertions::assert_eq;
use sp_core::{Encode, U256};
use sp_runtime::traits::{DispatchTransaction, TransactionExtension};
use sp_runtime::DispatchError::BadOrigin;
use xcm_emulator::TestExt;

const RECEIVER: [u8; 32] = [0x77; 32];
/// At least 1 HDX, so an account without any HDX can take it.
const FEE: Balance = 1_639_367_865_406;
/// Under 1 HDX, which an account without any HDX cannot take.
const SMALL_FEE: Balance = 109_720_283_161;
const EVM_FEE: Balance = 1_051_470_182_208;

fn receiver() -> AccountId {
	RECEIVER.into()
}

fn set_fee_receiver(stream: FeeStream) {
	assert_ok!(Currencies::update_balance(
		RuntimeOrigin::root(),
		receiver(),
		HDX,
		UNITS as i128
	));
	assert_ok!(Parameters::set_fee_receiver(
		RuntimeOrigin::root(),
		stream,
		Some(receiver())
	));
}

fn set_transaction_fee_receiver() {
	set_fee_receiver(FeeStream::Transaction);
}

fn pay_transaction_fee(call_weight: Weight) {
	let call = RuntimeCall::System(frame_system::Call::remark { remark: vec![] });
	let info = DispatchInfo {
		call_weight,
		..Default::default()
	};
	let len = 10;
	let (pre, _) = ChargeTransactionPayment::<Runtime>::from(0)
		.validate_and_prepare(Some(AccountId::from(ALICE)).into(), &call, &info, len, 0)
		.expect("ALICE can pay the fee");
	assert_ok!(ChargeTransactionPayment::<Runtime>::post_dispatch(
		pre,
		&info,
		&mut PostDispatchInfo::default(),
		len,
		&Ok(())
	));
}

fn large_call() -> Weight {
	Weight::from_parts(10_000_000_000, 0)
}

fn hdx(who: &AccountId) -> Balance {
	Currencies::free_balance(HDX, who)
}

#[test]
fn transaction_fee_should_go_to_treasury_when_no_receiver_is_set() {
	TestNet::reset();
	Hydra::execute_with(|| {
		let treasury = hdx(&Treasury::account_id());

		pay_transaction_fee(large_call());

		assert_eq!(hdx(&Treasury::account_id()) - treasury, FEE);
	});
}

#[test]
fn transaction_fee_should_go_to_receiver_when_receiver_is_set() {
	TestNet::reset();
	Hydra::execute_with(|| {
		set_transaction_fee_receiver();
		let treasury = hdx(&Treasury::account_id());

		pay_transaction_fee(large_call());

		assert_eq!(hdx(&receiver()) - UNITS, FEE);
		assert_eq!(hdx(&Treasury::account_id()), treasury);
	});
}

#[test]
fn transaction_fee_should_go_to_treasury_when_receiver_cannot_take_it() {
	TestNet::reset();
	Hydra::execute_with(|| {
		set_transaction_fee_receiver();
		assert_ok!(Currencies::transfer(
			RuntimeOrigin::signed(receiver()),
			BOB.into(),
			HDX,
			UNITS
		));
		let treasury = hdx(&Treasury::account_id());

		pay_transaction_fee(Weight::zero());

		assert_eq!(hdx(&receiver()), 0);
		assert_eq!(hdx(&Treasury::account_id()) - treasury, SMALL_FEE);
	});
}

#[test]
fn evm_fee_should_go_to_receiver_when_receiver_is_set() {
	TestNet::reset();
	Hydra::execute_with(|| {
		let alice: AccountId = ALICE.into();
		assert_ok!(EVMAccounts::bind_evm_address(RuntimeOrigin::signed(alice.clone())));
		init_omnipool_with_oracle_for_block_10();
		assert_ok!(Currencies::update_balance(
			RuntimeOrigin::root(),
			alice.clone(),
			WETH,
			(10_000_000 * UNITS) as i128,
		));
		assert_ok!(MultiTransactionPayment::set_currency(
			RuntimeOrigin::signed(alice.clone()),
			WETH
		));
		set_transaction_fee_receiver();
		let treasury = Currencies::free_balance(WETH, &Treasury::account_id());
		let (gas_price, _) = hydradx_runtime::DynamicEvmFee::min_gas_price();

		assert_ok!(EVM::call(
			RuntimeOrigin::signed(alice.clone()),
			EVMAccounts::evm_address(&alice),
			DISPATCH_ADDR,
			RuntimeCall::System(frame_system::Call::remark { remark: vec![] }).encode(),
			U256::zero(),
			1_000_000,
			gas_price * 10,
			None,
			Some(U256::zero()),
			[].into(),
			vec![],
		));

		// Below WETH's minimum balance: setting the receiver whitelisted it against dusting.
		assert_eq!(Currencies::free_balance(WETH, &receiver()), EVM_FEE);
		assert_eq!(Currencies::free_balance(WETH, &Treasury::account_id()), treasury);
	});
}

#[test]
fn set_fee_receiver_should_store_receiver_when_origin_is_general_admin() {
	TestNet::reset();
	Hydra::execute_with(|| {
		assert_ok!(Currencies::update_balance(
			RuntimeOrigin::root(),
			receiver(),
			HDX,
			UNITS as i128
		));

		assert_ok!(Parameters::set_fee_receiver(
			hydradx_runtime::governance::origins::Origin::GeneralAdmin.into(),
			FeeStream::Transaction,
			Some(receiver())
		));

		assert_eq!(Parameters::fee_receiver(FeeStream::Transaction), Some(receiver()));
	});
}

#[test]
fn set_fee_receiver_should_fail_when_origin_is_signed_account() {
	TestNet::reset();
	Hydra::execute_with(|| {
		assert_noop!(
			Parameters::set_fee_receiver(
				RuntimeOrigin::signed(ALICE.into()),
				FeeStream::Transaction,
				Some(receiver())
			),
			BadOrigin
		);
	});
}

const PROTOCOL_FEE: Balance = 11_297_956_354;
/// Under the hub asset's minimum balance of 1,000.
const SMALL_PROTOCOL_FEE: Balance = 565;
const ASSET_FEE_SHARE: Balance = 627_338_536_462_888_539;

fn sell_dot_for_dai(amount: Balance) {
	assert_ok!(Currencies::update_balance(
		RuntimeOrigin::root(),
		ALICE.into(),
		DOT,
		amount as i128
	));
	assert_ok!(Omnipool::sell(RuntimeOrigin::signed(ALICE.into()), DOT, DAI, amount, 0));
}

fn hub_reserve(asset: AssetId) -> Balance {
	Omnipool::load_asset_state(asset).unwrap().hub_reserve
}

/// Hub asset the Omnipool account holds beyond what its subpools account for.
fn unaccounted_hub_asset() -> Balance {
	let reserves: Balance = pallet_omnipool::Assets::<Runtime>::iter_keys().map(hub_reserve).sum();
	Currencies::free_balance(LRNA, &Omnipool::protocol_account()) - reserves
}

fn fees_of_last_trade(asset: AssetId) -> Vec<Fee<AccountId>> {
	System::events()
		.into_iter()
		.filter_map(|record| match record.event {
			RuntimeEvent::Broadcast(pallet_broadcast::Event::Swapped3 { fees, .. }) => Some(fees),
			_ => None,
		})
		.flatten()
		.filter(|fee| fee.asset == asset)
		.collect()
}

#[test]
fn omnipool_protocol_fee_should_go_to_hdx_subpool_when_no_receiver_is_set() {
	TestNet::reset();
	Hydra::execute_with(|| {
		init_omnipool_with_oracle_for_block_10();
		let hdx_hub_reserve = hub_reserve(HDX);
		let unaccounted = unaccounted_hub_asset();

		sell_dot_for_dai(UNITS);

		assert_eq!(hub_reserve(HDX) - hdx_hub_reserve, PROTOCOL_FEE);
		assert_eq!(Currencies::free_balance(LRNA, &receiver()), 0);
		assert_eq!(unaccounted_hub_asset(), unaccounted);
	});
}

#[test]
fn omnipool_protocol_fee_should_go_to_receiver_when_receiver_is_set() {
	TestNet::reset();
	Hydra::execute_with(|| {
		init_omnipool_with_oracle_for_block_10();
		set_fee_receiver(FeeStream::OmnipoolProtocol);
		let hdx_hub_reserve = hub_reserve(HDX);
		let unaccounted = unaccounted_hub_asset();
		System::reset_events();

		sell_dot_for_dai(UNITS);

		assert_eq!(Currencies::free_balance(LRNA, &receiver()), PROTOCOL_FEE);
		assert_eq!(hub_reserve(HDX), hdx_hub_reserve);
		assert_eq!(unaccounted_hub_asset(), unaccounted);
		assert_eq!(
			fees_of_last_trade(LRNA),
			vec![Fee::new(LRNA, PROTOCOL_FEE, Destination::Account(receiver()))]
		);
	});
}

#[test]
fn omnipool_protocol_fee_should_go_to_hdx_subpool_when_receiver_cannot_take_it() {
	TestNet::reset();
	Hydra::execute_with(|| {
		init_omnipool_with_oracle_for_block_10();
		set_fee_receiver(FeeStream::OmnipoolProtocol);
		// Without the whitelist entry the receiver cannot take a fee below the hub asset's minimum balance.
		assert_ok!(Duster::remove_from_whitelist(RuntimeOrigin::root(), receiver()));
		let hdx_hub_reserve = hub_reserve(HDX);
		let unaccounted = unaccounted_hub_asset();
		System::reset_events();

		sell_dot_for_dai(50_000);

		assert_eq!(Currencies::free_balance(LRNA, &receiver()), 0);
		assert_eq!(hub_reserve(HDX) - hdx_hub_reserve, SMALL_PROTOCOL_FEE);
		assert_eq!(unaccounted_hub_asset(), unaccounted);
		assert_eq!(
			fees_of_last_trade(LRNA),
			vec![Fee::new(
				LRNA,
				SMALL_PROTOCOL_FEE,
				Destination::Account(Omnipool::protocol_account())
			)]
		);
	});
}

#[test]
fn omnipool_asset_fee_should_go_to_fee_processor_when_no_receiver_is_set() {
	TestNet::reset();
	Hydra::execute_with(|| {
		init_omnipool_with_oracle_for_block_10();
		System::reset_events();

		sell_dot_for_dai(UNITS);

		assert_eq!(Currencies::free_balance(DAI, &receiver()), 0);
		assert!(pallet_fee_processor::PendingConversions::<Runtime>::contains_key(DAI));
		assert!(fees_of_last_trade(DAI)
			.iter()
			.any(|fee| fee.destination == Destination::Account(FeeProcessor::pot_account_id())));
	});
}

#[test]
fn omnipool_asset_fee_should_go_to_receiver_when_receiver_is_set() {
	TestNet::reset();
	Hydra::execute_with(|| {
		init_omnipool_with_oracle_for_block_10();
		set_fee_receiver(FeeStream::OmnipoolAsset);
		let pot = Currencies::free_balance(DAI, &FeeProcessor::pot_account_id());
		let referrals = Currencies::free_balance(DAI, &Referrals::pot_account_id());
		// Left by the trades that set up the oracle.
		pallet_fee_processor::PendingConversions::<Runtime>::remove(DAI);
		System::reset_events();

		sell_dot_for_dai(UNITS);

		assert_eq!(Currencies::free_balance(DAI, &receiver()), ASSET_FEE_SHARE);
		assert_eq!(Currencies::free_balance(DAI, &FeeProcessor::pot_account_id()), pot);
		assert_eq!(Currencies::free_balance(DAI, &Referrals::pot_account_id()), referrals);
		assert!(!pallet_fee_processor::PendingConversions::<Runtime>::contains_key(DAI));
		assert_eq!(
			fees_of_last_trade(DAI)
				.into_iter()
				.filter(|fee| fee.destination != Destination::Account(Omnipool::protocol_account()))
				.collect::<Vec<_>>(),
			vec![Fee::new(DAI, ASSET_FEE_SHARE, Destination::Account(receiver()))]
		);
		System::assert_has_event(
			pallet_fee_processor::Event::FeeReceived {
				asset: DAI,
				amount: ASSET_FEE_SHARE,
				trader: Some(ALICE.into()),
			}
			.into(),
		);
	});
}

#[test]
fn set_fee_receiver_should_whitelist_receiver_against_dusting() {
	TestNet::reset();
	Hydra::execute_with(|| {
		set_fee_receiver(FeeStream::OmnipoolAsset);

		assert!(pallet_duster::AccountWhitelist::<Runtime>::contains_key(receiver()));
	});
}

#[test]
fn set_fee_receiver_should_fail_when_receiver_holds_no_hdx() {
	TestNet::reset();
	Hydra::execute_with(|| {
		assert_noop!(
			Parameters::set_fee_receiver(RuntimeOrigin::root(), FeeStream::OmnipoolAsset, Some(receiver())),
			pallet_parameters::Error::<Runtime>::FeeReceiverNotFunded
		);
	});
}
