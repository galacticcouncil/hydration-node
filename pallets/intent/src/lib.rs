// This file is part of https://github.com/galacticcouncil/*
//
//                $$$$$$$      Licensed under the Apache License, Version 2.0 (the "License")
//             $$$$$$$$$$$$$        you may only use this file in compliance with the License
//          $$$$$$$$$$$$$$$$$$$
//                      $$$$$$$$$       Copyright (C) 2021-2024  Intergalactic, Limited (GIB)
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

#![recursion_limit = "256"]
#![cfg_attr(not(feature = "std"), no_std)]
#![allow(clippy::useless_conversion)]

#[cfg(test)]
mod tests;

pub mod types;
mod weights;

use crate::types::IncrementalIntentId;
use crate::types::Intent;
use crate::types::IntentInput;
use crate::types::Moment;
use crate::types::OnResolved;
use core::cmp;
use frame_support::pallet_prelude::StorageValue;
use frame_support::pallet_prelude::*;
use frame_support::traits::Time;
use frame_support::Blake2_128Concat;
use frame_support::{dispatch::DispatchResult, require_transactional, traits::Get};
use frame_system::offchain::SubmitTransaction;
use frame_system::pallet_prelude::*;
use hydra_dx_math::ema::EmaPrice;
use hydradx_traits::lazy_executor::ForwardAction;
use hydradx_traits::lazy_executor::Mutate;
use hydradx_traits::lazy_executor::Source;
use hydradx_traits::price::PriceProvider;
use hydradx_traits::registry::Inspect;
use hydradx_traits::CreateBare;
use ice_support::AssetId;
use ice_support::Balance;
use ice_support::DcaData;
use ice_support::DcaParams;
use ice_support::IntentData;
use ice_support::IntentDataInput;
use ice_support::IntentId;
pub use ice_support::Partial;
use ice_support::ResolvedIntent;
pub use ice_support::SwapData;
pub use ice_support::SwapParams;
use orml_traits::BalanceStatus;
use orml_traits::NamedMultiReservableCurrency;
pub use pallet::*;
use sp_runtime::traits::BlockNumberProvider;
use sp_runtime::traits::Zero;
use sp_runtime::{FixedPointNumber, FixedU128, Permill};
use sp_std::collections::{btree_map::BTreeMap, btree_set::BTreeSet};
use sp_std::prelude::*;
pub use weights::WeightInfo;

pub type NamedReserveIdentifier = [u8; 8];
pub const NAMED_RESERVE_ID: [u8; 8] = *b"ICE_int#";

/// How much of `who`'s reserved `asset` can leave the account. A balance lock can pin a
/// reserve, and settlement cannot move the pinned part.
pub trait MovableReserve<AccountId> {
	fn movable_reserve(asset: AssetId, who: &AccountId) -> Balance;
}

impl<AccountId> MovableReserve<AccountId> for () {
	fn movable_reserve(_asset: AssetId, _who: &AccountId) -> Balance {
		Balance::MAX
	}
}

/// Solver-facing intent set: the eligible intents, plus the admission floor for
/// each intent whose enforced minimum output differs from its own `amount_out`.
pub type SolverIntents = (Vec<(IntentId, Intent)>, Vec<(IntentId, Balance)>);

type SolverEntry = (IntentId, Intent, Option<Balance>);

#[derive(Clone, Copy)]
enum Conditional {
	WholeAmount,
	CappedPartial,
}

/// One waiting intent as the conditional-offer pass sees it, resolved once per list build.
struct ConditionalOffer {
	kind: Conditional,
	/// From storage — the view's `remaining()` is already a cap from the second round on.
	stored_remaining: Balance,
	/// Reference rate of the reverse pair: `asset_in` units per unit of counter-flow.
	reverse_rate: FixedU128,
	/// `ED(asset_in)`, at least 1 so a zero ED still withholds an uncovered intent.
	ed_in: Balance,
}

pub const UNSIGNED_TXS_PRIORITY: u64 = 1000;
const OCW_LOG_TARGET: &str = "intent::offchain_worker";
const LOG_PREFIX: &str = "ICE#pallet_intent";
pub(crate) const OCW_TAG_PREFIX: &str = "intent-cleanup";

#[frame_support::pallet]
pub mod pallet {
	use super::*;

	#[pallet::pallet]
	pub struct Pallet<T>(_);

	#[pallet::config]
	pub trait Config: frame_system::Config + CreateBare<Call<Self>> {
		/// Provider for the current timestamp.
		type TimestampProvider: Time<Moment = Moment>;

		/// Multi currency mechanism
		type Currency: NamedMultiReservableCurrency<
			Self::AccountId,
			ReserveIdentifier = NamedReserveIdentifier,
			CurrencyId = AssetId,
			Balance = Balance,
		>;

		/// Intents' lazy callback execution handling
		type LazyExecutorHandler: Mutate<Self::AccountId, Error = DispatchError>;

		/// Asset registry handler
		type RegistryHandler: Inspect<AssetId = AssetId>;

		/// Reserved balance settlement can move out of an account.
		type MovableReserve: MovableReserve<Self::AccountId>;

		/// Asset Id of hub asset
		#[pallet::constant]
		type HubAssetId: Get<AssetId>;

		/// Maximum deadline for intent in milliseconds.
		#[pallet::constant]
		type MaxAllowedIntentDuration: Get<Moment>;

		/// How far ahead of `now` an intent must still be valid to be offered to the
		/// solver, in milliseconds.
		///
		/// A solution is built against one block and executed in the next, so an
		/// intent expiring in between would be rejected by `validate_resolve` and take
		/// the whole batch with it. One block of headroom matches that gap, which
		/// `longevity(1)` on the solution caps.
		#[pallet::constant]
		type SolverDeadlineMargin: Get<Moment>;

		/// Oracle price provider for DCA dynamic slippage.
		///
		/// Pair-based provider: internally consults the on-chain route
		/// (e.g. `OraclePriceProviderUsingRoute<Router, …>`), so the
		/// composed oracle price reflects the path the trade actually
		/// executes through.
		type OraclePriceProvider: PriceProvider<AssetId, Price = EmaPrice>;

		/// Provider for the current block number (used for DCA scheduling).
		type BlockNumberProvider: BlockNumberProvider<BlockNumber = BlockNumberFor<Self>>;

		/// Minimum DCA period in blocks.
		#[pallet::constant]
		type MinDcaPeriod: Get<u32>;

		/// Whether anything is currently able to settle intents.
		///
		/// New intents reserve the caller's funds and are only released by settlement,
		/// expiry, or cancellation. A DCA carries no deadline and therefore never
		/// expires, so accepting one while nothing can settle it locks the budget until
		/// the owner cancels by hand. When this reads false, submission is refused.
		type SettlementEnabled: Get<bool>;

		/// Upper bound on the slippage a DCA intent may set against the oracle price.
		///
		/// The oracle floor is the oracle estimate less this slippage, so an unbounded
		/// value collapses the floor to the intent's own limit and removes the
		/// protection entirely.
		#[pallet::constant]
		type MaxDcaSlippage: Get<Permill>;

		/// Blocks before its slot within which a DCA trade may execute early against opposite flow.
		/// Capped at half the DCA's period.
		#[pallet::constant]
		type DcaEarlyWindow: Get<u32>;

		/// Maximum number of intents a single account can have at the same time.
		#[pallet::constant]
		type MaxIntentsPerAccount: Get<u32>;

		/// Weight information for extrinsics in this pallet.
		type WeightInfo: WeightInfo;
	}

	#[pallet::event]
	#[pallet::generate_deposit(pub(super) fn deposit_event)]
	pub enum Event<T: Config> {
		/// New intent was submitted.
		IntentSubmitted {
			id: IntentId,
			owner: T::AccountId,
			intent: Intent,
		},
		/// Intent was resolved as part of ICE solution execution.
		IntentResolved {
			id: IntentId,
			amount_in: Balance,
			amount_out: Balance,
		},

		/// Portion of intent was resolved as part of ICE solution execution.
		IntentResovedPartially {
			id: IntentId,
			amount_in: Balance,
			amount_out: Balance,
		},

		/// Intent was canceled.
		IntentCanceled { id: IntentId },

		/// Intent expired.
		IntentExpired { id: IntentId },

		/// Failed to add intent's callback to queue for execution.
		FailedToQueueCallback { id: IntentId, error: DispatchError },

		/// A single DCA trade was executed; intent stays in storage for the next period.
		DcaTradeExecuted {
			id: IntentId,
			amount_in: Balance,
			amount_out: Balance,
			remaining_budget: Balance,
		},

		/// DCA intent completed (budget exhausted). Intent removed from storage.
		DcaCompleted { id: IntentId },
	}

	#[pallet::error]
	pub enum Error<T> {
		/// Invalid deadline
		InvalidDeadline,
		/// Invalid intent parameters
		InvalidIntent,
		/// `on_resolved` forward names the zero contract address.
		InvalidForwardContract,
		/// Referenced intent doesn't exist.
		IntentNotFound,
		/// Referenced intent has expired.
		IntentExpired,
		/// Referenced intent is still active.
		IntentActive,
		/// Intent's resolution doesn't match intent's parameters.
		ResolveMismatch,
		///Resolution violates intent's limits.
		LimitViolation,
		/// Calculation overflow.
		ArithmeticOverflow,
		/// Referenced intent's owner doesn't exist.
		IntentOwnerNotFound,
		/// Account is not intent's owner.
		InvalidOwner,
		/// User doesn't have enough reserved funds.
		InsufficientReservedBalance,
		/// Partial intents are not supported at the moment.
		NotImplemented,
		/// Asset with specified id doesn't exists.
		AssetNotFound,
		/// DCA period is below minimum.
		InvalidDcaPeriod,
		/// DCA budget is less than a single trade amount.
		InvalidDcaBudget,
		/// DCA intent must not have a deadline.
		InvalidDcaDeadline,
		/// DCA slippage exceeds `MaxDcaSlippage`.
		InvalidDcaSlippage,
		/// Nothing can settle intents right now, so new ones are not accepted.
		SettlementDisabled,
		/// Account has reached the maximum number of allowed intents.
		MaxIntentsReached,
		/// Match window is zero or does not end before the deadline, when one is set.
		InvalidMatchWindow,
	}

	#[pallet::storage]
	#[pallet::getter(fn get_intent)]
	pub type Intents<T: Config> = StorageMap<_, Blake2_128Concat, IntentId, Intent>;

	#[pallet::storage]
	#[pallet::getter(fn intent_owner)]
	pub(super) type IntentOwner<T: Config> = StorageMap<_, Blake2_128Concat, IntentId, T::AccountId>;

	#[pallet::storage]
	/// Intent id sequencer
	#[pallet::getter(fn next_incremental_id)]
	pub(super) type NextIncrementalId<T: Config> = StorageValue<_, IncrementalIntentId, ValueQuery>;

	#[pallet::storage]
	/// Reverse index mapping account to its intent ids for easy lookup.
	pub type AccountIntents<T: Config> =
		StorageDoubleMap<_, Blake2_128Concat, T::AccountId, Twox64Concat, IntentId, (), OptionQuery>;

	#[pallet::storage]
	/// Number of intents per account.
	#[pallet::getter(fn account_intent_count)]
	pub type AccountIntentCount<T: Config> = StorageMap<_, Blake2_128Concat, T::AccountId, u32, ValueQuery>;

	#[pallet::call]
	impl<T: Config> Pallet<T> {
		/// Submit an intent and reserve the funds for its execution.
		///
		/// Parameters:
		/// - `intent`: the intent's data, deadline and optional `on_resolved` forward. A
		///   `MatchFirstSwap` is offered to the solver only against opposite flow until its
		///   `match_window` (ms) has elapsed, then behaves like a plain `Swap`.
		///
		/// Emits `IntentSubmitted` event when successful.
		///
		#[pallet::call_index(0)]
		#[pallet::weight(<T as Config>::WeightInfo::submit_intent())] //TODO: should probably include length of on_success/on_failure calls too
		pub fn submit_intent(origin: OriginFor<T>, intent: IntentInput) -> DispatchResult {
			let who = ensure_signed(origin)?;
			ensure!(T::SettlementEnabled::get(), Error::<T>::SettlementDisabled);

			Self::add_intent(who, intent)?;
			Ok(())
		}

		/// Extrinsic unlocks reserved funds and removes intent.
		///
		/// Only intent's owner can cancel intent.
		///
		/// Parameters:
		/// - `id`: id of intent to be canceled.
		///
		/// Emits:
		/// - `IntentCanceled` when successful
		///
		#[pallet::call_index(1)]
		#[pallet::weight(<T as Config>::WeightInfo::remove_intent())]
		pub fn remove_intent(origin: OriginFor<T>, id: IntentId) -> DispatchResult {
			let who = ensure_signed(origin)?;
			Self::cancel_intent(who, id)
		}

		/// Extrinsic removes expired intent, queue intent's on failure callback and unlocks funds.
		///
		/// Failure to queue callback for future execution doesn't fail clean up function.
		/// This is called automatically from OCW to remove expired intents but it can be called also
		/// called by any users.
		///
		/// Parameters:
		/// - `id`: id of intent to be cleaned up from storage.
		///
		/// Emits:
		/// - `FailedToQueueCallback` when callback's queuing fails
		/// - `IntentExpired` when successful
		#[pallet::call_index(2)]
		#[pallet::weight(<T as Config>::WeightInfo::cleanup_intent())]
		pub fn cleanup_intent(origin: OriginFor<T>, id: IntentId) -> DispatchResultWithPostInfo {
			if ensure_none(origin.clone()).is_err() {
				ensure_signed(origin)?;
			}

			Intents::<T>::try_mutate_exists(id, |maybe_intent| {
				let intent = maybe_intent.as_mut().ok_or(Error::<T>::IntentNotFound)?;

				ensure!(
					intent.deadline.ok_or(Error::<T>::IntentActive)? <= T::TimestampProvider::now(),
					Error::<T>::IntentActive
				);

				IntentOwner::<T>::try_mutate_exists(id, |maybe_owner| -> Result<(), DispatchError> {
					let owner = maybe_owner.as_ref().ok_or(Error::<T>::IntentOwnerNotFound)?;

					let unlock_amount = match intent.data {
						IntentData::Swap(ref s) | IntentData::MatchFirstSwap { swap: ref s, .. } => s.remaining(),
						IntentData::Dca(ref dca) => dca.remaining_budget,
					};
					Self::unlock_funds(owner, intent.data.asset_in(), unlock_amount)?;

					Self::deposit_event(Event::<T>::IntentExpired { id });

					AccountIntents::<T>::remove(owner, id);
					AccountIntentCount::<T>::mutate_exists(owner, |maybe_count| {
						let count = maybe_count.unwrap_or(0).saturating_sub(1);
						*maybe_count = if count > 0 { Some(count) } else { None };
					});
					*maybe_owner = None;
					Ok(())
				})?;

				*maybe_intent = None;
				Ok(Pays::No.into())
			})
		}
	}

	#[pallet::hooks]
	impl<T: Config> Hooks<BlockNumberFor<T>> for Pallet<T> {
		//NOTE: this is tmp solution for testing.
		//TODO: create offchain bot that will do clean up instead of OCW.
		fn offchain_worker(_block_number: BlockNumberFor<T>) {
			let expired = Self::get_expired_intents();

			for (i, intent_id) in expired.iter().enumerate() {
				if i >= 10 {
					break;
				}

				let call = Call::cleanup_intent { id: *intent_id };
				let tx = T::create_bare(call.into());
				if let Err(e) = SubmitTransaction::<T, Call<T>>::submit_transaction(tx) {
					debug_assert!(false, "laxy-executorn: failed to submit dispatch_top transaction");
					log::error!(target: OCW_LOG_TARGET, "{LOG_PREFIX:?}: to submit cleanup_intent call, err: {e:?}");
				};
			}
		}
	}

	#[pallet::validate_unsigned]
	impl<T: Config> ValidateUnsigned for Pallet<T> {
		type Call = Call<T>;

		fn validate_unsigned(source: TransactionSource, call: &Self::Call) -> TransactionValidity {
			if let Call::cleanup_intent { id } = call {
				match source {
					TransactionSource::Local | TransactionSource::InBlock => { /* OCW or included in block are allowed */
					}
					_ => {
						return InvalidTransaction::Call.into();
					}
				};

				let Some(intent) = Intents::<T>::get(id) else {
					return InvalidTransaction::Call.into();
				};

				let Some(deadline) = intent.deadline else {
					return Err(TransactionValidityError::Invalid(InvalidTransaction::Call));
				};

				ensure!(deadline <= T::TimestampProvider::now(), InvalidTransaction::Call);

				return ValidTransaction::with_tag_prefix(OCW_TAG_PREFIX)
					.priority(UNSIGNED_TXS_PRIORITY)
					.and_provides(Encode::encode(id))
					.longevity(1)
					.propagate(false)
					.build();
			}
			InvalidTransaction::Call.into()
		}
	}
}

impl<T: Config> Pallet<T> {
	/// Function unreserves funds and cancels intent.
	#[require_transactional]
	pub fn cancel_intent(who: T::AccountId, id: IntentId) -> DispatchResult {
		Intents::<T>::try_mutate_exists(id, |maybe_intent| {
			let intent = maybe_intent.as_ref().ok_or(Error::<T>::IntentNotFound)?;

			IntentOwner::<T>::try_mutate_exists(id, |maybe_owner| -> Result<(), DispatchError> {
				let owner = maybe_owner.clone().ok_or(Error::<T>::IntentOwnerNotFound)?;

				ensure!(owner == who, Error::<T>::InvalidOwner);

				let unlock_amount = match intent.data {
					IntentData::Swap(ref s) | IntentData::MatchFirstSwap { swap: ref s, .. } => s.remaining(),
					IntentData::Dca(ref dca) => dca.remaining_budget,
				};
				Self::unlock_funds(&who, intent.data.asset_in(), unlock_amount)?;

				Self::deposit_event(Event::<T>::IntentCanceled { id });

				AccountIntents::<T>::remove(&owner, id);
				AccountIntentCount::<T>::mutate_exists(&owner, |maybe_count| {
					let count = maybe_count.unwrap_or(0).saturating_sub(1);
					*maybe_count = if count > 0 { Some(count) } else { None };
				});
				*maybe_owner = None;
				Ok(())
			})?;

			*maybe_intent = None;
			Ok(())
		})
	}

	/// Function validates and reserves funds for intent's execution and adds intent to storage
	#[require_transactional]
	pub fn add_intent(owner: T::AccountId, input: IntentInput) -> Result<IntentId, DispatchError> {
		ensure!(
			Self::account_intent_count(&owner) < T::MaxIntentsPerAccount::get(),
			Error::<T>::MaxIntentsReached
		);

		Self::do_add_intent(owner, input, 0)
	}

	/// Creates a DCA intent for a converted legacy DCA schedule, first offered to the solver at
	/// `max(first_eligible_block, current block)`.
	///
	/// The per-account cap is not enforced: refusing would strand the already released reserve.
	///
	/// A sub-ED `amount_out` is lifted to the ED instead of rejected: it is only the user's hard
	/// floor, and the enforced minimum stays `max(hard limit, oracle floor)`
	/// (`compute_dca_effective_limit`), so lifting it cannot execute the schedule any worse.
	/// `amount_in` is deliberately not clamped — raising the spend side would change the schedule.
	#[require_transactional]
	pub fn do_add_migrated_intent(
		owner: T::AccountId,
		mut params: DcaParams,
		first_eligible_block: u32,
	) -> Result<IntentId, DispatchError> {
		if let Some(ed_out) = T::RegistryHandler::existential_deposit(params.asset_out) {
			params.amount_out = params.amount_out.max(ed_out);
		}

		// Schedules created before the cap existed are tightened rather than refused:
		// `do_add_intent` would reject them, and the caller turns that into a
		// cancellation of a live schedule.
		params.slippage = params.slippage.min(T::MaxDcaSlippage::get());

		Self::do_add_intent(
			owner,
			IntentInput {
				data: IntentDataInput::Dca(params),
				deadline: None,
				on_resolved: None,
			},
			first_eligible_block,
		)
	}

	fn validate_swap_params(data: &SwapParams, ed_in: Balance, ed_out: Balance) -> DispatchResult {
		ensure!(data.amount_in >= ed_in, Error::<T>::InvalidIntent);
		ensure!(data.amount_out >= ed_out, Error::<T>::InvalidIntent);
		ensure!(data.asset_in != data.asset_out, Error::<T>::InvalidIntent);
		ensure!(data.asset_out != T::HubAssetId::get(), Error::<T>::InvalidIntent);
		Ok(())
	}

	#[require_transactional]
	fn do_add_intent(
		owner: T::AccountId,
		input: IntentInput,
		first_eligible_block: u32,
	) -> Result<IntentId, DispatchError> {
		let now = T::TimestampProvider::now();
		if let Some(deadline) = input.deadline {
			log::debug!(target: OCW_LOG_TARGET, "{:?}: add_intent(), deadline: {:?}, now: {:?}, max_deadline: {:?}",
				LOG_PREFIX, deadline, now, now.saturating_add(T::MaxAllowedIntentDuration::get()));

			ensure!(deadline > now, Error::<T>::InvalidDeadline);
			ensure!(
				deadline < (now.saturating_add(T::MaxAllowedIntentDuration::get())),
				Error::<T>::InvalidDeadline
			);
		}

		if let Some(OnResolved::Forward { contract, .. }) = &input.on_resolved {
			ensure!(!contract.is_zero(), Error::<T>::InvalidForwardContract);
		}

		let ed_in = T::RegistryHandler::existential_deposit(input.data.asset_in()).ok_or(Error::<T>::AssetNotFound)?;
		let ed_out =
			T::RegistryHandler::existential_deposit(input.data.asset_out()).ok_or(Error::<T>::AssetNotFound)?;

		let intent_data = match input.data {
			IntentDataInput::Swap(ref data) => {
				log::debug!(target: OCW_LOG_TARGET, "{:?}: add_intent(), asset_in: {:?}, ed_in: {:?}, amount_in: {:?}, aseet_out: {:?}, ed_out: {:?}, amount_out: {:?}",
					LOG_PREFIX, data.asset_in, ed_in, data.amount_in, data.asset_out, ed_out, data.amount_out);

				Self::validate_swap_params(data, ed_in, ed_out)?;

				T::Currency::reserve_named(&NAMED_RESERVE_ID, data.asset_in, &owner, data.amount_in)?;

				IntentData::Swap(ice_support::SwapData::from(data))
			}
			IntentDataInput::Dca(ref data) => {
				// DCA intents must not have a deadline
				ensure!(input.deadline.is_none(), Error::<T>::InvalidDcaDeadline);

				ensure!(data.period >= T::MinDcaPeriod::get(), Error::<T>::InvalidDcaPeriod);
				ensure!(
					data.slippage <= T::MaxDcaSlippage::get(),
					Error::<T>::InvalidDcaSlippage
				);
				ensure!(data.amount_in >= ed_in, Error::<T>::InvalidIntent);
				ensure!(data.amount_out >= ed_out, Error::<T>::InvalidIntent);
				ensure!(data.asset_in != data.asset_out, Error::<T>::InvalidIntent);
				ensure!(data.asset_out != T::HubAssetId::get(), Error::<T>::InvalidIntent);
				let reserve_amount = match data.budget {
					Some(budget) => {
						ensure!(budget >= data.amount_in, Error::<T>::InvalidDcaBudget);
						budget
					}
					None => data.amount_in.saturating_mul(2), // rolling: 2x buffer
				};

				T::Currency::reserve_named(&NAMED_RESERVE_ID, data.asset_in, &owner, reserve_amount)?;

				let current_block: u32 = T::BlockNumberProvider::current_block_number()
					.try_into()
					.unwrap_or(u32::MAX);

				// Back-dated by one period so the first trade is due immediately: `period` is the gap
				// between trades, not a delay before the first one. `resolve_dca_intent` stamps
				// `max(last + period, current)`, so an early fill consumes its slot and the cadence stays exact.
				let first_eligible = current_block.max(first_eligible_block);
				IntentData::Dca(
					data.clone()
						.into_data(reserve_amount, first_eligible.saturating_sub(data.period)),
				)
			}
			IntentDataInput::MatchFirstSwap { ref swap, match_window } => {
				Self::validate_swap_params(swap, ed_in, ed_out)?;
				ensure!(match_window > 0, Error::<T>::InvalidMatchWindow);
				let until = now.saturating_add(match_window);
				if let Some(deadline) = input.deadline {
					ensure!(until < deadline, Error::<T>::InvalidMatchWindow);
				}

				T::Currency::reserve_named(&NAMED_RESERVE_ID, swap.asset_in, &owner, swap.amount_in)?;

				IntentData::MatchFirstSwap {
					swap: ice_support::SwapData::from(swap),
					match_until: until,
				}
			}
		};

		let intent = Intent {
			data: intent_data,
			deadline: input.deadline,
			on_resolved: input.on_resolved,
		};

		let id = Self::generate_new_intent_id(now);
		Intents::<T>::insert(id, &intent);
		IntentOwner::<T>::insert(id, &owner);
		AccountIntents::<T>::insert(&owner, id, ());
		AccountIntentCount::<T>::mutate(&owner, |count| *count = count.saturating_add(1));
		Self::deposit_event(Event::IntentSubmitted { id, owner, intent });

		Ok(id)
	}

	/// Function returns expired intents
	pub fn get_expired_intents() -> Vec<IntentId> {
		let mut intents: Vec<(IntentId, Intent)> = Intents::<T>::iter().collect();
		intents.sort_by_key(|(_, intent)| intent.deadline);

		let now = T::TimestampProvider::now();
		intents.retain(|(_, intent)| intent.deadline.unwrap_or(Moment::MAX) <= now);

		intents.iter().map(|x| x.0).collect::<Vec<IntentId>>()
	}

	/// Function returns valid intents.
	///
	/// DCA intents are included once their period has elapsed and budget is sufficient; within `DcaEarlyWindow`
	/// blocks of the slot (capped at half the period) they are included only when fillable reverse-pair flow
	/// covers the trade.
	/// They are transformed into `IntentData::Swap` with the hard limit as `amount_out`,
	/// so the solver treats them as regular one-shot swaps.
	pub fn get_valid_intents() -> Vec<(IntentId, Intent)> {
		Self::solver_intents().0
	}

	/// Solver-facing view: the valid intents plus, for DCA intents only, the
	/// oracle-derived floor that `validate_dca_intent_resolve` enforces at
	/// resolution.
	///
	/// The floor is deliberately *not* folded into the returned `SwapData`.
	/// `amount_out` stays the stored hard limit so `compute_surplus` — and hence
	/// the solution score the chain re-derives in `submit_solution` — remains
	/// reproducible from storage alone. The floor is recomputed from the oracle on
	/// every read and must never reach the score.
	///
	/// An intent absent from the second vector is bound by its own `amount_out`.
	///
	/// A match-first swap whose window is still open is offered only when fillable
	/// reverse-pair flow in the same list covers it (`apply_conditional_offers`).
	/// A DCA within `dca_early_window` blocks of its slot is offered only when fillable reverse-pair flow
	/// covers its trade.
	///
	/// Known limitation: the counter-flow condition gates admission only and is not rechecked against
	/// the settled solution, so a solution can still route such an intent through an AMM. This holds
	/// because only the block author's own solver can submit (`pallet_ice::validate_unsigned` accepts
	/// local and in-block sources and does not propagate); a malicious collator could bypass it.
	pub fn solver_intents() -> SolverIntents {
		let current_block: u32 = T::BlockNumberProvider::current_block_number()
			.try_into()
			.unwrap_or(u32::MAX);
		let now = T::TimestampProvider::now();

		// Settlement rejects `deadline <= now`, and one rejected intent fails the whole
		// strict solution. The solver cannot see this itself — the solver-facing intent
		// carries no deadline — so anything that will not survive until the next block
		// is withheld here rather than allowed to poison the batch.
		let deadline_cutoff = now.saturating_add(T::SolverDeadlineMargin::get());

		let mut conditional: BTreeMap<IntentId, ConditionalOffer> = BTreeMap::new();
		let mut intents: Vec<SolverEntry> = Intents::<T>::iter()
			.filter_map(|(id, intent)| {
				match &intent.data {
					IntentData::Swap(swap) | IntentData::MatchFirstSwap { swap, .. } => {
						if intent.deadline.is_some_and(|deadline| deadline <= deadline_cutoff) {
							log::debug!(target: OCW_LOG_TARGET, "{LOG_PREFIX:?}: solver_intents(), swap intent {id:?} skipped: expires within the solver margin (deadline: {:?}, cutoff: {deadline_cutoff:?})", intent.deadline);
							return None;
						}
						let window_open =
							matches!(intent.data, IntentData::MatchFirstSwap { match_until, .. } if now < match_until);
						if window_open {
							// Fail-closed: without a reference price no counter-flow can be
							// recognised, so the intent waits out its window.
							let Some((reverse_rate, ed_in)) = Self::oracle_rate(swap.asset_out, swap.asset_in)
								.zip(T::RegistryHandler::existential_deposit(swap.asset_in))
							else {
								log::debug!(target: OCW_LOG_TARGET, "{LOG_PREFIX:?}: solver_intents(), match-first intent {id:?} withheld: no oracle rate or ED");
								return None;
							};
							let ed_in = ed_in.max(1);
							let kind = if swap.partial.is_partial() {
								Conditional::CappedPartial
							} else {
								Conditional::WholeAmount
							};
							conditional.insert(
								id,
								ConditionalOffer {
									kind,
									stored_remaining: swap.remaining(),
									reverse_rate,
									ed_in,
								},
							);
						}
						// The solver only knows plain swaps.
						let data = IntentData::Swap(swap.clone());
						Some((id, Intent { data, ..intent }, None))
					}
					IntentData::Dca(dca) => {
						// Period eligibility
						let next_eligible = dca.last_execution_block.saturating_add(dca.period);
						let early = current_block < next_eligible;
						if early && current_block.saturating_add(Self::dca_early_window(dca)) < next_eligible {
							log::debug!(target: OCW_LOG_TARGET, "{LOG_PREFIX:?}: solver_intents(), DCA intent {id:?} skipped: period not elapsed (current_block: {current_block}, next_eligible: {next_eligible})");
							return None;
						}
						// Budget sufficient for a trade
						if dca.remaining_budget < dca.amount_in {
							log::debug!(target: OCW_LOG_TARGET, "{:?}: solver_intents(), DCA intent {:?} skipped: insufficient budget (remaining: {}, required: {})",
								LOG_PREFIX, id, dca.remaining_budget, dca.amount_in);
							return None;
						}
						// Handed to the solver as an admission floor, not used to filter here: a hard
						// limit above `oracle_min` is still settleable when the market clears it.
						let floor = Self::compute_dca_oracle_limit(dca).map(|oracle_min| cmp::max(oracle_min, dca.amount_out));
						// Transform to Swap with hard limit for solver
						let swap = dca.to_swap_data(dca.amount_out);
						let transformed = Intent {
							data: IntentData::Swap(swap),
							deadline: intent.deadline,
							on_resolved: intent.on_resolved.clone(),
						};
						if early {
							// Fail-closed: no reference price, no early execution; it still fires at its slot.
							let Some(reverse_rate) = Self::oracle_rate(dca.asset_out, dca.asset_in) else {
								log::debug!(target: OCW_LOG_TARGET, "{LOG_PREFIX:?}: solver_intents(), DCA intent {id:?} not offered early: no oracle price");
								return None;
							};
							let ed_in = T::RegistryHandler::existential_deposit(dca.asset_in)?.max(1);
							conditional.insert(
								id,
								ConditionalOffer {
									kind: Conditional::WholeAmount,
									stored_remaining: dca.amount_in,
									reverse_rate,
									ed_in,
								},
							);
						}
						Some((id, transformed, floor))
					}
				}
			})
			.collect();
		Self::withhold_pinned_reserves(&mut intents);
		if !conditional.is_empty() {
			Self::apply_conditional_offers(&mut intents, &conditional);
		}
		intents.sort_by_key(|(id, _, _)| Reverse(*id));

		let limits = intents
			.iter()
			.filter_map(|(id, _, floor)| floor.map(|f| (*id, f)))
			.collect();
		let intents = intents.into_iter().map(|(id, intent, _)| (id, intent)).collect();
		(intents, limits)
	}

	/// Settlement moves each intent's input out of its owner's reserve, and one short move fails
	/// the whole strict solution. An intent whose reserve is pinned is withheld; an owner's older
	/// intents draw on the movable part first.
	fn withhold_pinned_reserves(intents: &mut Vec<SolverEntry>) {
		let mut movable: BTreeMap<(T::AccountId, AssetId), Balance> = BTreeMap::new();
		intents.sort_by_key(|(id, _, _)| *id);
		intents.retain(|(id, intent, _)| {
			let IntentData::Swap(swap) = &intent.data else {
				return true;
			};
			let Some(owner) = IntentOwner::<T>::get(id) else {
				return false;
			};
			let left = movable
				.entry((owner.clone(), swap.asset_in))
				.or_insert_with(|| T::MovableReserve::movable_reserve(swap.asset_in, &owner));
			match left.checked_sub(swap.remaining()) {
				Some(rest) => {
					*left = rest;
					true
				}
				None => {
					log::debug!(target: OCW_LOG_TARGET, "{LOG_PREFIX:?}: solver_intents(), intent {id:?} withheld: reserve is pinned (movable: {left}, required: {})", swap.remaining());
					false
				}
			}
		});
	}

	/// Withholds (or, for `CappedPartial`, caps the offered remaining of) every conditional
	/// intent that its share of fillable reverse-pair flow does not cover. Iterates to a fixpoint;
	/// if none is reached, every conditional intent is withheld.
	///
	/// A waiting intent's share is the fillable reverse-pair flow at its rate, less the same-side
	/// flow queued ahead of it: every plain swap, and every conditional one with a lower (older)
	/// id. Only intents whose limit clears the reference price count on either side.
	///
	/// Shortfalls below `ed_in` are ignored on both sides: the solver direct-matches a sub-ED
	/// excess without an AMM leg, so it is not a shortfall, and ignoring it is what makes the
	/// fixpoint reachable under integer rounding.
	fn apply_conditional_offers(intents: &mut Vec<SolverEntry>, conditional: &BTreeMap<IntentId, ConditionalOffer>) {
		type FlowKey = (AssetId, AssetId, FixedU128);

		let swap_of = |entry: &SolverEntry| match &entry.1.data {
			IntentData::Swap(s) => Some(s.clone()),
			_ => None,
		};
		let index: BTreeMap<IntentId, usize> = intents
			.iter()
			.enumerate()
			.filter(|(_, (id, _, _))| conditional.contains_key(id))
			.map(|(i, (id, _, _))| (*id, i))
			.collect();

		// Rates the waiting side is priced at, per directed pair.
		let mut rates: BTreeMap<(AssetId, AssetId), Vec<FixedU128>> = BTreeMap::new();
		for (id, offer) in conditional {
			if let Some(w) = index.get(id).and_then(|&i| swap_of(&intents[i])) {
				let pair_rates = rates.entry((w.asset_in, w.asset_out)).or_default();
				if !pair_rates.contains(&offer.reverse_rate) {
					pair_rates.push(offer.reverse_rate);
				}
			}
		}
		let rates_for = |asset_in: AssetId, asset_out: AssetId| -> Vec<FixedU128> {
			rates.get(&(asset_in, asset_out)).cloned().unwrap_or_default()
		};
		let reverse_flow = |o: &SwapData, rate: FixedU128| -> Balance {
			if rate.checked_mul_int(o.amount_in).is_some_and(|out| out >= o.amount_out) {
				rate.checked_mul_int(o.remaining()).unwrap_or(0)
			} else {
				0
			}
		};
		let queued_flow = |o: &SwapData, rate: FixedU128| -> Balance {
			if rate
				.checked_mul_int(o.amount_out)
				.is_some_and(|cost| cost <= o.amount_in)
			{
				o.remaining()
			} else {
				0
			}
		};

		// Plain swaps never change, so their queued flow is summed once. Reverse flow is kept
		// current as conditional intents are withheld or capped; balances are bounded by issuance,
		// so the saturating running sums never actually saturate.
		let mut plain_ahead: BTreeMap<FlowKey, Balance> = BTreeMap::new();
		let mut reverse: BTreeMap<FlowKey, Balance> = BTreeMap::new();
		for (id, intent, _) in intents.iter() {
			let IntentData::Swap(o) = &intent.data else { continue };
			for rate in rates_for(o.asset_out, o.asset_in) {
				let sum = reverse.entry((o.asset_out, o.asset_in, rate)).or_default();
				*sum = sum.saturating_add(reverse_flow(o, rate));
			}
			if !conditional.contains_key(id) {
				for rate in rates_for(o.asset_in, o.asset_out) {
					let sum = plain_ahead.entry((o.asset_in, o.asset_out, rate)).or_default();
					*sum = sum.saturating_add(queued_flow(o, rate));
				}
			}
		}

		let mut withheld: BTreeSet<IntentId> = BTreeSet::new();
		let mut converged = false;
		// Each changed round withholds an intent or shrinks an offer by at least ED; the bound
		// is a safety net. Offers only ever shrink, so a late change can under-offer for this
		// block but never over-offer.
		for _ in 0..(2 * conditional.len() + 2) {
			let mut changed = false;
			// Conditional flow queued ahead, built in id order as the round reaches each intent.
			let mut conditional_ahead: BTreeMap<FlowKey, Balance> = BTreeMap::new();
			for (&id, offer) in conditional {
				if withheld.contains(&id) {
					continue;
				}
				let Some(&i) = index.get(&id) else { continue };
				let Some(w) = swap_of(&intents[i]) else { continue };
				let key = (w.asset_in, w.asset_out, offer.reverse_rate);
				let (amount_in, offered_now) = (w.amount_in, w.remaining());
				let ahead = plain_ahead
					.get(&key)
					.copied()
					.unwrap_or(0)
					.saturating_add(conditional_ahead.get(&key).copied().unwrap_or(0));
				let coverage = reverse.get(&key).copied().unwrap_or(0).saturating_sub(ahead);

				let mut after = Some(w.clone());
				match offer.kind {
					Conditional::WholeAmount => {
						// Tolerance is ED(asset_in); tighten to ceil-rounded demand if an asset's ED is ever material.
						if amount_in.saturating_sub(coverage) >= offer.ed_in {
							log::debug!(target: OCW_LOG_TARGET, "{LOG_PREFIX:?}: solver_intents(), conditional intent {id:?} withheld: counter-flow {coverage} does not cover {amount_in}");
							after = None;
						}
					}
					Conditional::CappedPartial => {
						let cap = coverage.min(offer.stored_remaining);
						if cap < offer.ed_in {
							log::debug!(target: OCW_LOG_TARGET, "{LOG_PREFIX:?}: solver_intents(), conditional intent {id:?} withheld: counter-flow {coverage} below ED");
							after = None;
						} else if offered_now.saturating_sub(cap) >= offer.ed_in {
							// Solver-facing budget for this block; storage is untouched and
							// `resolve_swap_intent` recomputes `filled` from storage.
							let partial = Partial::Yes(amount_in.saturating_sub(cap));
							if let IntentData::Swap(view) = &mut intents[i].1.data {
								view.partial = partial;
							}
							after = after.map(|a| SwapData { partial, ..a });
							changed = true;
						}
					}
				}

				if after.is_none() {
					withheld.insert(id);
					changed = true;
				}
				if after.as_ref() != Some(&w) {
					for rate in rates_for(w.asset_out, w.asset_in) {
						if let Some(sum) = reverse.get_mut(&(w.asset_out, w.asset_in, rate)) {
							let now = after.as_ref().map_or(0, |a| reverse_flow(a, rate));
							*sum = sum.saturating_sub(reverse_flow(&w, rate)).saturating_add(now);
						}
					}
				}
				if let Some(a) = &after {
					for rate in rates_for(a.asset_in, a.asset_out) {
						let sum = conditional_ahead.entry((a.asset_in, a.asset_out, rate)).or_default();
						*sum = sum.saturating_add(queued_flow(a, rate));
					}
				}
			}
			if !changed {
				converged = true;
				break;
			}
		}
		if !converged {
			log::warn!(target: OCW_LOG_TARGET, "{LOG_PREFIX:?}: solver_intents(), conditional offers did not converge, withholding all {} conditional intents", conditional.len());
			withheld.extend(conditional.keys().copied());
		}
		intents.retain(|(id, _, _)| !withheld.contains(id));
	}

	/// Function validates if intent was resolved correctly
	pub fn validate_resolve(intent: &Intent, resolve: &IntentData) -> Result<(), DispatchError> {
		if let Some(deadline) = intent.deadline {
			log::debug!(target: OCW_LOG_TARGET, "{:?}: validate_resolve(), deadline: {:?}, now: {:?}", 
					LOG_PREFIX, deadline, T::TimestampProvider::now());

			ensure!(deadline > T::TimestampProvider::now(), Error::<T>::IntentExpired);
		}

		log::debug!(target: OCW_LOG_TARGET, "{:?}: validate_resolve(), orig_asset_in: {:?}, resolve_asset_in: {:?}", 
					LOG_PREFIX, intent.data.asset_in(), resolve.asset_in());
		ensure!(
			intent.data.asset_in() == resolve.asset_in(),
			Error::<T>::ResolveMismatch
		);

		log::debug!(target: OCW_LOG_TARGET, "{:?}: validate_resolve(), orig_asset_out: {:?}, resolve_asset_out: {:?}", 
					LOG_PREFIX, intent.data.asset_out(), resolve.asset_out());
		ensure!(
			intent.data.asset_out() == resolve.asset_out(),
			Error::<T>::ResolveMismatch
		);

		match intent.data {
			IntentData::Swap(_) | IntentData::MatchFirstSwap { .. } => {
				Self::validate_swap_intent_resolve(intent, resolve)?;
			}
			IntentData::Dca(ref dca) => {
				Self::validate_dca_intent_resolve(dca, resolve)?;
			}
		}

		Ok(())
	}

	fn validate_swap_intent_resolve(intent: &Intent, resolve: &IntentData) -> Result<(), DispatchError> {
		let Some(swap) = intent.data.swap() else {
			return Err(Error::<T>::ResolveMismatch.into());
		};
		let IntentData::Swap(ref resolve_swap) = resolve else {
			return Err(Error::<T>::ResolveMismatch.into());
		};

		log::debug!(target: OCW_LOG_TARGET, "{:?}: validate_swap_intent_resolve(), partial: {:?}, resolve.partial: {:?}",
			LOG_PREFIX, swap.partial, resolve_swap.partial);

		ensure!(
			swap.partial.is_partial() == resolve_swap.partial.is_partial(),
			Error::<T>::ResolveMismatch
		);

		let remaining = swap.remaining();

		if swap.partial.is_partial() {
			// Resolve amount must not exceed remaining
			ensure!(resolve_swap.amount_in <= remaining, Error::<T>::LimitViolation);

			if resolve_swap.amount_in == remaining {
				// Full fill of remaining — validate against original rate
				// pro_rata uses original amount_out/amount_in, so this check is correct
				let limit = intent.data.pro_rata(resolve).ok_or(Error::<T>::ArithmeticOverflow)?;

				log::debug!(target: OCW_LOG_TARGET, "{:?}: validate_swap_intent_resolve(), partial fully filling remaining={:?}, limit: {:?}, resolve.amount_out: {:?}",
					LOG_PREFIX, remaining, limit, resolve_swap.amount_out);

				ensure!(resolve_swap.amount_out >= limit, Error::<T>::LimitViolation);
			} else {
				// Partial fill — validate pro-rata minimum (uses original rate)
				let limit = intent.data.pro_rata(resolve).ok_or(Error::<T>::ArithmeticOverflow)?;

				log::debug!(target: OCW_LOG_TARGET, "{:?}: validate_swap_intent_resolve(), partial fill, remaining={:?}, resolve.amount_in: {:?}, limit: {:?}, resolve.amount_out: {:?}",
					LOG_PREFIX, remaining, resolve_swap.amount_in, limit, resolve_swap.amount_out);

				ensure!(resolve_swap.amount_out >= limit, Error::<T>::LimitViolation);
			}
		} else {
			log::debug!(target: OCW_LOG_TARGET, "{:?}: validate_swap_intent_resolve(), non-partial, amount_in: {:?}, resolve.amount_in: {:?}, amount_out: {:?}, resolve.amount_out: {:?}",
				LOG_PREFIX, swap.amount_in, resolve_swap.amount_in, swap.amount_out, resolve_swap.amount_out);

			ensure!(resolve_swap.amount_in == swap.amount_in, Error::<T>::LimitViolation);
			ensure!(resolve_swap.amount_out >= swap.amount_out, Error::<T>::LimitViolation);
		}

		Ok(())
	}

	/// Finalise a resolved intent: validate the resolution, update partial-fill
	/// state, unreserve any remainder, and emit the appropriate event.
	///
	/// `resolve.amount_out` is interpreted as the **net** amount that has
	/// already been paid out to the user by the caller (`pallet_ice`). The
	/// matched-volume protocol fee is a per-asset protocol charge settled by
	/// `pallet_ice`; it is not attributable to a single intent and is not
	/// reported here.
	pub fn intent_resolved(who: &T::AccountId, resolve: &ResolvedIntent) -> DispatchResult {
		let ResolvedIntent { id, data: resolve } = resolve;
		Intents::<T>::try_mutate_exists(id, |maybe_intent| {
			let intent = maybe_intent.as_mut().ok_or(Error::<T>::IntentNotFound)?;
			let owner = Self::intent_owner(id).ok_or(Error::<T>::IntentOwnerNotFound)?;

			ensure!(owner == *who, Error::<T>::InvalidOwner);

			Self::validate_resolve(intent, resolve)?;

			let (fully_resolved, is_dca) = match intent.data {
				IntentData::Swap(ref mut s) | IntentData::MatchFirstSwap { swap: ref mut s, .. } => {
					let IntentData::Swap(ref r) = resolve else {
						return Err(Error::<T>::ResolveMismatch.into());
					};
					(Self::resolve_swap_intent(s, r)?, false)
				}
				IntentData::Dca(ref mut dca) => (Self::resolve_dca_intent(&owner, dca)?, true),
			};

			if fully_resolved {
				// Unreserve any remaining reserved funds.
				// For swaps: submit_solution already moved the fill amount out of the reserve
				// before calling intent_resolved, so nothing remains to unreserve.
				// For DCA: remaining_budget tracks unspent reserved funds.
				let unreserve_amount = match intent.data {
					IntentData::Swap(_) | IntentData::MatchFirstSwap { .. } => 0,
					IntentData::Dca(ref dca) => dca.remaining_budget,
				};
				if !unreserve_amount.is_zero() {
					Self::unlock_funds(&owner, intent.data.asset_in(), unreserve_amount)?;
				}

				//NOTE: it's ok to `take`, intent will be removed from storage.
				if let Some(cb) = intent.on_resolved.take() {
					Self::queue_forward(&owner, *id, intent.data.asset_in(), resolve, cb);
				}

				*maybe_intent = None;
				IntentOwner::<T>::remove(id);
				AccountIntents::<T>::remove(&owner, id);
				AccountIntentCount::<T>::mutate_exists(&owner, |maybe_count| {
					let count = maybe_count.unwrap_or(0).saturating_sub(1);
					*maybe_count = if count > 0 { Some(count) } else { None };
				});

				if is_dca {
					Self::deposit_event(Event::DcaCompleted { id: *id });
				} else {
					Self::deposit_event(Event::IntentResolved {
						id: *id,
						amount_in: resolve.amount_in(),
						amount_out: resolve.amount_out(),
					});
				}
				return Ok(());
			}

			// Not fully resolved
			let asset_in = intent.data.asset_in();
			match intent.data {
				IntentData::Swap(_) | IntentData::MatchFirstSwap { .. } => {
					ensure!(intent.data.is_partial(), Error::<T>::LimitViolation);
					Self::deposit_event(Event::IntentResovedPartially {
						id: *id,
						amount_in: resolve.amount_in(),
						amount_out: resolve.amount_out(),
					});
				}
				IntentData::Dca(ref dca) => {
					let remaining_budget = dca.remaining_budget;
					// Fire the forward on every executed DCA trade — `clone`, not `take`,
					// so it fires again on the next trade. Carries this trade's fill amounts.
					if let Some(cb) = intent.on_resolved.clone() {
						Self::queue_forward(&owner, *id, asset_in, resolve, cb);
					}
					Self::deposit_event(Event::DcaTradeExecuted {
						id: *id,
						amount_in: resolve.amount_in(),
						amount_out: resolve.amount_out(),
						remaining_budget,
					});
				}
			}

			Ok(())
		})
	}

	/// Builds a `ForwardAction` from `on_resolved` plus this trade's resolved amounts and queues it
	/// for lazy EVM execution. A queue failure is surfaced as an event and never fails resolution.
	fn queue_forward(
		owner: &T::AccountId,
		id: IntentId,
		asset_in: AssetId,
		resolve: &IntentData,
		on_resolved: OnResolved,
	) {
		let OnResolved::Forward { contract, data } = on_resolved;
		let action = ForwardAction {
			contract,
			intent_id: id,
			asset_in,
			amount_in: resolve.amount_in(),
			asset_out: resolve.asset_out(),
			amount_out: resolve.amount_out(),
			data,
		};
		if let Err(e) = T::LazyExecutorHandler::queue(Source::ICE(id), owner.clone(), action) {
			Self::deposit_event(Event::FailedToQueueCallback { id, error: e });
		}
	}

	/// Updates the intent's partial fill state. Original `amount_in`/`amount_out` are immutable.
	/// Returns `true` if the intent is now fully resolved.
	fn resolve_swap_intent(intent: &mut SwapData, resolve: &SwapData) -> Result<bool, DispatchError> {
		match intent.partial {
			Partial::No => {
				// Non-partial: must resolve the full amount in one go
				ensure!(resolve.amount_in == intent.amount_in, Error::<T>::LimitViolation);
				Ok(true)
			}
			Partial::Yes(filled) => {
				let new_filled = filled
					.checked_add(resolve.amount_in)
					.ok_or(Error::<T>::ArithmeticOverflow)?;
				ensure!(new_filled <= intent.amount_in, Error::<T>::ArithmeticOverflow);

				intent.partial = Partial::Yes(new_filled);
				Ok(new_filled == intent.amount_in)
			}
		}
	}

	/// Resolves a DCA intent after a single trade execution.
	/// Returns `true` if the DCA is complete (budget exhausted).
	fn resolve_dca_intent(owner: &T::AccountId, dca: &mut DcaData) -> Result<bool, DispatchError> {
		let current_block: u32 = T::BlockNumberProvider::current_block_number()
			.try_into()
			.unwrap_or(u32::MAX);

		// Deduct per-trade amount from remaining budget
		dca.remaining_budget = dca
			.remaining_budget
			.checked_sub(dca.amount_in)
			.ok_or(Error::<T>::ArithmeticOverflow)?;

		// An early fill consumes the slot it ran ahead of; `max` keeps late fills from building a backlog.
		dca.last_execution_block = dca.last_execution_block.saturating_add(dca.period).max(current_block);

		// Rolling DCA: try to re-reserve one unit from free balance
		if dca.budget.is_none() {
			if T::Currency::reserve_named(&NAMED_RESERVE_ID, dca.asset_in, owner, dca.amount_in).is_ok() {
				dca.remaining_budget = dca.remaining_budget.saturating_add(dca.amount_in);
			} else {
				log::debug!(target: OCW_LOG_TARGET, "{:?}: resolve_dca_intent(), rolling DCA re-reserve failed for owner {:?}, asset: {:?}, amount: {:?} (insufficient free balance)",
					LOG_PREFIX, owner, dca.asset_in, dca.amount_in);
			}
		}

		// DCA complete if insufficient budget for another trade
		Ok(dca.remaining_budget < dca.amount_in)
	}

	/// Validates a DCA intent's resolution.
	///
	/// Enforces two floors on `resolve.amount_out`:
	/// 1. the user's hard limit (`dca.amount_out`)
	/// 2. the oracle-derived effective limit (`compute_dca_effective_limit`)
	///
	/// Enforcing the effective limit here — not only in the
	/// `get_valid_intents` pre-filter — prevents a malicious collator from
	/// bypassing the filter via a hand-crafted `submit_solution` (the call
	/// accepts `None` origin) and paying the user only the hard limit while
	/// the AMM yields closer to the oracle-derived price.
	fn validate_dca_intent_resolve(dca: &DcaData, resolve: &IntentData) -> Result<(), DispatchError> {
		// Period enforcement at resolve time. The `get_valid_intents`
		// pre-filter also gates on the period, but a malicious collator can
		// bypass it by hand-crafting a `submit_solution` (the call accepts
		// `None` origin) with the DCA transformed to a `Swap`. Mirror the
		// pre-filter gate here so an out-of-period trade is rejected.
		let current_block: u32 = T::BlockNumberProvider::current_block_number()
			.try_into()
			.unwrap_or(u32::MAX);
		let next_eligible = dca.last_execution_block.saturating_add(dca.period);
		ensure!(
			current_block.saturating_add(Self::dca_early_window(dca)) >= next_eligible,
			Error::<T>::IntentActive
		);
		// Resolve must spend exactly per-trade amount
		ensure!(resolve.amount_in() == dca.amount_in, Error::<T>::LimitViolation);
		// Hard limit check (always enforced regardless of oracle)
		ensure!(resolve.amount_out() >= dca.amount_out, Error::<T>::LimitViolation);
		// Oracle-derived slippage floor (defence against pre-filter bypass)
		let effective_limit = Self::compute_dca_effective_limit(dca);
		ensure!(resolve.amount_out() >= effective_limit, Error::<T>::LimitViolation);
		Ok(())
	}

	/// Computes surplus for score matching.
	/// For swap intents: delegates to `IntentData::surplus()`.
	/// For DCA intents: uses the hard limit (`amount_out`) — same value used in
	/// `get_valid_intents()` transform, ensuring OCW and on-chain produce identical scores.
	pub fn compute_surplus(intent: &Intent, resolve: &IntentData) -> Option<Balance> {
		intent.data.surplus(resolve)
	}

	/// Returns the effective minimum output for a DCA trade:
	/// the tighter (higher) of the oracle-based limit and the user's hard limit.
	pub fn compute_dca_effective_limit(dca: &DcaData) -> Balance {
		match Self::compute_dca_oracle_limit(dca) {
			Some(oracle_min) => cmp::max(oracle_min, dca.amount_out),
			None => dca.amount_out, // oracle unavailable → hard limit only
		}
	}

	/// Computes the oracle-based minimum output for a DCA trade.
	/// Returns None if oracle data is unavailable.
	fn compute_dca_oracle_limit(dca: &DcaData) -> Option<Balance> {
		let estimated_out = Self::oracle_rate(dca.asset_in, dca.asset_out)?.checked_mul_int(dca.amount_in)?;
		if estimated_out == 0 {
			return None;
		}
		let slippage_amount = dca.slippage.mul_floor(estimated_out);
		estimated_out.checked_sub(slippage_amount)
	}

	/// Reference `asset_out` per unit of `asset_in`. The oracle reports `n/d` = asset_in per
	/// asset_out, so the sell rate is `d/n`.
	fn oracle_rate(asset_in: AssetId, asset_out: AssetId) -> Option<FixedU128> {
		let price = T::OraclePriceProvider::get_price(asset_in, asset_out)?;
		FixedU128::checked_from_rational(price.d, price.n)
	}

	fn dca_early_window(dca: &DcaData) -> u32 {
		T::DcaEarlyWindow::get().min(dca.period / 2)
	}

	/// Function unlocks reserved `amount` of `asset_id` for `who`.
	#[inline(always)]
	pub fn unlock_funds(who: &T::AccountId, asset_id: AssetId, amount: Balance) -> DispatchResult {
		if !T::Currency::unreserve_named(&NAMED_RESERVE_ID, asset_id, who, amount).is_zero() {
			return Err(Error::<T>::InsufficientReservedBalance.into());
		}

		Ok(())
	}

	/// Function moves reserved `amount` of `asset_id` from `who` straight to `dest` as free balance.
	///
	/// Never routes the funds through `who`: for a bound erc20 the reserve account is the token
	/// sender, and an aave aToken prices its solvency walk on the sender. Unreserving to `who`
	/// first would make that walk the owner's - unbounded in their own aave footprint.
	#[inline(always)]
	pub fn move_locked_funds(
		who: &T::AccountId,
		dest: &T::AccountId,
		asset_id: AssetId,
		amount: Balance,
	) -> DispatchResult {
		let remaining = T::Currency::repatriate_reserved_named(
			&NAMED_RESERVE_ID,
			asset_id,
			who,
			dest,
			amount,
			BalanceStatus::Free,
		)?;
		if !remaining.is_zero() {
			return Err(Error::<T>::InsufficientReservedBalance.into());
		}

		Ok(())
	}
}

impl<T: Config> Pallet<T> {
	fn generate_new_intent_id(deadline: Moment) -> IntentId {
		// We deliberately overflow here, so if we , for some reason, hit to max value, we will start from 0 again
		// it is not an issue, we create new intent id together with created at timestamp, so it is not possible to create two intents with the same id
		let incremental_id = NextIncrementalId::<T>::mutate(|id| -> IncrementalIntentId {
			let current_id = *id;
			(*id, _) = id.overflowing_add(1);
			current_id
		});
		(deadline as u128) << 64 | incremental_id as u128
	}
}
