#![cfg(test)]
#![allow(deprecated)]
use crate::polkadot_test_net::*;

use frame_support::{assert_ok, dispatch::GetDispatchInfo, traits::Contains};
use hydradx_runtime::{EmaOracle, RuntimeCall, RuntimeOrigin, SafeCallFilter};
use hydradx_traits::OraclePeriod;
use pallet_ema_oracle::BIFROST_SOURCE;
use sp_core::{H160, U256};
use sp_runtime::codec::Encode;

use polkadot_xcm::v5::prelude::*;
use xcm_emulator::TestExt;

fn dot_location() -> Location {
	Location::parent()
}

fn dai_location() -> Location {
	Location::new(1, [Parachain(ASSET_HUB_PARA_ID), GeneralIndex(DAI.into())])
}

fn update_bifrost_oracle_call() -> RuntimeCall {
	RuntimeCall::EmaOracle(pallet_ema_oracle::Call::update_bifrost_oracle {
		asset_a: Box::new(dot_location().into_versioned()),
		asset_b: Box::new(dai_location().into_versioned()),
		price: (50, 100),
	})
}

fn balances_transfer_to_bob_call() -> RuntimeCall {
	RuntimeCall::Balances(pallet_balances::Call::transfer_allow_death {
		dest: BOB.into(),
		value: UNITS,
	})
}

/// Registers the oracle source and authorizes Acala's sovereign account (the `Transact` origin) for DOT/DAI.
fn authorize_acala_sovereign_for_bifrost_oracle() {
	assert_ok!(hydradx_runtime::AssetRegistry::set_location(
		DOT,
		hydradx_runtime::AssetLocation(dot_location())
	));
	assert_ok!(hydradx_runtime::AssetRegistry::set_location(
		DAI,
		hydradx_runtime::AssetLocation(dai_location())
	));
	assert_ok!(EmaOracle::register_external_source(
		RuntimeOrigin::root(),
		BIFROST_SOURCE
	));
	assert_ok!(EmaOracle::add_authorized_account(
		RuntimeOrigin::root(),
		BIFROST_SOURCE,
		(DOT, DAI),
		parachain_reserve_account(),
	));
	assert_ok!(EmaOracle::add_oracle(RuntimeOrigin::root(), BIFROST_SOURCE, (DOT, DAI)));
}

fn bifrost_oracle_was_updated() -> bool {
	let pair = if DOT < DAI { (DOT, DAI) } else { (DAI, DOT) };
	EmaOracle::accumulator().contains_key(&(BIFROST_SOURCE, pair))
		|| EmaOracle::oracle((BIFROST_SOURCE, pair, OraclePeriod::LastBlock)).is_some()
}

fn fund_acala_sovereign() {
	Hydra::execute_with(|| {
		assert_ok!(hydradx_runtime::Balances::transfer_allow_death(
			RuntimeOrigin::signed(ALICE.into()),
			parachain_reserve_account(),
			1_000 * UNITS,
		));
	});
}

fn send_transact_from_acala(call: RuntimeCall) {
	Acala::execute_with(|| {
		let hdx_loc = Location::new(1, [Parachain(HYDRA_PARA_ID), GeneralIndex(0)]);

		let message = Xcm(vec![
			WithdrawAsset((hdx_loc.clone(), 900 * UNITS).into()),
			BuyExecution {
				fees: (hdx_loc, 800 * UNITS).into(),
				weight_limit: Unlimited,
			},
			Transact {
				fallback_max_weight: Some(call.get_dispatch_info().call_weight),
				origin_kind: OriginKind::SovereignAccount,
				call: call.encode().into(),
			},
			ExpectTransactStatus(MaybeErrorCode::Success),
			RefundSurplus,
			DepositAsset {
				assets: All.into(),
				beneficiary: AccountId32 {
					id: parachain_reserve_account().into(),
					network: None,
				}
				.into(),
			},
		]);

		assert_ok!(hydradx_runtime::PolkadotXcm::send_xcm(
			Here,
			Location::new(1, [Parachain(HYDRA_PARA_ID)]),
			message
		));
	});
}

#[test]
fn transact_should_dispatch_call_when_call_is_update_bifrost_oracle() {
	// Arrange
	TestNet::reset();
	fund_acala_sovereign();
	Hydra::execute_with(authorize_acala_sovereign_for_bifrost_oracle);

	// Act
	send_transact_from_acala(update_bifrost_oracle_call());

	// Assert
	Hydra::execute_with(|| {
		assert_xcm_message_processing_passed();
		assert!(bifrost_oracle_was_updated());
	});
}

#[test]
fn transact_should_fail_when_call_is_balances_transfer() {
	// Arrange
	TestNet::reset();
	fund_acala_sovereign();
	let bob_balance_before = Hydra::execute_with(|| hydradx_runtime::Balances::free_balance(AccountId::from(BOB)));

	// Act
	send_transact_from_acala(balances_transfer_to_bob_call());

	// Assert
	Hydra::execute_with(|| {
		assert_xcm_message_processing_failed();
		assert_eq!(
			hydradx_runtime::Balances::free_balance(AccountId::from(BOB)),
			bob_balance_before
		);
	});
}

#[test]
fn transact_should_fail_when_whitelisted_call_is_wrapped_in_batch() {
	// Arrange
	TestNet::reset();
	fund_acala_sovereign();
	Hydra::execute_with(authorize_acala_sovereign_for_bifrost_oracle);

	let call = RuntimeCall::Utility(pallet_utility::Call::batch_all {
		calls: vec![update_bifrost_oracle_call()],
	});

	// Act
	send_transact_from_acala(call);

	// Assert
	Hydra::execute_with(|| {
		assert_xcm_message_processing_failed();
		assert!(!bifrost_oracle_was_updated());
	});
}

#[test]
fn safe_call_filter_should_allow_call_when_call_is_external_oracle_update() {
	assert!(SafeCallFilter::contains(&update_bifrost_oracle_call()));
	assert!(SafeCallFilter::contains(&RuntimeCall::EmaOracle(
		pallet_ema_oracle::Call::set_external_oracle {
			source: BIFROST_SOURCE,
			asset_a: Box::new(dot_location().into_versioned()),
			asset_b: Box::new(dai_location().into_versioned()),
			price: (1, 1),
		}
	)));
	assert!(SafeCallFilter::contains(&RuntimeCall::EmaOracle(
		pallet_ema_oracle::Call::set_external_oracle_by_ids {
			source: BIFROST_SOURCE,
			asset_a: DOT,
			asset_b: DAI,
			price: (1, 1),
		}
	)));
}

#[test]
fn safe_call_filter_should_reject_call_when_call_is_not_external_oracle_update() {
	let rejected = [
		balances_transfer_to_bob_call(),
		RuntimeCall::Currencies(pallet_currencies::Call::transfer {
			dest: BOB.into(),
			currency_id: DAI,
			amount: UNITS,
		}),
		RuntimeCall::Omnipool(pallet_omnipool::Call::sell {
			asset_in: HDX,
			asset_out: DAI,
			amount: UNITS,
			min_buy_amount: 0,
		}),
		RuntimeCall::EVM(pallet_evm::Call::call {
			source: H160::zero(),
			target: H160::zero(),
			input: vec![],
			value: U256::zero(),
			gas_limit: 1_000_000,
			max_fee_per_gas: U256::zero(),
			max_priority_fee_per_gas: None,
			nonce: None,
			access_list: vec![],
			authorization_list: vec![],
		}),
		RuntimeCall::Utility(pallet_utility::Call::batch {
			calls: vec![update_bifrost_oracle_call()],
		}),
		RuntimeCall::Utility(pallet_utility::Call::as_derivative {
			index: 0,
			call: Box::new(update_bifrost_oracle_call()),
		}),
		RuntimeCall::Dispatcher(pallet_dispatcher::Call::dispatch_with_extra_gas {
			call: Box::new(update_bifrost_oracle_call()),
			extra_gas: 0,
		}),
		RuntimeCall::Proxy(pallet_proxy::Call::proxy {
			real: BOB.into(),
			force_proxy_type: None,
			call: Box::new(update_bifrost_oracle_call()),
		}),
		RuntimeCall::PolkadotXcm(pallet_xcm::Call::execute {
			message: Box::new(polkadot_xcm::VersionedXcm::from(Xcm::<RuntimeCall>(vec![]))),
			max_weight: frame_support::weights::Weight::zero(),
		}),
	];

	for call in rejected {
		assert!(!SafeCallFilter::contains(&call), "call must be rejected: {call:?}");
	}
}
