// This file is part of https://github.com/galacticcouncil/*
//
//                $$$$$$$      Licensed under the Apache License, Version 2.0 (the "License")
//             $$$$$$$$$$$$$        you may only use this file in compliance with the License
//          $$$$$$$$$$$$$$$$$$$
//                      $$$$$$$$$       Copyright (C) 2021-2025  Intergalactic, Limited (GIB)
//         $$$$$$$$$$$   $$$$$$$$$$                       SPDX-License-Identifier: Apache-2.0
//      $$$$$$$$$$$$$$$$$$$$$$$$$$
//   $$$$$$$$$$$$$$$$$$$$$$$        $                      Built with <3 for decentralisation
//  $$$$$$$$$$$$$$$$$$$        $$$$$$$
//  $$$$$$$         $$$$$$$$$$$$$$$$$$      Unless required by applicable law or agreed to in
//   $       $$$$$$$$$$$$$$$$$$$$$$$       writing, software distributed under the License is
//      $$$$$$$$$$$$$$$$$$$$$$$$$$        distributed on an "AS IS" BASIS, WITHOUT WARRANTIES
//      $$$$$$$$$   $$$$$$$$$$$         OR CONDITIONS OF ANY KIND, either express or implied.
//        $$$$$$$$
//          $$$$$$$$$$$$$$$$$$            See the License for the specific language governing
//             $$$$$$$$$$$$$                   permissions and limitations under the License.
//                $$$$$$$
//                                                                 $$
//  $$$$$   $$$$$                    $$                       $
//   $$$     $$$  $$$     $$   $$$$$ $$  $$$ $$$$  $$$$$$$  $$$$  $$$    $$$$$$   $$ $$$$$$
//   $$$     $$$   $$$   $$  $$$    $$$   $$$  $  $$     $$  $$    $$  $$     $$   $$$   $$$
//   $$$$$$$$$$$    $$  $$   $$$     $$   $$        $$$$$$$  $$    $$  $$     $$$  $$     $$
//   $$$     $$$     $$$$    $$$     $$   $$     $$$     $$  $$    $$   $$     $$  $$     $$
//  $$$$$   $$$$$     $$      $$$$$$$$ $ $$$      $$$$$$$$   $$$  $$$$   $$$$$$$  $$$$   $$$$
//                  $$$

use crate::mock::*;
use crate::{AaveGasLimits, Error, Event, FeeStream, IsTestnet, Pallet as Parameters, RelayParentOffsetOverride};
use frame_support::{assert_noop, assert_ok};
use sp_runtime::DispatchError::BadOrigin;

const LIMITS: AaveGasLimits = AaveGasLimits {
	trade: 600_000,
	view: 200_000,
	reserves_list: 2_000_000,
};

#[test]
fn is_testnet_false_by_default() {
	ExtBuilder.build().execute_with(|| {
		assert!(!Parameters::<Test>::is_testnet());
	});
}

#[test]
fn is_testnet_true_when_set() {
	ExtBuilder.build().execute_with(|| {
		IsTestnet::<Test>::put(true);
		assert!(Parameters::<Test>::is_testnet());
	});
}

#[test]
fn relay_parent_offset_override_false_by_default() {
	ExtBuilder.build().execute_with(|| {
		assert!(!Parameters::<Test>::relay_parent_offset_override());
	});
}

#[test]
fn relay_parent_offset_override_true_when_set() {
	ExtBuilder.build().execute_with(|| {
		RelayParentOffsetOverride::<Test>::put(true);
		assert!(Parameters::<Test>::relay_parent_offset_override());
	});
}

#[test]
fn aave_gas_limits_should_be_none_by_default() {
	ExtBuilder.build().execute_with(|| {
		assert_eq!(Parameters::<Test>::aave_gas_limits(), None);
	});
}

#[test]
fn set_aave_gas_limits_should_store_limits_when_origin_is_authority() {
	ExtBuilder.build().execute_with(|| {
		assert_ok!(Parameters::<Test>::set_aave_gas_limits(
			RuntimeOrigin::root(),
			Some(LIMITS)
		));

		assert_eq!(Parameters::<Test>::aave_gas_limits(), Some(LIMITS));
	});
}

#[test]
fn set_aave_gas_limits_should_clear_limits_when_none_is_given() {
	ExtBuilder.build().execute_with(|| {
		assert_ok!(Parameters::<Test>::set_aave_gas_limits(
			RuntimeOrigin::root(),
			Some(LIMITS)
		));

		assert_ok!(Parameters::<Test>::set_aave_gas_limits(RuntimeOrigin::root(), None));

		assert_eq!(Parameters::<Test>::aave_gas_limits(), None);
	});
}

#[test]
fn set_aave_gas_limits_should_fail_when_origin_is_not_authority() {
	ExtBuilder.build().execute_with(|| {
		assert_noop!(
			Parameters::<Test>::set_aave_gas_limits(RuntimeOrigin::signed(ALICE), Some(LIMITS)),
			BadOrigin
		);

		assert_eq!(Parameters::<Test>::aave_gas_limits(), None);
	});
}

#[test]
fn suspend_xcm_send_should_set_flag_when_origin_is_authority() {
	ExtBuilder.build().execute_with(|| {
		assert_ok!(Parameters::<Test>::suspend_xcm_send(RuntimeOrigin::root()));

		assert!(Parameters::<Test>::xcm_send_suspended());
		System::assert_last_event(Event::XcmSendSuspended.into());
	});
}

#[test]
fn suspend_xcm_send_should_fail_when_already_suspended() {
	ExtBuilder.build().execute_with(|| {
		assert_ok!(Parameters::<Test>::suspend_xcm_send(RuntimeOrigin::root()));

		assert_noop!(
			Parameters::<Test>::suspend_xcm_send(RuntimeOrigin::root()),
			Error::<Test>::AlreadySuspended
		);
	});
}

#[test]
fn suspend_xcm_send_should_fail_when_origin_is_not_authority() {
	ExtBuilder.build().execute_with(|| {
		assert_noop!(
			Parameters::<Test>::suspend_xcm_send(RuntimeOrigin::signed(ALICE)),
			BadOrigin
		);
	});
}

#[test]
fn resume_xcm_send_should_clear_flag_when_suspended() {
	ExtBuilder.build().execute_with(|| {
		assert_ok!(Parameters::<Test>::suspend_xcm_send(RuntimeOrigin::root()));

		assert_ok!(Parameters::<Test>::resume_xcm_send(RuntimeOrigin::root()));

		assert!(!Parameters::<Test>::xcm_send_suspended());
		System::assert_last_event(Event::XcmSendResumed.into());
	});
}

#[test]
fn resume_xcm_send_should_fail_when_not_suspended() {
	ExtBuilder.build().execute_with(|| {
		assert_noop!(
			Parameters::<Test>::resume_xcm_send(RuntimeOrigin::root()),
			Error::<Test>::AlreadyResumed
		);
	});
}

#[test]
fn resume_xcm_send_should_fail_when_origin_is_not_authority() {
	ExtBuilder.build().execute_with(|| {
		assert_ok!(Parameters::<Test>::suspend_xcm_send(RuntimeOrigin::root()));

		assert_noop!(
			Parameters::<Test>::resume_xcm_send(RuntimeOrigin::signed(ALICE)),
			BadOrigin
		);
	});
}

#[test]
fn suspend_xcm_execution_should_set_flag_when_origin_is_authority() {
	ExtBuilder.build().execute_with(|| {
		assert_ok!(Parameters::<Test>::suspend_xcm_execution(RuntimeOrigin::root()));

		assert!(Parameters::<Test>::xcm_execution_suspended());
		System::assert_last_event(Event::XcmExecutionSuspended.into());
	});
}

#[test]
fn suspend_xcm_execution_should_fail_when_already_suspended() {
	ExtBuilder.build().execute_with(|| {
		assert_ok!(Parameters::<Test>::suspend_xcm_execution(RuntimeOrigin::root()));

		assert_noop!(
			Parameters::<Test>::suspend_xcm_execution(RuntimeOrigin::root()),
			Error::<Test>::AlreadySuspended
		);
	});
}

#[test]
fn suspend_xcm_execution_should_fail_when_origin_is_not_authority() {
	ExtBuilder.build().execute_with(|| {
		assert_noop!(
			Parameters::<Test>::suspend_xcm_execution(RuntimeOrigin::signed(BOB)),
			BadOrigin
		);
	});
}

#[test]
fn resume_xcm_execution_should_clear_flag_when_suspended() {
	ExtBuilder.build().execute_with(|| {
		assert_ok!(Parameters::<Test>::suspend_xcm_execution(RuntimeOrigin::root()));

		assert_ok!(Parameters::<Test>::resume_xcm_execution(RuntimeOrigin::root()));

		assert!(!Parameters::<Test>::xcm_execution_suspended());
		System::assert_last_event(Event::XcmExecutionResumed.into());
	});
}

#[test]
fn resume_xcm_execution_should_fail_when_not_suspended() {
	ExtBuilder.build().execute_with(|| {
		assert_noop!(
			Parameters::<Test>::resume_xcm_execution(RuntimeOrigin::root()),
			Error::<Test>::AlreadyResumed
		);
	});
}

#[test]
fn suspend_xcm_should_suspend_send_and_execution_when_origin_is_emergency_member() {
	ExtBuilder.build().execute_with(|| {
		assert_ok!(Parameters::<Test>::suspend_xcm(RuntimeOrigin::signed(BOB)));

		assert!(Parameters::<Test>::xcm_send_suspended());
		assert!(Parameters::<Test>::xcm_execution_suspended());
		System::assert_last_event(Event::XcmSuspended.into());
	});
}

#[test]
fn suspend_xcm_should_succeed_when_one_side_is_already_suspended() {
	ExtBuilder.build().execute_with(|| {
		assert_ok!(Parameters::<Test>::suspend_xcm_send(RuntimeOrigin::root()));

		assert_ok!(Parameters::<Test>::suspend_xcm(RuntimeOrigin::signed(BOB)));

		assert!(Parameters::<Test>::xcm_send_suspended());
		assert!(Parameters::<Test>::xcm_execution_suspended());
	});
}

#[test]
fn suspend_xcm_should_fail_when_origin_is_not_emergency_member() {
	ExtBuilder.build().execute_with(|| {
		assert_noop!(Parameters::<Test>::suspend_xcm(RuntimeOrigin::signed(ALICE)), BadOrigin);
	});
}

#[test]
fn resume_xcm_should_resume_send_and_execution_when_origin_is_authority() {
	ExtBuilder.build().execute_with(|| {
		assert_ok!(Parameters::<Test>::suspend_xcm(RuntimeOrigin::signed(BOB)));

		assert_ok!(Parameters::<Test>::resume_xcm(RuntimeOrigin::root()));

		assert!(!Parameters::<Test>::xcm_send_suspended());
		assert!(!Parameters::<Test>::xcm_execution_suspended());
		System::assert_last_event(Event::XcmResumed.into());
	});
}

#[test]
fn resume_xcm_should_fail_when_origin_is_emergency_member() {
	ExtBuilder.build().execute_with(|| {
		assert_ok!(Parameters::<Test>::suspend_xcm(RuntimeOrigin::signed(BOB)));

		assert_noop!(Parameters::<Test>::resume_xcm(RuntimeOrigin::signed(BOB)), BadOrigin);
	});
}

#[test]
fn set_fee_receiver_should_store_receiver_for_that_stream_when_origin_is_authority() {
	ExtBuilder.build().execute_with(|| {
		assert_ok!(Parameters::<Test>::set_fee_receiver(
			RuntimeOrigin::root(),
			FeeStream::Transaction,
			Some(BOB)
		));

		assert_eq!(Parameters::<Test>::fee_receiver(FeeStream::Transaction), Some(BOB));
		assert_eq!(Parameters::<Test>::fee_receiver(FeeStream::IceMatched), None);
		System::assert_last_event(
			Event::FeeReceiverSet {
				stream: FeeStream::Transaction,
				receiver: Some(BOB),
			}
			.into(),
		);
	});
}

#[test]
fn set_fee_receiver_should_clear_receiver_when_none_is_given() {
	ExtBuilder.build().execute_with(|| {
		assert_ok!(Parameters::<Test>::set_fee_receiver(
			RuntimeOrigin::root(),
			FeeStream::IceMatched,
			Some(BOB)
		));

		assert_ok!(Parameters::<Test>::set_fee_receiver(
			RuntimeOrigin::root(),
			FeeStream::IceMatched,
			None
		));

		assert_eq!(Parameters::<Test>::fee_receiver(FeeStream::IceMatched), None);
	});
}

#[test]
fn set_fee_receiver_should_fail_when_origin_is_not_authority() {
	ExtBuilder.build().execute_with(|| {
		assert_noop!(
			Parameters::<Test>::set_fee_receiver(RuntimeOrigin::signed(BOB), FeeStream::Transaction, Some(BOB)),
			BadOrigin
		);
	});
}

#[test]
fn set_fee_receiver_should_whitelist_receiver_against_dusting_when_receiver_is_set() {
	ExtBuilder.build().execute_with(|| {
		assert_ok!(Parameters::<Test>::set_fee_receiver(
			RuntimeOrigin::root(),
			FeeStream::OmnipoolAsset,
			Some(BOB)
		));

		assert_eq!(DUST_WHITELIST.with(|v| v.borrow().clone()), vec![BOB]);
	});
}

#[test]
fn set_fee_receiver_should_fail_when_receiver_holds_less_than_native_minimum_balance() {
	ExtBuilder.build().execute_with(|| {
		assert_noop!(
			Parameters::<Test>::set_fee_receiver(RuntimeOrigin::root(), FeeStream::OmnipoolProtocol, Some(ALICE)),
			Error::<Test>::FeeReceiverNotFunded
		);
	});
}
