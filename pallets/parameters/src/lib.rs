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

#![cfg_attr(not(feature = "std"), no_std)]
#![allow(clippy::manual_inspect)]

use core::marker::PhantomData;
#[cfg(test)]
pub mod mock;
#[cfg(test)]
mod tests;

pub use pallet::*;

use frame_support::pallet_prelude::*;
use frame_support::traits::fungible::Inspect;
use frame_system::pallet_prelude::OriginFor;
use hydradx_traits::pools::DustRemovalAccountWhitelist;
use sp_core::H160;

/// EVM gas limits the Aave trade executor caps its calls with.
///
/// Each field is the ceiling of one call shape, not a charge: unused gas costs
/// nothing, but `trade` and `view` also size the router's declared weight.
#[derive(Clone, Copy, Encode, Decode, DecodeWithMemTracking, Eq, PartialEq, RuntimeDebug, TypeInfo, MaxEncodedLen)]
pub struct AaveGasLimits {
	pub trade: u64,
	pub view: u64,
	/// `getReservesList()` walks every reserve, so its cost grows with the market.
	pub reserves_list: u64,
}

/// A stream of fees whose receiver governance can set.
#[derive(Clone, Copy, Encode, Decode, DecodeWithMemTracking, Eq, PartialEq, RuntimeDebug, TypeInfo, MaxEncodedLen)]
pub enum FeeStream {
	/// Fees of Substrate and of Ethereum transactions.
	Transaction,
	/// The fee ICE takes on matched volume.
	IceMatched,
	/// The share of the Omnipool asset fee that leaves the pool.
	OmnipoolAsset,
	/// The Omnipool protocol fee, paid in the hub asset.
	OmnipoolProtocol,
}

#[frame_support::pallet]
pub mod pallet {
	use super::*;
	use frame_system::pallet_prelude::BlockNumberFor;

	#[pallet::config]
	pub trait Config: frame_system::Config<RuntimeEvent: From<Event<Self>>> {
		/// Origin allowed to change parameters.
		type AuthorityOrigin: EnsureOrigin<Self::RuntimeOrigin>;

		/// Origin allowed to stop all XCM in one call. Meant to be wider than `AuthorityOrigin`
		/// (e.g. any single technical committee member), as it can only stop, never resume.
		type EmergencyOrigin: EnsureOrigin<Self::RuntimeOrigin>;

		/// A fee receiver is added here, so it can take fees below a token's minimum balance.
		type DustWhitelist: DustRemovalAccountWhitelist<Self::AccountId, Error = DispatchError>;

		/// A fee receiver must hold the minimum balance of this currency, or it cannot take smaller fees in it.
		type NativeCurrency: Inspect<Self::AccountId>;
	}

	#[pallet::event]
	#[pallet::generate_deposit(pub(super) fn deposit_event)]
	pub enum Event<T: Config> {
		/// The Uniswap v3 contract addresses the router venue resolves through were set.
		UniswapV3AddressesSet {
			factory: H160,
			swap_router: H160,
			quoter: H160,
		},
		/// The Aave trade executor gas limits were set, or cleared back to the built-in defaults.
		AaveGasLimitsSet {
			limits: Option<AaveGasLimits>,
		},
		XcmSendSuspended,
		XcmSendResumed,
		XcmExecutionSuspended,
		XcmExecutionResumed,
		/// Both outbound and inbound XCM were suspended.
		XcmSuspended,
		/// Both outbound and inbound XCM were resumed.
		XcmResumed,
		/// The receiver of a fee stream was set, or cleared back to the runtime's own receiver.
		FeeReceiverSet {
			stream: FeeStream,
			receiver: Option<T::AccountId>,
		},
	}

	#[pallet::error]
	pub enum Error<T> {
		AlreadySuspended,
		AlreadyResumed,
		/// The fee receiver holds less than the minimum balance of the native currency.
		FeeReceiverNotFunded,
	}

	#[pallet::pallet]
	pub struct Pallet<T>(_);

	#[pallet::storage]
	#[pallet::getter(fn is_testnet)]
	pub type IsTestnet<T> = StorageValue<_, bool, ValueQuery>;

	#[pallet::storage]
	#[pallet::getter(fn relay_parent_offset_override)]
	pub type RelayParentOffsetOverride<T> = StorageValue<_, bool, ValueQuery>;

	#[pallet::type_value]
	pub fn DefaultTwoSecBlocksSince<T: Config>() -> BlockNumberFor<T> {
		u32::MAX.into()
	}

	#[pallet::storage]
	#[pallet::getter(fn two_sec_blocks_since)]
	/// Block number at which the runtime switched from 6-second to 2-second blocks.
	pub type TwoSecBlocksSince<T: Config> = StorageValue<_, BlockNumberFor<T>, ValueQuery, DefaultTwoSecBlocksSince<T>>;

	#[pallet::storage]
	#[pallet::getter(fn aave_gas_limits)]
	pub type AaveGasLimitsOverride<T> = StorageValue<_, AaveGasLimits, OptionQuery>;

	#[pallet::storage]
	#[pallet::getter(fn fee_receiver)]
	pub type FeeReceiver<T: Config> = StorageMap<_, Twox64Concat, FeeStream, T::AccountId, OptionQuery>;

	#[pallet::storage]
	#[pallet::getter(fn uniswap_v3_factory)]
	pub type UniswapV3Factory<T> = StorageValue<_, H160, OptionQuery>;

	#[pallet::storage]
	#[pallet::getter(fn uniswap_v3_swap_router)]
	pub type UniswapV3SwapRouter<T> = StorageValue<_, H160, OptionQuery>;

	#[pallet::storage]
	#[pallet::getter(fn uniswap_v3_quoter)]
	pub type UniswapV3Quoter<T> = StorageValue<_, H160, OptionQuery>;

	#[pallet::storage]
	#[pallet::getter(fn xcm_send_suspended)]
	pub type XcmSendSuspended<T> = StorageValue<_, bool, ValueQuery>;

	#[pallet::storage]
	#[pallet::getter(fn xcm_execution_suspended)]
	pub type XcmExecutionSuspended<T> = StorageValue<_, bool, ValueQuery>;

	#[pallet::genesis_config]
	pub struct GenesisConfig<T: Config> {
		pub is_testnet: bool,
		pub relay_parent_offset_override: bool,
		pub _phantom: PhantomData<T>,
	}

	impl<T: Config> Default for GenesisConfig<T> {
		fn default() -> Self {
			Self {
				is_testnet: false,
				relay_parent_offset_override: false,
				_phantom: PhantomData,
			}
		}
	}

	#[pallet::genesis_build]
	impl<T: Config> BuildGenesisConfig for GenesisConfig<T> {
		fn build(&self) {
			IsTestnet::<T>::put(self.is_testnet);
			RelayParentOffsetOverride::<T>::put(self.relay_parent_offset_override);
		}
	}

	#[pallet::call]
	impl<T: Config> Pallet<T> {
		/// Point the Uniswap v3 router venue at a deployment.
		///
		/// These three addresses are the only link between the runtime and the
		/// Uniswap contracts: `UniswapV3TradeExecutor` resolves every pool through
		/// `factory`, quotes through `quoter`, and swaps through `swap_router`.
		/// Until they are set the venue is inert — every trade returns
		/// "factory not configured" rather than reaching the EVM.
		///
		/// They cannot be constants. Each deployment lands its contracts at
		/// different addresses (plain CREATE, so one extra transaction shifts every
		/// one of them), and the chain id does not disambiguate — a fork reports the
		/// same id as the chain it forked. Off-chain consumers should read this
		/// storage rather than hardcode, for the same reason.
		///
		/// Setting a wrong address is not loud: `getPool` against an address holding
		/// no code simply finds no pool, so the venue goes quiet instead of failing.
		/// Verify against the deployment artefacts after enactment.
		///
		/// Weight: three unconditional storage writes, no reads, no iteration.
		#[pallet::call_index(0)]
		#[pallet::weight(T::DbWeight::get().writes(3))]
		pub fn set_uniswap_v3_addresses(
			origin: OriginFor<T>,
			factory: H160,
			swap_router: H160,
			quoter: H160,
		) -> DispatchResult {
			frame_system::ensure_root(origin)?;
			UniswapV3Factory::<T>::put(factory);
			UniswapV3SwapRouter::<T>::put(swap_router);
			UniswapV3Quoter::<T>::put(quoter);

			Self::deposit_event(Event::UniswapV3AddressesSet {
				factory,
				swap_router,
				quoter,
			});
			Ok(())
		}

		/// Override the EVM gas limits the Aave trade executor caps its calls with.
		///
		/// `None` restores the built-in defaults. The limits are ceilings, but `trade`
		/// and `view` also feed the router's declared weight for every Aave trade, so a
		/// value large enough to exceed the block weight limit makes those trades
		/// unincludable rather than failing loudly.
		///
		/// Parameters:
		/// - `origin`: Must be `T::AuthorityOrigin`
		/// - `limits`: The gas limits to apply, or `None` to fall back to the defaults
		///
		/// Emits `AaveGasLimitsSet` event when successful.
		///
		#[pallet::call_index(1)]
		#[pallet::weight(T::DbWeight::get().writes(1))]
		pub fn set_aave_gas_limits(origin: OriginFor<T>, limits: Option<AaveGasLimits>) -> DispatchResult {
			T::AuthorityOrigin::ensure_origin(origin)?;
			AaveGasLimitsOverride::<T>::set(limits);

			Self::deposit_event(Event::AaveGasLimitsSet { limits });
			Ok(())
		}

		/// Suspend all outbound XCM.
		///
		/// The runtime's XCM router refuses every message while suspended, so user transfers fail
		/// and roll back, and sends made while executing inbound XCM fail with the assets
		/// left in the asset trap.
		///
		/// Parameters:
		/// - `origin`: Must be `T::AuthorityOrigin`
		///
		/// Emits `XcmSendSuspended` event when successful.
		///
		#[pallet::call_index(2)]
		#[pallet::weight((T::DbWeight::get().reads_writes(1, 1), DispatchClass::Operational))]
		pub fn suspend_xcm_send(origin: OriginFor<T>) -> DispatchResult {
			T::AuthorityOrigin::ensure_origin(origin)?;
			ensure!(!XcmSendSuspended::<T>::get(), Error::<T>::AlreadySuspended);
			XcmSendSuspended::<T>::put(true);

			Self::deposit_event(Event::XcmSendSuspended);
			Ok(())
		}

		/// Resume outbound XCM.
		///
		/// Parameters:
		/// - `origin`: Must be `T::AuthorityOrigin`
		///
		/// Emits `XcmSendResumed` event when successful.
		///
		#[pallet::call_index(3)]
		#[pallet::weight((T::DbWeight::get().reads_writes(1, 1), DispatchClass::Operational))]
		pub fn resume_xcm_send(origin: OriginFor<T>) -> DispatchResult {
			T::AuthorityOrigin::ensure_origin(origin)?;
			ensure!(XcmSendSuspended::<T>::get(), Error::<T>::AlreadyResumed);
			XcmSendSuspended::<T>::kill();

			Self::deposit_event(Event::XcmSendResumed);
			Ok(())
		}

		/// Suspend execution of all inbound XCM, from the relay chain and from siblings.
		///
		/// Messages are not dropped: they stay queued and execute once execution is resumed.
		///
		/// Parameters:
		/// - `origin`: Must be `T::AuthorityOrigin`
		///
		/// Emits `XcmExecutionSuspended` event when successful.
		///
		#[pallet::call_index(4)]
		#[pallet::weight((T::DbWeight::get().reads_writes(1, 1), DispatchClass::Operational))]
		pub fn suspend_xcm_execution(origin: OriginFor<T>) -> DispatchResult {
			T::AuthorityOrigin::ensure_origin(origin)?;
			ensure!(!XcmExecutionSuspended::<T>::get(), Error::<T>::AlreadySuspended);
			XcmExecutionSuspended::<T>::put(true);

			Self::deposit_event(Event::XcmExecutionSuspended);
			Ok(())
		}

		/// Resume execution of inbound XCM, including messages queued while suspended.
		///
		/// Parameters:
		/// - `origin`: Must be `T::AuthorityOrigin`
		///
		/// Emits `XcmExecutionResumed` event when successful.
		///
		#[pallet::call_index(5)]
		#[pallet::weight((T::DbWeight::get().reads_writes(1, 1), DispatchClass::Operational))]
		pub fn resume_xcm_execution(origin: OriginFor<T>) -> DispatchResult {
			T::AuthorityOrigin::ensure_origin(origin)?;
			ensure!(XcmExecutionSuspended::<T>::get(), Error::<T>::AlreadyResumed);
			XcmExecutionSuspended::<T>::kill();

			Self::deposit_event(Event::XcmExecutionResumed);
			Ok(())
		}

		/// Emergency stop: suspend both outbound and inbound XCM.
		///
		/// Succeeds even if either side is already suspended, so it can always be used in an emergency.
		///
		/// Parameters:
		/// - `origin`: Must be `T::EmergencyOrigin`
		///
		/// Emits `XcmSuspended` event when successful.
		///
		#[pallet::call_index(6)]
		#[pallet::weight((T::DbWeight::get().writes(2), DispatchClass::Operational))]
		pub fn suspend_xcm(origin: OriginFor<T>) -> DispatchResult {
			T::EmergencyOrigin::ensure_origin(origin)?;
			XcmSendSuspended::<T>::put(true);
			XcmExecutionSuspended::<T>::put(true);

			Self::deposit_event(Event::XcmSuspended);
			Ok(())
		}

		/// Resume both outbound and inbound XCM.
		///
		/// Succeeds even if either side is already resumed.
		///
		/// Parameters:
		/// - `origin`: Must be `T::AuthorityOrigin`
		///
		/// Emits `XcmResumed` event when successful.
		///
		#[pallet::call_index(7)]
		#[pallet::weight((T::DbWeight::get().writes(2), DispatchClass::Operational))]
		pub fn resume_xcm(origin: OriginFor<T>) -> DispatchResult {
			T::AuthorityOrigin::ensure_origin(origin)?;
			XcmSendSuspended::<T>::kill();
			XcmExecutionSuspended::<T>::kill();

			Self::deposit_event(Event::XcmResumed);
			Ok(())
		}

		/// Set the account a fee stream is paid to.
		///
		/// `None` restores the runtime's own receiver. A receiver must hold the minimum balance of the
		/// native currency and is whitelisted against dusting, so that it can take a fee of any size.
		/// Who controls the account is not checked: fees paid to an account that nobody controls are lost.
		///
		/// Parameters:
		/// - `origin`: Must be `T::AuthorityOrigin`
		/// - `stream`: The fee stream to point at `receiver`
		/// - `receiver`: The account to pay, or `None` for the runtime's own receiver
		///
		/// Emits `FeeReceiverSet` event when successful.
		///
		#[pallet::call_index(8)]
		#[pallet::weight(T::DbWeight::get().reads_writes(1, 2))]
		pub fn set_fee_receiver(
			origin: OriginFor<T>,
			stream: FeeStream,
			receiver: Option<T::AccountId>,
		) -> DispatchResult {
			T::AuthorityOrigin::ensure_origin(origin)?;
			if let Some(account) = &receiver {
				ensure!(
					T::NativeCurrency::balance(account) >= T::NativeCurrency::minimum_balance(),
					Error::<T>::FeeReceiverNotFunded
				);
				T::DustWhitelist::add_account(account)?;
			}
			FeeReceiver::<T>::set(stream, receiver.clone());

			Self::deposit_event(Event::FeeReceiverSet { stream, receiver });
			Ok(())
		}
	}

	impl<T: Config> Pallet<T> {
		/// Set the flag. Only used for tests.
		#[cfg(feature = "std")]
		pub fn set_testnet_flag(is_testnet: bool) {
			IsTestnet::<T>::put(is_testnet);
		}

		/// Set the relay parent offset override. Only used for tests.
		#[cfg(feature = "std")]
		pub fn set_relay_parent_offset_override(override_enabled: bool) {
			RelayParentOffsetOverride::<T>::put(override_enabled);
		}
	}
}
