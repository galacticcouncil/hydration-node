#![cfg(test)]
use crate::polkadot_test_net::*;

use frame_support::assert_ok;

use crate::assert_operation_stack;
use orml_traits::MultiCurrency;
use pallet_broadcast::types::ExecutionType;
use polkadot_xcm::v5::prelude::*;
use xcm_builder::DescribeAllTerminal;
use xcm_builder::DescribeFamily;
use xcm_builder::HashedDescription;
use xcm_emulator::ConvertLocation;
use xcm_emulator::TestExt;

fn dai_location() -> Location {
	Location::new(
		1,
		[
			cumulus_primitives_core::Junction::Parachain(ASSET_HUB_PARA_ID),
			cumulus_primitives_core::Junction::GeneralIndex(DAI.into()),
		],
	)
}

fn register_dai_location() {
	assert_ok!(hydradx_runtime::AssetRegistry::set_location(
		DAI,
		hydradx_runtime::AssetLocation(dai_location())
	));
}

/// Swaps HDX for DAI on Hydra from the origin's account and deposits everything back to `beneficiary`.
fn exchange_hdx_for_dai_message(beneficiary: AccountId) -> Xcm<()> {
	let hdx_loc = Location::new(
		1,
		[
			cumulus_primitives_core::Junction::Parachain(HYDRA_PARA_ID),
			cumulus_primitives_core::Junction::GeneralIndex(0),
		],
	);
	Xcm(vec![
		WithdrawAsset((hdx_loc.clone(), 900 * UNITS).into()),
		BuyExecution {
			fees: (hdx_loc.clone(), 800 * UNITS).into(),
			weight_limit: Unlimited,
		},
		ExchangeAsset {
			give: Definite((hdx_loc, UNITS).into()),
			want: (dai_location(), 1u128).into(),
			maximal: true,
		},
		RefundSurplus,
		DepositAsset {
			assets: All.into(),
			beneficiary: cumulus_primitives_core::Junction::AccountId32 {
				id: beneficiary.into(),
				network: None,
			}
			.into(),
		},
	])
}

#[test]
fn global_account_derivation_should_work_when_with_other_chain_remote_account() {
	// Arrange
	TestNet::reset();

	let xcm_interior_at_acala = [cumulus_primitives_core::Junction::AccountId32 {
		network: None,
		id: evm_account().into(),
	}];

	let xcm_origin_at_hydra = Location {
		parents: 1,
		interior: [
			cumulus_primitives_core::Junction::Parachain(ACALA_PARA_ID),
			cumulus_primitives_core::Junction::AccountId32 {
				network: None,
				id: evm_account().into(),
			},
		]
		.into(),
	};

	let acala_account_id_at_hydra: AccountId =
		HashedDescription::<AccountId, DescribeFamily<DescribeAllTerminal>>::convert_location(&xcm_origin_at_hydra)
			.unwrap();

	Hydra::execute_with(|| {
		init_omnipool();
		clear_ema_oracle_accumulator_for_xcm_tests();
		register_dai_location();

		assert_ok!(hydradx_runtime::Balances::transfer_allow_death(
			hydradx_runtime::RuntimeOrigin::signed(ALICE.into()),
			acala_account_id_at_hydra.clone(),
			1_000 * UNITS,
		));

		assert_eq!(
			hydradx_runtime::Currencies::free_balance(DAI, &AccountId::from(acala_account_id_at_hydra.clone())),
			0
		);
	});

	// Act
	Acala::execute_with(|| {
		let message = exchange_hdx_for_dai_message(acala_account_id_at_hydra.clone());

		let dest_hydradx = Location::new(1, [cumulus_primitives_core::Junction::Parachain(HYDRA_PARA_ID)]);

		assert_ok!(hydradx_runtime::PolkadotXcm::send_xcm(
			xcm_interior_at_acala,
			dest_hydradx,
			message
		));
	});

	// Assert
	Hydra::execute_with(|| {
		assert_xcm_message_processing_passed();
		let account = AccountId::from(acala_account_id_at_hydra);

		let dai_balance = hydradx_runtime::Currencies::free_balance(DAI, &account);
		assert!(
			dai_balance > 0,
			"ExchangeAsset failed as the user did not receive any DAI"
		);

		let last_swapped_events: Vec<pallet_broadcast::Event<hydradx_runtime::Runtime>> = get_last_swapped_events();
		let last_two_swapped_events = &last_swapped_events[last_swapped_events.len() - 2..];

		let event1 = &last_two_swapped_events[0];
		assert_operation_stack!(
			event1,
			[
				ExecutionType::Xcm(_, 0),
				ExecutionType::XcmExchange(1),
				ExecutionType::Router(2),
				ExecutionType::Omnipool(3)
			]
		);

		let event2 = &last_two_swapped_events[0];
		assert_operation_stack!(
			event2,
			[
				ExecutionType::Xcm(_, 0),
				ExecutionType::XcmExchange(1),
				ExecutionType::Router(2),
				ExecutionType::Omnipool(3)
			]
		);
	});
}

#[test]
fn xcm_call_should_populate_unified_event_call_context() {
	// Arrange
	TestNet::reset();

	let xcm_interior_at_acala = [cumulus_primitives_core::Junction::AccountId32 {
		network: None,
		id: evm_account().into(),
	}];

	let xcm_origin_at_hydra = Location {
		parents: 1,
		interior: [
			cumulus_primitives_core::Junction::Parachain(ACALA_PARA_ID),
			cumulus_primitives_core::Junction::AccountId32 {
				network: None,
				id: evm_account().into(),
			},
		]
		.into(),
	};

	let acala_account_id_at_hydra: AccountId =
		HashedDescription::<AccountId, DescribeFamily<DescribeAllTerminal>>::convert_location(&xcm_origin_at_hydra)
			.unwrap();

	Hydra::execute_with(|| {
		init_omnipool();
		clear_ema_oracle_accumulator_for_xcm_tests();
		register_dai_location();

		assert_ok!(hydradx_runtime::Balances::transfer_allow_death(
			hydradx_runtime::RuntimeOrigin::signed(ALICE.into()),
			acala_account_id_at_hydra.clone(),
			1_000 * UNITS,
		));

		assert_eq!(
			hydradx_runtime::Currencies::free_balance(DAI, &AccountId::from(acala_account_id_at_hydra.clone())),
			0
		);
	});

	// Act
	Acala::execute_with(|| {
		let message = exchange_hdx_for_dai_message(acala_account_id_at_hydra.clone());

		let dest_hydradx = Location::new(1, [cumulus_primitives_core::Junction::Parachain(HYDRA_PARA_ID)]);

		assert_ok!(hydradx_runtime::PolkadotXcm::send_xcm(
			xcm_interior_at_acala,
			dest_hydradx,
			message
		));
	});

	// Assert
	Hydra::execute_with(|| {
		assert_xcm_message_processing_passed();

		let last_swapped_events: Vec<pallet_broadcast::Event<hydradx_runtime::Runtime>> = get_last_swapped_events();
		let last_two_swapped_events = &last_swapped_events[last_swapped_events.len() - 2..];

		let event1 = &last_two_swapped_events[0];
		assert_operation_stack!(
			event1,
			[
				ExecutionType::Xcm(_, 0),
				ExecutionType::XcmExchange(1),
				ExecutionType::Router(2),
				ExecutionType::Omnipool(3)
			]
		);

		let event2 = &last_two_swapped_events[0];
		assert_operation_stack!(
			event2,
			[
				ExecutionType::Xcm(_, 0),
				ExecutionType::XcmExchange(1),
				ExecutionType::Router(2),
				ExecutionType::Omnipool(3)
			]
		);

		let unified_event_context = pallet_broadcast::Pallet::<hydradx_runtime::Runtime>::get_context();
		assert!(unified_event_context.is_empty());
	});
}

#[test]
fn unified_event_context_should_be_cleared_when_error_happens_in_xcm_prepare() {
	// Arrange
	TestNet::reset();

	let xcm_interior_at_acala = [cumulus_primitives_core::Junction::AccountId32 {
		network: None,
		id: evm_account().into(),
	}];

	let xcm_origin_at_hydra = Location {
		parents: 1,
		interior: [
			cumulus_primitives_core::Junction::Parachain(ACALA_PARA_ID),
			cumulus_primitives_core::Junction::AccountId32 {
				network: None,
				id: evm_account().into(),
			},
		]
		.into(),
	};

	let acala_account_id_at_hydra: AccountId =
		HashedDescription::<AccountId, DescribeFamily<DescribeAllTerminal>>::convert_location(&xcm_origin_at_hydra)
			.unwrap();

	Hydra::execute_with(|| {
		init_omnipool();

		assert_ok!(hydradx_runtime::Balances::transfer_allow_death(
			hydradx_runtime::RuntimeOrigin::signed(ALICE.into()),
			acala_account_id_at_hydra.clone(),
			1_000 * UNITS,
		));

		assert_eq!(
			hydradx_runtime::Currencies::free_balance(DAI, &AccountId::from(acala_account_id_at_hydra.clone())),
			0
		);
	});

	// Act
	Acala::execute_with(|| {
		let message = Xcm(vec![Transact {
			fallback_max_weight: None,
			origin_kind: OriginKind::SovereignAccount,
			call: vec![0xff].into(),
		}]);

		let dest_hydradx = Location::new(1, [cumulus_primitives_core::Junction::Parachain(HYDRA_PARA_ID)]);

		assert_ok!(hydradx_runtime::PolkadotXcm::send_xcm(
			xcm_interior_at_acala,
			dest_hydradx,
			message
		));
	});

	// Assert
	Hydra::execute_with(|| {
		let context = pallet_broadcast::Pallet::<hydradx_runtime::Runtime>::get_context();
		assert!(context.is_empty())
	});
}

#[test]
fn initiate_teleport_should_fail_as_disabled() {
	// Arrange
	TestNet::reset();

	let xcm_interior_at_acala = [cumulus_primitives_core::Junction::AccountId32 {
		network: None,
		id: evm_account().into(),
	}];

	let xcm_origin_at_hydra = Location {
		parents: 1,
		interior: [
			cumulus_primitives_core::Junction::Parachain(ACALA_PARA_ID),
			cumulus_primitives_core::Junction::AccountId32 {
				network: None,
				id: evm_account().into(),
			},
		]
		.into(),
	};

	let acala_account_id_at_hydra: AccountId =
		HashedDescription::<AccountId, DescribeFamily<DescribeAllTerminal>>::convert_location(&xcm_origin_at_hydra)
			.unwrap();

	Hydra::execute_with(|| {
		init_omnipool();

		assert_ok!(hydradx_runtime::Balances::transfer_allow_death(
			hydradx_runtime::RuntimeOrigin::signed(ALICE.into()),
			acala_account_id_at_hydra.clone(),
			1_000 * UNITS,
		));

		assert_eq!(
			hydradx_runtime::Currencies::free_balance(DAI, &AccountId::from(acala_account_id_at_hydra.clone())),
			0
		);
	});

	// Act
	Acala::execute_with(|| {
		let hdx_loc = Location::new(
			1,
			[
				cumulus_primitives_core::Junction::Parachain(HYDRA_PARA_ID),
				cumulus_primitives_core::Junction::GeneralIndex(0),
			],
		);
		let asset_to_withdraw: Asset = Asset {
			id: cumulus_primitives_core::AssetId(hdx_loc.clone()),
			fun: Fungible(900 * UNITS),
		};
		let asset_for_buy_execution: Asset = Asset {
			id: cumulus_primitives_core::AssetId(hdx_loc),
			fun: Fungible(800 * UNITS),
		};

		let message = Xcm(vec![
			WithdrawAsset(asset_to_withdraw.clone().into()),
			BuyExecution {
				fees: asset_for_buy_execution,
				weight_limit: Unlimited,
			},
			InitiateTeleport {
				assets: asset_to_withdraw.into(),
				dest: Location::here(),
				xcm: Xcm::new(),
			},
		]);

		let dest_hydradx = Location::new(1, [cumulus_primitives_core::Junction::Parachain(HYDRA_PARA_ID)]);

		assert_ok!(hydradx_runtime::PolkadotXcm::send_xcm(
			xcm_interior_at_acala,
			dest_hydradx,
			message
		));

		assert!(!matches!(
			last_hydra_events(10).first(),
			Some(hydradx_runtime::RuntimeEvent::XcmpQueue(
				cumulus_pallet_xcmp_queue::Event::XcmpMessageSent { .. }
			))
		));
	});
}
