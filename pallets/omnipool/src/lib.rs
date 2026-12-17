// Copyright (C) 2020-2022  Intergalactic, Limited (GIB).
// SPDX-License-Identifier: Apache-2.0

// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
// 	http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! # Omnipool pallet
//!
//! Omnipool implementation
//!
//! ## Overview
//!
//! Omnipool is type of AMM where all assets are pooled together into one single pool.
//!
//! Each asset is internally paired with so called Hub Asset ( LRNA ). When a liquidity is provided, corresponding
//! amount of hub asset is minted. When a liquidity is removed, corresponding amount of hub asset is burned.
//!
//! Liquidity provider can provide any asset of their choice to the Omnipool and in return
//! they will receive pool shares for this single asset.
//!
//! The position is represented as a NFT token which stores the amount of shares distributed
//! and the price of the asset at the time of provision.
//!
//! For traders this means that they can benefit from non-fragmented liquidity.
//! They can send any token to the pool using the swap mechanism
//! and in return they will receive the token of their choice in the appropriate quantity.
//!
//! Omnipool is implemented with concrete Balance type: u128.
//!
//! ### Omnipool Hooks
//!
//! Omnipool pallet supports multiple hooks which are triggerred on certain operations:
//! - on_liquidity_changed - called when liquidity is added or removed from the pool
//! - on_trade - called when trade is executed
//! - on_trade_fee - called after successful trade with fee amount that can be taken out of the pool if needed.
//!
//! This is currently used to update on-chain oracle and in the circuit breaker.
//!
//! ## Terminology
//!
//! * **LP:**  liquidity provider
//! * **Position:**  a moment when LP added liquidity to the pool. It stores amount,shares and price at the time
//!   of provision
//! * **Hub Asset:** dedicated 'hub' token for trade executions (LRNA)
//! * **Native Asset:** governance token
//!
//! ## Assumptions
//!
//! Below are assumptions that must be held when using this pallet.
//!
//! * Initial liquidity of new token being added to Omnipool must be transferred manually to pool account prior to calling add_token.
//! * All tokens added to the pool must be first registered in Asset Registry.
//!
//! ## Interface
//!
//! ### Dispatchable Functions
//!
//! * `add_token` - Adds token to the pool. Initial liquidity must be transffered to pool account prior to calling add_token.
//! * `add_liquidity` - Adds liquidity of selected asset to the pool. Mints corresponding position NFT.
//! * `add_all_liquidity` - Add all liquidity of selected asset to the pool. Mints corresponding position NFT.
//! * `remove_liquidity` - Removes liquidity of selected position from the pool. Partial withdrawals are allowed.
//! * `remove_all_liquidity` - Removes all liquidity from a selected position.
//! * `sell` - Trades an asset in for asset out by selling given amount of asset in.
//! * `buy` - Trades an asset in for asset out by buying given amount of asset out.
//! * `set_asset_tradable_state` - Updates asset's tradable state with new flags. This allows/forbids asset operation such SELL,BUY,ADD or  REMOVE liquidtityy.
//! * `refund_refused_asset` - Refunds the initial liquidity amount sent to pool account prior to add_token if the token has been refused to be added.
//! * `sacrifice_position` - Destroys a position and position's shares become protocol's shares.
//! * `withdraw_protocol_liquidity` - Withdraws protocol's liquidity from the pool. Used to withdraw liquidity from sacrificed position.

#![cfg_attr(not(feature = "std"), no_std)]
#![allow(clippy::manual_inspect)]

use crate::traits::ShouldAllow;
use frame_support::pallet_prelude::{DispatchResult, Get};
use frame_support::require_transactional;
use frame_support::traits::{
	tokens::nonfungibles::{Create, Inspect, Mutate},
	Contains, ExistenceRequirement,
};
use frame_support::PalletId;
use frame_support::{ensure, transactional};
use frame_system::{ensure_signed, pallet_prelude::OriginFor};
use hydra_dx_math::ema::EmaPrice;
use hydra_dx_math::omnipool::apply_slip_fee_level;
use hydra_dx_math::omnipool::types::{AssetStateChange, BalanceUpdate, HubTradeSlipFees, SignedBalance, TradeSlipFees};
use hydradx_traits::fee::GetDynamicFee;
use hydradx_traits::registry::Inspect as RegistryInspect;
use orml_traits::MultiCurrency;
use pallet_broadcast::types::{Asset, Destination, ExecutionType, Fee};
use primitive_types::U256;
use scale_info::TypeInfo;
use sp_runtime::traits::{AccountIdConversion, AtLeast32BitUnsigned, One};
use sp_runtime::traits::{CheckedAdd, CheckedSub, Zero};
use sp_runtime::{ArithmeticError, DispatchError, FixedPointNumber, FixedU128, Permill};
use sp_std::prelude::*;

#[cfg(test)]
mod tests;

pub mod migration;
pub mod provider;
pub mod router_execution;
pub mod traits;
pub mod types;
pub mod weights;

use crate::traits::{AssetInfo, OmnipoolHooks};
use crate::types::{AssetReserveState, AssetState, Balance, Position, SlipFeeConfig, SlipFeeLevels, Tradability};
pub use pallet::*;
pub use weights::WeightInfo;

/// NFT class id type of provided nft implementation
pub type NFTCollectionIdOf<T> =
	<<T as Config>::NFTHandler as Inspect<<T as frame_system::Config>::AccountId>>::CollectionId;

#[frame_support::pallet]
pub mod pallet {
	use super::*;
	use crate::traits::{AssetInfo, ExternalPriceProvider, OmnipoolHooks};
	use crate::types::{Position, Price, Tradability};
	use codec::HasCompact;
	use frame_support::pallet_prelude::*;
	use frame_system::pallet_prelude::*;
	use hydra_dx_math::ema::EmaPrice;
	use hydra_dx_math::omnipool::types::BalanceUpdate;
	use hydradx_traits::fee::GetDynamicFee;
	use sp_runtime::ArithmeticError;

	const STORAGE_VERSION: StorageVersion = StorageVersion::new(2);

	#[pallet::pallet]
	#[pallet::storage_version(STORAGE_VERSION)]
	pub struct Pallet<T>(_);

	#[pallet::config]
	pub trait Config: frame_system::Config + pallet_broadcast::Config {
		/// Asset type.
		type AssetId: Member
			+ Parameter
			+ Default
			+ Copy
			+ Ord
			+ HasCompact
			+ MaybeSerializeDeserialize
			+ MaxEncodedLen
			+ TypeInfo
			+ Into<u32>;

		/// Multi currency mechanism
		type Currency: MultiCurrency<Self::AccountId, CurrencyId = Self::AssetId, Balance = Balance>;

		/// Origin that can add token, refund refused asset, withdraw protocol liquidity and set the weight of assets.
		type AuthorityOrigin: EnsureOrigin<Self::RuntimeOrigin>;

		/// Security origin that can set asset's tradability.
		type UpdateTradabilityOrigin: EnsureOrigin<Self::RuntimeOrigin>;

		/// Asset Registry mechanism - used to check if asset is correctly registered in asset registry
		type AssetRegistry: RegistryInspect<AssetId = Self::AssetId>;

		/// Native Asset ID
		#[pallet::constant]
		type HdxAssetId: Get<Self::AssetId>;

		/// Hub Asset ID
		#[pallet::constant]
		type HubAssetId: Get<Self::AssetId>;

		/// Dynamic fee support - returns (Asset Fee, Protocol Fee) for given asset
		type Fee: GetDynamicFee<(Self::AssetId, Balance), Fee = (Permill, Permill)>;

		/// Sells signed by these accounts pay only the base fee and no slip fee.
		type BaseFeeOnly: Contains<Self::AccountId>;

		/// Minimum withdrawal fee
		#[pallet::constant]
		type MinWithdrawalFee: Get<Permill>;

		/// Minimum trading limit
		#[pallet::constant]
		type MinimumTradingLimit: Get<Balance>;

		/// Minimum pool liquidity which can be added
		#[pallet::constant]
		type MinimumPoolLiquidity: Get<Balance>;

		/// Max fraction of asset reserve to sell in single transaction
		#[pallet::constant]
		type MaxInRatio: Get<u128>;

		/// Max fraction of asset reserve to buy in single transaction
		#[pallet::constant]
		type MaxOutRatio: Get<u128>;

		/// Position identifier type
		type PositionItemId: Member + Parameter + Default + Copy + HasCompact + AtLeast32BitUnsigned + MaxEncodedLen;

		/// Collection id type
		type CollectionId: TypeInfo + MaxEncodedLen;

		/// Non fungible class id
		#[pallet::constant]
		type NFTCollectionId: Get<NFTCollectionIdOf<Self>>;

		/// Non fungible handling - mint,burn, check owner
		type NFTHandler: Mutate<Self::AccountId>
			+ Create<Self::AccountId>
			+ Inspect<Self::AccountId, ItemId = Self::PositionItemId, CollectionId = Self::CollectionId>;

		/// Weight information for extrinsics in this pallet.
		type WeightInfo: WeightInfo;

		/// Hooks are actions executed on add_liquidity, sell or buy.
		type OmnipoolHooks: OmnipoolHooks<
			Self::RuntimeOrigin,
			Self::AccountId,
			Self::AssetId,
			Balance,
			Error = DispatchError,
		>;

		/// Safety mechanism when adding and removing liquidity. Determines how much price can change between spot price and oracle price.
		type PriceBarrier: ShouldAllow<Self::AccountId, Self::AssetId, EmaPrice>;

		/// Oracle price provider. Provides price for given asset. Used in remove liquidity to support calculation of dynamic withdrawal fee.
		type ExternalPriceOracle: ExternalPriceProvider<Self::AssetId, EmaPrice, Error = DispatchError>;

		#[pallet::constant]
		type BurnProtocolFee: Get<Permill>;
	}

	#[pallet::storage]
	/// State of an asset in the omnipool
	#[pallet::getter(fn assets)]
	pub type Assets<T: Config> = StorageMap<_, Blake2_128Concat, T::AssetId, AssetState<Balance>>;

	// LRNA is only allowed to be sold
	#[pallet::type_value]
	pub fn DefaultHubAssetTradability() -> Tradability {
		Tradability::SELL
	}

	#[pallet::storage]
	/// Tradable state of hub asset.
	pub(super) type HubAssetTradability<T: Config> =
		StorageValue<_, Tradability, ValueQuery, DefaultHubAssetTradability>;

	#[pallet::storage]
	/// LP positions. Maps NFT instance id to corresponding position
	#[pallet::getter(fn positions)]
	pub(super) type Positions<T: Config> =
		StorageMap<_, Blake2_128Concat, T::PositionItemId, Position<Balance, T::AssetId>>;

	#[pallet::storage]
	#[pallet::getter(fn next_position_id)]
	/// Position ids sequencer
	pub(super) type NextPositionId<T: Config> = StorageValue<_, T::PositionItemId, ValueQuery>;

	/// Global slip fee configuration.
	/// `None` = slip fees disabled (default). `Some(config)` = enabled.
	/// Set via `set_slip_fee` extrinsic (governance).
	#[pallet::storage]
	pub type SlipFee<T: Config> = StorageValue<_, SlipFeeConfig, OptionQuery>;

	/// Snapshot of each asset's hub_reserve at the start of the current block.
	/// Lazily populated on first trade per asset per block, cleared in on_finalize.
	#[pallet::storage]
	pub type SlipFeeHubReserveAtBlockStart<T: Config> =
		StorageMap<_, Blake2_128Concat, T::AssetId, Balance, OptionQuery>;

	/// Cumulative net hub asset delta per asset in the current block.
	/// Negative = net hub asset outflow, positive = net hub asset inflow.
	/// Cleared in on_finalize.
	#[pallet::storage]
	pub type SlipFeeDelta<T: Config> = StorageMap<_, Blake2_128Concat, T::AssetId, SignedBalance, ValueQuery>;

	/// Slip fee levels per asset. Only non-default levels are stored.
	#[pallet::storage]
	pub type SlipFeeLevel<T: Config> = StorageMap<_, Blake2_128Concat, T::AssetId, SlipFeeLevels, ValueQuery>;

	#[pallet::event]
	#[pallet::generate_deposit(pub(crate) fn deposit_event)]
	pub enum Event<T: Config> {
		/// An asset was added to Omnipool
		TokenAdded {
			asset_id: T::AssetId,
			initial_amount: Balance,
			initial_price: Price,
		},
		/// An asset was removed from Omnipool
		TokenRemoved {
			asset_id: T::AssetId,
			amount: Balance,
			hub_withdrawn: Balance,
		},
		/// Liquidity of an asset was added to Omnipool.
		LiquidityAdded {
			who: T::AccountId,
			asset_id: T::AssetId,
			amount: Balance,
			position_id: T::PositionItemId,
		},
		/// Liquidity of an asset was removed from Omnipool.
		LiquidityRemoved {
			who: T::AccountId,
			position_id: T::PositionItemId,
			asset_id: T::AssetId,
			shares_removed: Balance,
			fee: FixedU128,
		},
		/// PRotocol Liquidity was removed from Omnipool.
		ProtocolLiquidityRemoved {
			who: T::AccountId,
			asset_id: T::AssetId,
			amount: Balance,
			hub_amount: Balance,
			shares_removed: Balance,
		},
		/// Sell trade executed.
		/// Deprecated. Replaced by pallet_broadcast::Swapped
		// TODO: remove when completely migrated to new Swapped event
		SellExecuted {
			who: T::AccountId,
			asset_in: T::AssetId,
			asset_out: T::AssetId,
			amount_in: Balance,
			amount_out: Balance,
			hub_amount_in: Balance,
			hub_amount_out: Balance,
			asset_fee_amount: Balance,
			protocol_fee_amount: Balance,
		},
		/// Buy trade executed.
		/// Deprecated. Replaced by pallet_broadcast::Swapped
		// TODO: remove when completely migrated to new Swapped event
		BuyExecuted {
			who: T::AccountId,
			asset_in: T::AssetId,
			asset_out: T::AssetId,
			amount_in: Balance,
			amount_out: Balance,
			hub_amount_in: Balance,
			hub_amount_out: Balance,
			asset_fee_amount: Balance,
			protocol_fee_amount: Balance,
		},
		/// LP Position was created and NFT instance minted.
		PositionCreated {
			position_id: T::PositionItemId,
			owner: T::AccountId,
			asset: T::AssetId,
			amount: Balance,
			shares: Balance,
			price: Price,
		},
		/// LP Position was destroyed and NFT instance burned.
		PositionDestroyed {
			position_id: T::PositionItemId,
			owner: T::AccountId,
		},
		/// LP Position was updated.
		PositionUpdated {
			position_id: T::PositionItemId,
			owner: T::AccountId,
			asset: T::AssetId,
			amount: Balance,
			shares: Balance,
			price: Price,
		},
		/// Asset's tradable state has been updated.
		TradableStateUpdated { asset_id: T::AssetId, state: Tradability },

		/// Amount has been refunded for asset which has not been accepted to add to omnipool.
		AssetRefunded {
			asset_id: T::AssetId,
			amount: Balance,
			recipient: T::AccountId,
		},

		/// Asset's weight cap has been updated.
		AssetWeightCapUpdated { asset_id: T::AssetId, cap: Permill },

		/// Slip fee configuration was updated.
		SlipFeeSet { slip_fee: Option<SlipFeeConfig> },

		/// Slip fee level of an asset was updated.
		AssetSlipFeeLevelSet {
			asset_id: T::AssetId,
			level_in: u8,
			level_out: u8,
		},
	}

	#[pallet::error]
	#[cfg_attr(test, derive(PartialEq, Eq))]
	pub enum Error<T> {
		/// Balance too low
		InsufficientBalance,
		/// Asset is already in omnipool
		AssetAlreadyAdded,
		/// Asset is not in omnipool
		AssetNotFound,
		/// Failed to add token to Omnipool due to insufficient initial liquidity.
		MissingBalance,
		/// Invalid initial asset price.
		InvalidInitialAssetPrice,
		/// Slippage protection - minimum limit has not been reached.
		BuyLimitNotReached,
		/// Slippage protection - maximum limit has been exceeded.
		SellLimitExceeded,
		/// Position has not been found.
		PositionNotFound,
		/// Insufficient shares in position
		InsufficientShares,
		/// Asset is not allowed to be traded.
		NotAllowed,
		/// Signed account is not owner of position instance.
		Forbidden,
		/// Asset weight cap has been exceeded.
		AssetWeightCapExceeded,
		/// Asset is not registered in asset registry
		AssetNotRegistered,
		/// Provided liquidity is below minimum allowed limit
		InsufficientLiquidity,
		/// Traded amount is below minimum allowed limit
		InsufficientTradingAmount,
		/// Sell or buy with same asset ids is not allowed.
		SameAssetTradeNotAllowed,
		/// Hub asset reserve update after trade resulted in unexpected Decrease.
		HubAssetUpdateError,
		/// Amount of shares provided cannot be 0.
		InvalidSharesAmount,
		/// Hub asset is only allowed to be sold.
		InvalidHubAssetTradableState,
		/// Asset is not allowed to be refunded.
		AssetRefundNotAllowed,
		/// Max fraction of asset to buy has been exceeded.
		MaxOutRatioExceeded,
		/// Max fraction of asset to sell has been exceeded.
		MaxInRatioExceeded,
		/// Max allowed price difference has been exceeded.
		PriceDifferenceTooHigh,
		/// Invalid oracle price - division by zero.
		InvalidOraclePrice,
		/// Failed to calculate withdrawal fee.
		InvalidWithdrawalFee,
		/// More than allowed amount of fee has been transferred.
		FeeOverdraft,
		/// Token cannot be removed from Omnipool due to shares still owned by other users.
		SharesRemaining,
		/// Token cannot be removed from Omnipool because asset is not frozen.
		AssetNotFrozen,
		/// Calculated amount out from sell trade is zero.
		ZeroAmountOut,
		/// Existential deposit of asset is not available.
		ExistentialDepositNotAvailable,
		/// Slippage protection
		SlippageLimit,
		/// Extra protocol fee has not been consumed.
		ProtocolFeeNotConsumed,
		/// Slip fee configuration exceeds the allowed maximum (50%).
		MaxSlipFeeTooHigh,
		/// Invariant check failed inside a trade or liquidity operation.
		InvariantError,
		/// Hub asset free balance in the protocol account is less than the sum of recorded
		/// asset hub reserves. Indicates corrupted hub-asset accounting; should never happen.
		InvalidOmnipoolHubReserve,
	}

	#[pallet::call]
	impl<T: Config> Pallet<T> {
		/// Add new token to omnipool in quantity `amount` at price `initial_price`
		///
		/// Initial liquidity must be transferred to pool's account for this new token manually prior to calling `add_token`.
		///
		/// Initial liquidity is pool's account balance of the token.
		///
		/// Position NFT token is minted for `position_owner`.
		///
		/// Parameters:
		/// - `asset`: The identifier of the new asset added to the pool. Must be registered in Asset registry
		/// - `initial_price`: Initial price
		/// - `position_owner`: account id for which share are distributed in form on NFT
		/// - `weight_cap`: asset weight cap
		///
		/// Emits `TokenAdded` event when successful.
		///
		#[pallet::call_index(1)]
		#[pallet::weight(<T as Config>::WeightInfo::add_token().saturating_add(T::OmnipoolHooks::on_liquidity_changed_weight()))]
		#[transactional]
		pub fn add_token(
			origin: OriginFor<T>,
			asset: T::AssetId,
			initial_price: Price,
			weight_cap: Permill,
			position_owner: T::AccountId,
		) -> DispatchResult {
			T::AuthorityOrigin::ensure_origin(origin.clone())?;

			ensure!(!Assets::<T>::contains_key(asset), Error::<T>::AssetAlreadyAdded);

			ensure!(T::AssetRegistry::exists(asset), Error::<T>::AssetNotRegistered);

			ensure!(initial_price > FixedU128::zero(), Error::<T>::InvalidInitialAssetPrice);

			// ensure collection is created, we can simply ignore the error if it was already created.
			let _ = T::NFTHandler::create_collection(
				&T::NFTCollectionId::get(),
				&Self::protocol_account(),
				&Self::protocol_account(),
			);

			let amount = T::Currency::free_balance(asset, &Self::protocol_account());

			let ed = T::AssetRegistry::existential_deposit(asset).ok_or(Error::<T>::ExistentialDepositNotAvailable)?;
			let minimum_pool_liquidity = ed.saturating_mul(20);

			ensure!(ed > 0 && amount >= minimum_pool_liquidity, Error::<T>::MissingBalance);

			let hub_reserve = initial_price.checked_mul_int(amount).ok_or(ArithmeticError::Overflow)?;

			// Initial state of asset
			let state = AssetState::<Balance> {
				hub_reserve,
				shares: amount,
				protocol_shares: Balance::zero(),
				cap: FixedU128::from(weight_cap).into_inner(),
				tradable: Tradability::default(),
			};

			let lp_position = Position::<Balance, T::AssetId> {
				asset_id: asset,
				amount,
				shares: amount,
				price: (initial_price.into_inner(), FixedU128::DIV),
			};

			let instance_id = Self::create_and_mint_position_instance(&position_owner)?;

			<Positions<T>>::insert(instance_id, lp_position);

			Self::deposit_event(Event::PositionCreated {
				position_id: instance_id,
				owner: position_owner,
				asset,
				amount,
				shares: amount,
				price: initial_price,
			});

			let delta_hub_reserve = BalanceUpdate::Increase(hub_reserve);
			Self::update_hub_asset_liquidity(&delta_hub_reserve)?;

			let reserve = T::Currency::free_balance(asset, &Self::protocol_account());

			let reserve_state: AssetReserveState<_> = (state.clone(), reserve).into();
			let changes = AssetStateChange {
				delta_hub_reserve,
				delta_reserve: BalanceUpdate::Increase(reserve),
				delta_shares: BalanceUpdate::Increase(amount),
				delta_protocol_shares: BalanceUpdate::Increase(Balance::zero()),
				..Default::default()
			};
			T::OmnipoolHooks::on_liquidity_changed(
				origin,
				AssetInfo::new(asset, &AssetReserveState::default(), &reserve_state, &changes, false),
			)?;

			// We need to call this to ensure that the fee is calculated correctly
			// Although we dont need, but we need the fee to update.
			let _ = T::Fee::get_and_store((asset, reserve));

			<Assets<T>>::insert(asset, state);

			Self::deposit_event(Event::TokenAdded {
				asset_id: asset,
				initial_amount: amount,
				initial_price,
			});

			Ok(())
		}

		/// Add liquidity of asset `asset` in quantity `amount` to Omnipool
		///
		/// `add_liquidity` adds specified asset amount to Omnipool and in exchange gives the origin
		/// corresponding shares amount in form of NFT at current price.
		///
		/// Asset's tradable state must contain ADD_LIQUIDITY flag, otherwise `NotAllowed` error is returned.
		///
		/// NFT is minted using NTFHandler which implements non-fungibles traits from frame_support.
		///
		/// Asset weight cap must be respected, otherwise `AssetWeightExceeded` error is returned.
		/// Asset weight is ratio between new HubAsset reserve and total reserve of Hub asset in Omnipool.
		///
		/// Add liquidity fails if price difference between spot price and oracle price is higher than allowed by `PriceBarrier`.
		///
		/// Parameters:
		/// - `asset`: The identifier of the new asset added to the pool. Must be already in the pool
		/// - `amount`: Amount of asset added to omnipool
		///
		/// Emits `LiquidityAdded` event when successful.
		///
		#[pallet::call_index(2)]
		#[pallet::weight(<T as Config>::WeightInfo::add_liquidity()
			.saturating_add(T::OmnipoolHooks::on_liquidity_changed_weight()
			.saturating_add(T::ExternalPriceOracle::get_price_weight()))
		)]
		#[transactional]
		pub fn add_liquidity(origin: OriginFor<T>, asset: T::AssetId, amount: Balance) -> DispatchResult {
			Self::add_liquidity_with_limit(origin, asset, amount, Balance::MIN)
		}

		/// Add liquidity of asset `asset` in quantity `amount` to Omnipool.
		///
		/// Limit protection is applied.
		///
		/// `add_liquidity` adds specified asset amount to Omnipool and in exchange gives the origin
		/// corresponding shares amount in form of NFT at current price.
		///
		/// Asset's tradable state must contain ADD_LIQUIDITY flag, otherwise `NotAllowed` error is returned.
		///
		/// NFT is minted using NTFHandler which implements non-fungibles traits from frame_support.
		///
		/// Asset weight cap must be respected, otherwise `AssetWeightExceeded` error is returned.
		/// Asset weight is ratio between new HubAsset reserve and total reserve of Hub asset in Omnipool.
		///
		/// Add liquidity fails if price difference between spot price and oracle price is higher than allowed by `PriceBarrier`.
		///
		/// Parameters:
		/// - `asset`: The identifier of the new asset added to the pool. Must be already in the pool
		/// - `amount`: Amount of asset added to omnipool
		/// - `min_shares_limit`: The min amount of delta share asset the user should receive in the position
		///
		/// Emits `LiquidityAdded` event when successful.
		///
		#[pallet::call_index(13)]
		#[pallet::weight(<T as Config>::WeightInfo::add_liquidity()
		.saturating_add(T::OmnipoolHooks::on_liquidity_changed_weight()
		.saturating_add(T::ExternalPriceOracle::get_price_weight()))
		)]
		#[transactional]
		pub fn add_liquidity_with_limit(
			origin: OriginFor<T>,
			asset: T::AssetId,
			amount: Balance,
			min_shares_limit: Balance,
		) -> DispatchResult {
			let _ = Self::do_add_liquidity(origin, asset, amount, min_shares_limit)?;

			Ok(())
		}

		/// Add all available liquidity of asset `asset` to Omnipool.
		///
		/// Deposits the caller's entire free balance of `asset`. Equivalent to calling
		/// `do_add_liquidity` with `amount = free_balance(asset)`.
		///
		/// Asset's tradable state must contain ADD_LIQUIDITY flag, otherwise `NotAllowed` error is returned.
		///
		/// NFT is minted using NTFHandler which implements non-fungibles traits from frame_support.
		///
		/// Asset weight cap must be respected, otherwise `AssetWeightExceeded` error is returned.
		/// Asset weight is ratio between new HubAsset reserve and total reserve of Hub asset in Omnipool.
		///
		/// Fails if price difference between spot price and oracle price is higher than allowed by `PriceBarrier`.
		///
		/// Parameters:
		/// - `asset`: The identifier of the asset to add. Must already be in the pool.
		/// - `min_shares_limit`: The minimum amount of shares the caller expects to receive in the position.
		///
		/// Emits `LiquidityAdded` event when successful.
		///
		#[pallet::call_index(17)]
		#[pallet::weight(<T as Config>::WeightInfo::add_all_liquidity()
		.saturating_add(T::OmnipoolHooks::on_liquidity_changed_weight()
		.saturating_add(T::ExternalPriceOracle::get_price_weight()))
		)]
		#[transactional]
		pub fn add_all_liquidity(origin: OriginFor<T>, asset: T::AssetId, min_shares_limit: Balance) -> DispatchResult {
			let who = ensure_signed(origin.clone())?;

			let amount = T::Currency::free_balance(asset, &who);

			ensure!(amount > Balance::zero(), Error::<T>::InsufficientBalance);

			let _ = Self::do_add_liquidity(origin, asset, amount, min_shares_limit)?;

			Ok(())
		}

		/// Remove liquidity of asset `asset` in quantity `amount` from Omnipool
		///
		/// `remove_liquidity` removes specified shares amount from given PositionId (NFT instance).
		///
		/// Asset's tradable state must contain REMOVE_LIQUIDITY flag, otherwise `NotAllowed` error is returned.
		///
		/// if all shares from given position are removed, position is destroyed and NFT is burned.
		///
		/// Remove liquidity fails if price difference between spot price and oracle price is higher than allowed by `PriceBarrier`.
		///
		/// Dynamic withdrawal fee is applied if withdrawal is not safe. It is calculated using spot price and external price oracle.
		/// Withdrawal is considered safe when trading is disabled.
		///
		/// Parameters:
		/// - `position_id`: The identifier of position which liquidity is removed from.
		/// - `amount`: Amount of shares removed from omnipool
		///
		/// Emits `LiquidityRemoved` event when successful.
		///
		#[pallet::call_index(3)]
		#[pallet::weight(<T as Config>::WeightInfo::remove_liquidity().saturating_add(T::OmnipoolHooks::on_liquidity_changed_weight()))]
		#[transactional]
		pub fn remove_liquidity(
			origin: OriginFor<T>,
			position_id: T::PositionItemId,
			amount: Balance,
		) -> DispatchResult {
			Self::remove_liquidity_with_limit(origin, position_id, amount, Balance::MIN)
		}

		/// Remove liquidity of asset `asset` in quantity `amount` from Omnipool
		///
		/// Limit protection is applied.
		///
		/// `remove_liquidity` removes specified shares amount from given PositionId (NFT instance).
		///
		/// Asset's tradable state must contain REMOVE_LIQUIDITY flag, otherwise `NotAllowed` error is returned.
		///
		/// if all shares from given position are removed, position is destroyed and NFT is burned.
		///
		/// Remove liquidity fails if price difference between spot price and oracle price is higher than allowed by `PriceBarrier`.
		///
		/// Dynamic withdrawal fee is applied if withdrawal is not safe. It is calculated using spot price and external price oracle.
		/// Withdrawal is considered safe when trading is disabled.
		///
		/// Parameters:
		/// - `position_id`: The identifier of position which liquidity is removed from.
		/// - `amount`: Amount of shares removed from omnipool
		/// - `min_limit`: The min amount of asset to be removed for the user
		///
		/// Emits `LiquidityRemoved` event when successful.
		///
		#[pallet::call_index(14)]
		#[pallet::weight(<T as Config>::WeightInfo::remove_liquidity().saturating_add(T::OmnipoolHooks::on_liquidity_changed_weight()))]
		#[transactional]
		pub fn remove_liquidity_with_limit(
			origin: OriginFor<T>,
			position_id: T::PositionItemId,
			amount: Balance,
			min_limit: Balance,
		) -> DispatchResult {
			Self::do_remove_liquidity(origin, position_id, amount, min_limit)?;
			Ok(())
		}

		/// Remove all liquidity from position
		///
		/// Limit protection is applied.
		///
		/// `remove_all_liquidity` removes all shares amount from given PositionId (NFT instance).
		///
		/// Asset's tradable state must contain REMOVE_LIQUIDITY flag, otherwise `NotAllowed` error is returned.
		///
		/// if all shares from given position are removed, position is destroyed and NFT is burned.
		///
		/// Remove all liquidity fails if price difference between spot price and oracle price is higher than allowed by `PriceBarrier`.
		///
		/// Dynamic withdrawal fee is applied if withdrawal is not safe. It is calculated using spot price and external price oracle.
		/// Withdrawal is considered safe when trading is disabled.
		///
		/// Parameters:
		/// - `position_id`: The identifier of position which liquidity is entirely removed from.
		///
		/// Emits `LiquidityRemoved` event when successful.
		///
		#[pallet::call_index(15)]
		#[pallet::weight(<T as Config>::WeightInfo::remove_all_liquidity().saturating_add(T::OmnipoolHooks::on_liquidity_changed_weight()))]
		#[transactional]
		pub fn remove_all_liquidity(
			origin: OriginFor<T>,
			position_id: T::PositionItemId,
			min_limit: Balance,
		) -> DispatchResult {
			let position = Positions::<T>::get(position_id).ok_or(Error::<T>::PositionNotFound)?;

			Self::remove_liquidity_with_limit(origin, position_id, position.shares, min_limit)?;

			Ok(())
		}

		/// Sacrifice LP position in favor of pool.
		///
		/// A position is destroyed and liquidity owned by LP becomes pool owned liquidity.
		///
		/// Only owner of position can perform this action.
		///
		/// Emits `PositionDestroyed`.
		#[pallet::call_index(4)]
		#[pallet::weight(<T as Config>::WeightInfo::sacrifice_position())]
		#[transactional]
		pub fn sacrifice_position(origin: OriginFor<T>, position_id: T::PositionItemId) -> DispatchResult {
			let who = ensure_signed(origin)?;

			let position = Positions::<T>::get(position_id).ok_or(Error::<T>::PositionNotFound)?;

			ensure!(
				T::NFTHandler::owner(&T::NFTCollectionId::get(), &position_id) == Some(who.clone()),
				Error::<T>::Forbidden
			);

			Assets::<T>::try_mutate(position.asset_id, |maybe_asset| -> DispatchResult {
				let asset_state = maybe_asset.as_mut().ok_or(Error::<T>::AssetNotFound)?;

				asset_state.protocol_shares = asset_state
					.protocol_shares
					.checked_add(position.shares)
					.ok_or(ArithmeticError::Overflow)?;

				Ok(())
			})?;

			// Destroy position and burn NFT
			<Positions<T>>::remove(position_id);
			T::NFTHandler::burn(&T::NFTCollectionId::get(), &position_id, Some(&who))?;

			Self::deposit_event(Event::PositionDestroyed {
				position_id,
				owner: who,
			});

			Ok(())
		}

		/// Execute a swap of `asset_in` for `asset_out`.
		///
		/// Price is determined by the Omnipool.
		///
		/// Hub asset is traded separately.
		///
		/// Asset's tradable states must contain SELL flag for asset_in and BUY flag for asset_out, otherwise `NotAllowed` error is returned.
		///
		/// Sells signed by `T::BaseFeeOnly` accounts pay only the base fee and no slip fee.
		///
		/// Parameters:
		/// - `asset_in`: ID of asset sold to the pool
		/// - `asset_out`: ID of asset bought from the pool
		/// - `amount`: Amount of asset sold
		/// - `min_buy_amount`: Minimum amount required to receive
		///
		/// Emits `SellExecuted` event when successful. Deprecated.
		/// Emits `pallet_broadcast::Swapped` event when successful.
		///
		#[pallet::call_index(5)]
		#[pallet::weight(<T as Config>::WeightInfo::sell()
			.saturating_add(T::OmnipoolHooks::on_trade_weight())
			.saturating_add(T::OmnipoolHooks::on_liquidity_changed_weight())
		)]
		#[transactional]
		pub fn sell(
			origin: OriginFor<T>,
			asset_in: T::AssetId,
			asset_out: T::AssetId,
			amount: Balance,
			min_buy_amount: Balance,
		) -> DispatchResult {
			let who = ensure_signed(origin.clone())?;

			ensure!(asset_in != asset_out, Error::<T>::SameAssetTradeNotAllowed);

			ensure!(
				amount >= T::MinimumTradingLimit::get(),
				Error::<T>::InsufficientTradingAmount
			);

			ensure!(
				T::Currency::ensure_can_withdraw(asset_in, &who, amount).is_ok(),
				Error::<T>::InsufficientBalance
			);

			// Special handling when one of the asset is Hub Asset
			// Math is simplified and asset_in is actually part of asset_out state in this case
			if asset_in == T::HubAssetId::get() {
				return Self::sell_hub_asset(origin, &who, asset_out, amount, min_buy_amount);
			}

			if asset_out == T::HubAssetId::get() {
				return Self::sell_asset_for_hub_asset(&who, asset_in, amount, min_buy_amount);
			}

			let asset_in_state = Self::load_asset_state(asset_in)?;
			let asset_out_state = Self::load_asset_state(asset_out)?;

			let hub_balance_excluding_swap_assets =
				Self::hub_balance_excluding_swap_assets(asset_in, &asset_in_state, asset_out, &asset_out_state)?;

			ensure!(
				Self::allow_assets(&asset_in_state, &asset_out_state),
				Error::<T>::NotAllowed
			);

			ensure!(
				amount
					<= asset_in_state
						.reserve
						.checked_div(T::MaxInRatio::get())
						.ok_or(ArithmeticError::DivisionByZero)?, // Note: this can only fail if MaxInRatio is zero.
				Error::<T>::MaxInRatioExceeded
			);

			let (asset_fee, _) = T::Fee::get_and_store((asset_out, asset_out_state.reserve));
			let (_, protocol_fee) = T::Fee::get_and_store((asset_in, asset_in_state.reserve));

			let slip = Self::load_trade_slip_fees(
				asset_in,
				asset_in_state.hub_reserve,
				asset_out,
				asset_out_state.hub_reserve,
			);

			let (asset_fee, protocol_fee, slip) = if T::BaseFeeOnly::contains(&who) {
				let (base_asset_fee, _) = T::Fee::get_base((asset_out, asset_out_state.reserve));
				let (_, base_protocol_fee) = T::Fee::get_base((asset_in, asset_in_state.reserve));
				(base_asset_fee, base_protocol_fee, None)
			} else {
				(asset_fee, protocol_fee, slip)
			};

			let state_changes = hydra_dx_math::omnipool::calculate_sell_state_changes(
				&(&asset_in_state).into(),
				&(&asset_out_state).into(),
				amount,
				asset_fee,
				protocol_fee,
				T::BurnProtocolFee::get(),
				slip.as_ref(),
			)
			.ok_or(ArithmeticError::Overflow)?;

			ensure!(
				*state_changes.asset_out.delta_reserve > Balance::zero(),
				Error::<T>::ZeroAmountOut
			);
			ensure!(
				*state_changes.asset_out.delta_reserve >= min_buy_amount,
				Error::<T>::BuyLimitNotReached
			);
			ensure!(
				*state_changes.asset_out.delta_reserve
					<= asset_out_state
						.reserve
						.checked_div(T::MaxOutRatio::get())
						.ok_or(ArithmeticError::DivisionByZero)?, // Note: let's be safe. this can only fail if MaxOutRatio is zero.
				Error::<T>::MaxOutRatioExceeded
			);

			let (taken_fee, trade_fees) = Self::process_trade_fee(&who, asset_out, state_changes.fee.asset_fee)?;
			let state_changes = state_changes.account_for_fee_taken(taken_fee);

			let new_asset_in_state = asset_in_state
				.delta_update(&state_changes.asset_in)
				.ok_or(ArithmeticError::Overflow)?;
			let new_asset_out_state = asset_out_state
				.delta_update(&state_changes.asset_out)
				.ok_or(ArithmeticError::Overflow)?;

			debug_assert_eq!(
				*state_changes.asset_in.delta_reserve, amount,
				"delta_reserve_in is not equal to given amount in"
			);

			debug_assert_eq!(
				*state_changes.asset_in.extra_hub_reserve_amount,
				Balance::zero(),
				"Extra new minted hub amount for asset in is not zero!"
			);
			debug_assert_eq!(
				(*state_changes.asset_in.delta_hub_reserve).saturating_sub(state_changes.fee.protocol_fee),
				*state_changes.asset_out.delta_hub_reserve,
				"Burned Hub asset amount of IN subpool - protocol fee != hub asset amount minted of OUT subpool"
			);

			T::Currency::transfer(
				asset_in,
				&who,
				&Self::protocol_account(),
				*state_changes.asset_in.delta_reserve,
				ExistenceRequirement::AllowDeath,
			)?;
			T::Currency::transfer(
				asset_out,
				&Self::protocol_account(),
				&who,
				*state_changes.asset_out.delta_reserve,
				ExistenceRequirement::AllowDeath,
			)?;

			// Hub liquidity update - calculate how much to mint or to burn
			// Calculate the difference between in and out, so we make only one call to burn or mint.
			let delta_hub_asset = state_changes
				.asset_in
				.total_delta_hub_reserve()
				.merge(state_changes.asset_out.total_delta_hub_reserve())
				.ok_or(ArithmeticError::Overflow)?;

			Self::update_hub_asset_liquidity(&delta_hub_asset)?;

			// Callback hook info
			let info_in: AssetInfo<T::AssetId, Balance> = AssetInfo::new(
				asset_in,
				&asset_in_state,
				&new_asset_in_state,
				&state_changes.asset_in,
				false,
			);

			let info_out: AssetInfo<T::AssetId, Balance> = AssetInfo::new(
				asset_out,
				&asset_out_state,
				&new_asset_out_state,
				&state_changes.asset_out,
				false,
			);

			Self::set_asset_state(asset_in, new_asset_in_state);
			Self::set_asset_state(asset_out, new_asset_out_state);

			Self::update_slip_fee_delta(
				asset_in,
				*state_changes.asset_in.delta_hub_reserve,
				asset_out,
				*state_changes.asset_out.delta_hub_reserve,
			)?;

			T::OmnipoolHooks::on_trade(origin.clone(), info_in, info_out)?;

			let protocol_fees = Self::process_protocol_fee(
				origin,
				state_changes.fee.protocol_fee,
				state_changes.fee.burned_protocol_fee,
			)?;

			// Note: protocol_fee_amount includes the slip fee component (if enabled).
			Self::deposit_event(Event::SellExecuted {
				who: who.clone(),
				asset_in,
				asset_out,
				amount_in: amount,
				amount_out: *state_changes.asset_out.delta_reserve,
				hub_amount_in: *state_changes.asset_in.total_delta_hub_reserve(),
				hub_amount_out: *state_changes.asset_out.total_delta_hub_reserve(),
				asset_fee_amount: state_changes.fee.asset_fee,
				protocol_fee_amount: state_changes.fee.protocol_fee,
			});

			pallet_broadcast::Pallet::<T>::add_to_context(ExecutionType::Omnipool)?;

			// Swapped event for AssetA to HubAsset
			pallet_broadcast::Pallet::<T>::deposit_trade_event(
				who.clone(),
				Self::protocol_account(),
				pallet_broadcast::types::Filler::Omnipool,
				pallet_broadcast::types::TradeOperation::ExactIn,
				vec![Asset::new(asset_in.into(), amount)],
				vec![Asset::new(
					T::HubAssetId::get().into(),
					*state_changes.asset_in.delta_hub_reserve,
				)],
				protocol_fees,
			);

			// Swapped event for HubAsset to AssetB
			pallet_broadcast::Pallet::<T>::deposit_trade_event(
				who,
				Self::protocol_account(),
				pallet_broadcast::types::Filler::Omnipool,
				pallet_broadcast::types::TradeOperation::ExactIn,
				vec![Asset::new(
					T::HubAssetId::get().into(),
					*state_changes.asset_out.delta_hub_reserve,
				)],
				vec![Asset::new(asset_out.into(), *state_changes.asset_out.delta_reserve)],
				trade_fees,
			);

			pallet_broadcast::Pallet::<T>::remove_from_context()?;

			Self::ensure_trade_invariant(
				(asset_in, asset_in_state, new_asset_in_state),
				(asset_out, asset_out_state, new_asset_out_state),
				hub_balance_excluding_swap_assets,
			)?;

			Ok(())
		}

		/// Execute a swap of `asset_out` for `asset_in`.
		///
		/// Price is determined by the Omnipool.
		///
		/// Hub asset is traded separately.
		///
		/// Asset's tradable states must contain SELL flag for asset_in and BUY flag for asset_out, otherwise `NotAllowed` error is returned.
		///
		/// Parameters:
		/// - `asset_in`: ID of asset sold to the pool
		/// - `asset_out`: ID of asset bought from the pool
		/// - `amount`: Amount of asset sold
		/// - `max_sell_amount`: Maximum amount to be sold.
		///
		/// Emits `BuyExecuted` event when successful. Deprecated.
		/// Emits `pallet_broadcast::Swapped` event when successful.
		///
		#[pallet::call_index(6)]
		#[pallet::weight(<T as Config>::WeightInfo::buy()
			.saturating_add(T::OmnipoolHooks::on_trade_weight())
			.saturating_add(T::OmnipoolHooks::on_liquidity_changed_weight())
		)]
		#[transactional]
		pub fn buy(
			origin: OriginFor<T>,
			asset_out: T::AssetId,
			asset_in: T::AssetId,
			amount: Balance,
			max_sell_amount: Balance,
		) -> DispatchResult {
			let who = ensure_signed(origin.clone())?;

			ensure!(asset_in != asset_out, Error::<T>::SameAssetTradeNotAllowed);

			ensure!(
				amount >= T::MinimumTradingLimit::get(),
				Error::<T>::InsufficientTradingAmount
			);

			// Special handling when one of the asset is Hub Asset
			if asset_out == T::HubAssetId::get() {
				return Self::buy_hub_asset(&who, asset_in, amount, max_sell_amount);
			}

			if asset_in == T::HubAssetId::get() {
				return Self::buy_asset_for_hub_asset(origin, &who, asset_out, amount, max_sell_amount);
			}

			let asset_in_state = Self::load_asset_state(asset_in)?;
			let asset_out_state = Self::load_asset_state(asset_out)?;

			let hub_balance_excluding_swap_assets =
				Self::hub_balance_excluding_swap_assets(asset_in, &asset_in_state, asset_out, &asset_out_state)?;

			ensure!(
				Self::allow_assets(&asset_in_state, &asset_out_state),
				Error::<T>::NotAllowed
			);

			ensure!(asset_out_state.reserve >= amount, Error::<T>::InsufficientLiquidity);

			ensure!(
				amount
					<= asset_out_state
						.reserve
						.checked_div(T::MaxOutRatio::get())
						.ok_or(ArithmeticError::DivisionByZero)?, // Note: Let's be safe. this can only fail if MaxOutRatio is zero.
				Error::<T>::MaxOutRatioExceeded
			);

			let (asset_fee, _) = T::Fee::get_and_store((asset_out, asset_out_state.reserve));
			let (_, protocol_fee) = T::Fee::get_and_store((asset_in, asset_in_state.reserve));

			let slip = Self::load_trade_slip_fees(
				asset_in,
				asset_in_state.hub_reserve,
				asset_out,
				asset_out_state.hub_reserve,
			);

			let state_changes = hydra_dx_math::omnipool::calculate_buy_state_changes(
				&(&asset_in_state).into(),
				&(&asset_out_state).into(),
				amount,
				asset_fee,
				protocol_fee,
				T::BurnProtocolFee::get(),
				slip.as_ref(),
			)
			.ok_or(ArithmeticError::Overflow)?;

			ensure!(
				T::Currency::ensure_can_withdraw(asset_in, &who, *state_changes.asset_in.delta_reserve).is_ok(),
				Error::<T>::InsufficientBalance
			);

			ensure!(
				*state_changes.asset_in.delta_reserve <= max_sell_amount,
				Error::<T>::SellLimitExceeded
			);

			ensure!(
				*state_changes.asset_in.delta_reserve
					<= asset_in_state
						.reserve
						.checked_div(T::MaxInRatio::get())
						.ok_or(ArithmeticError::DivisionByZero)?, // Note: this can only fail if MaxInRatio is zero.
				Error::<T>::MaxInRatioExceeded
			);

			let (taken_fee, trade_fees) = Self::process_trade_fee(&who, asset_out, state_changes.fee.asset_fee)?;
			let state_changes = state_changes.account_for_fee_taken(taken_fee);

			let new_asset_in_state = asset_in_state
				.delta_update(&state_changes.asset_in)
				.ok_or(ArithmeticError::Overflow)?;
			let new_asset_out_state = asset_out_state
				.delta_update(&state_changes.asset_out)
				.ok_or(ArithmeticError::Overflow)?;

			debug_assert_eq!(
				*state_changes.asset_out.delta_reserve, amount,
				"delta_reserve_out is not equal to given amount out"
			);

			debug_assert_eq!(
				*state_changes.asset_in.extra_hub_reserve_amount,
				Balance::zero(),
				"Extra new minted hub amount for asset in is not zero!"
			);
			debug_assert_eq!(
				(*state_changes.asset_in.delta_hub_reserve).saturating_sub(state_changes.fee.protocol_fee),
				*state_changes.asset_out.delta_hub_reserve,
				"Burned Hub asset amount of IN subpool - protocol fee != hub asset amount minted of OUT subpool"
			);

			T::Currency::transfer(
				asset_in,
				&who,
				&Self::protocol_account(),
				*state_changes.asset_in.delta_reserve,
				ExistenceRequirement::AllowDeath,
			)?;
			T::Currency::transfer(
				asset_out,
				&Self::protocol_account(),
				&who,
				*state_changes.asset_out.delta_reserve,
				ExistenceRequirement::AllowDeath,
			)?;

			// Hub liquidity update - calculate how much to mint or to burn
			// Calculate the difference between in and out, so we make only one call to burn or mint.
			let delta_hub_asset = state_changes
				.asset_in
				.total_delta_hub_reserve()
				.merge(state_changes.asset_out.total_delta_hub_reserve())
				.ok_or(ArithmeticError::Overflow)?;

			Self::update_hub_asset_liquidity(&delta_hub_asset)?;

			// Callback hook info
			let info_in: AssetInfo<T::AssetId, Balance> = AssetInfo::new(
				asset_in,
				&asset_in_state,
				&new_asset_in_state,
				&state_changes.asset_in,
				false,
			);

			let info_out: AssetInfo<T::AssetId, Balance> = AssetInfo::new(
				asset_out,
				&asset_out_state,
				&new_asset_out_state,
				&state_changes.asset_out,
				false,
			);

			Self::set_asset_state(asset_in, new_asset_in_state);
			Self::set_asset_state(asset_out, new_asset_out_state);

			Self::update_slip_fee_delta(
				asset_in,
				*state_changes.asset_in.delta_hub_reserve,
				asset_out,
				*state_changes.asset_out.delta_hub_reserve,
			)?;

			T::OmnipoolHooks::on_trade(origin.clone(), info_in, info_out)?;

			let protocol_fees = Self::process_protocol_fee(
				origin,
				state_changes.fee.protocol_fee,
				state_changes.fee.burned_protocol_fee,
			)?;

			// Note: protocol_fee_amount includes the slip fee component (if enabled).
			Self::deposit_event(Event::BuyExecuted {
				who: who.clone(),
				asset_in,
				asset_out,
				amount_in: *state_changes.asset_in.delta_reserve,
				amount_out: *state_changes.asset_out.delta_reserve,
				hub_amount_in: *state_changes.asset_in.total_delta_hub_reserve(),
				hub_amount_out: *state_changes.asset_out.total_delta_hub_reserve(),
				asset_fee_amount: state_changes.fee.asset_fee,
				protocol_fee_amount: state_changes.fee.protocol_fee,
			});

			pallet_broadcast::Pallet::<T>::add_to_context(ExecutionType::Omnipool)?;

			// Swapped even from AssetA to HubAsset
			pallet_broadcast::Pallet::<T>::deposit_trade_event(
				who.clone(),
				Self::protocol_account(),
				pallet_broadcast::types::Filler::Omnipool,
				pallet_broadcast::types::TradeOperation::ExactOut,
				vec![Asset::new(asset_in.into(), *state_changes.asset_in.delta_reserve)],
				vec![Asset::new(
					T::HubAssetId::get().into(),
					*state_changes.asset_in.delta_hub_reserve,
				)],
				protocol_fees,
			);

			// Swapped even from HubAsset to AssetB
			pallet_broadcast::Pallet::<T>::deposit_trade_event(
				who,
				Self::protocol_account(),
				pallet_broadcast::types::Filler::Omnipool,
				pallet_broadcast::types::TradeOperation::ExactOut,
				vec![Asset::new(
					T::HubAssetId::get().into(),
					*state_changes.asset_out.delta_hub_reserve,
				)],
				vec![Asset::new(asset_out.into(), *state_changes.asset_out.delta_reserve)],
				trade_fees,
			);

			pallet_broadcast::Pallet::<T>::remove_from_context()?;

			Self::ensure_trade_invariant(
				(asset_in, asset_in_state, new_asset_in_state),
				(asset_out, asset_out_state, new_asset_out_state),
				hub_balance_excluding_swap_assets,
			)?;

			Ok(())
		}

		/// Update asset's tradable state.
		///
		/// Parameters:
		/// - `asset_id`: asset id
		/// - `state`: new state
		///
		/// Emits `TradableStateUpdated` event when successful.
		///
		#[pallet::call_index(7)]
		#[pallet::weight(<T as Config>::WeightInfo::set_asset_tradable_state())]
		#[transactional]
		pub fn set_asset_tradable_state(
			origin: OriginFor<T>,
			asset_id: T::AssetId,
			state: Tradability,
		) -> DispatchResult {
			T::UpdateTradabilityOrigin::ensure_origin(origin)?;

			if asset_id == T::HubAssetId::get() {
				// Atm omnipool does not allow adding/removing liquidity of hub asset.
				// Although BUY is not supported yet, we can allow the new state to be set to SELL/BUY.
				ensure!(
					!state.contains(Tradability::ADD_LIQUIDITY) && !state.contains(Tradability::REMOVE_LIQUIDITY),
					Error::<T>::InvalidHubAssetTradableState
				);

				HubAssetTradability::<T>::mutate(|value| -> DispatchResult {
					*value = state;
					Self::deposit_event(Event::TradableStateUpdated { asset_id, state });
					Ok(())
				})
			} else {
				Assets::<T>::try_mutate(asset_id, |maybe_asset| -> DispatchResult {
					let asset_state = maybe_asset.as_mut().ok_or(Error::<T>::AssetNotFound)?;

					asset_state.tradable = state;
					Self::deposit_event(Event::TradableStateUpdated { asset_id, state });

					Ok(())
				})
			}
		}

		/// Refund given amount of asset to a recipient.
		///
		/// A refund is needed when a token is refused to be added to Omnipool, and initial liquidity of the asset has been already transferred to pool's account.
		///
		/// Transfer can be executed only if asset is not in Omnipool and pool's balance has sufficient amount.
		///
		/// Only `AuthorityOrigin` can perform this operation.
		///
		/// Emits `AssetRefunded`
		#[pallet::call_index(8)]
		#[pallet::weight(<T as Config>::WeightInfo::refund_refused_asset())]
		#[transactional]
		pub fn refund_refused_asset(
			origin: OriginFor<T>,
			asset_id: T::AssetId,
			amount: Balance,
			recipient: T::AccountId,
		) -> DispatchResult {
			T::AuthorityOrigin::ensure_origin(origin)?;

			// Hub asset cannot be refunded
			ensure!(asset_id != T::HubAssetId::get(), Error::<T>::AssetRefundNotAllowed);

			// Make sure that asset is not in the pool
			ensure!(!Assets::<T>::contains_key(asset_id), Error::<T>::AssetAlreadyAdded);

			ensure!(
				T::Currency::ensure_can_withdraw(asset_id, &Self::protocol_account(), amount).is_ok(),
				Error::<T>::InsufficientBalance
			);

			T::Currency::transfer(
				asset_id,
				&Self::protocol_account(),
				&recipient,
				amount,
				ExistenceRequirement::AllowDeath,
			)?;

			Self::deposit_event(Event::AssetRefunded {
				asset_id,
				amount,
				recipient,
			});

			Ok(())
		}

		/// Update asset's weight cap
		///
		/// Parameters:
		/// - `asset_id`: asset id
		/// - `cap`: new weight cap
		///
		/// Emits `AssetWeightCapUpdated` event when successful.
		///
		#[pallet::call_index(9)]
		#[pallet::weight(<T as Config>::WeightInfo::set_asset_weight_cap())]
		#[transactional]
		pub fn set_asset_weight_cap(origin: OriginFor<T>, asset_id: T::AssetId, cap: Permill) -> DispatchResult {
			T::AuthorityOrigin::ensure_origin(origin)?;

			Assets::<T>::try_mutate(asset_id, |maybe_asset| -> DispatchResult {
				let asset_state = maybe_asset.as_mut().ok_or(Error::<T>::AssetNotFound)?;

				asset_state.cap = FixedU128::from(cap).into_inner();
				Self::deposit_event(Event::AssetWeightCapUpdated { asset_id, cap });

				Ok(())
			})
		}

		/// Removes protocol liquidity.
		///
		/// Protocol liquidity is liquidity from sacrificed positions. In order to remove protocol liquidity,
		/// we need the know the price of the position at the time of sacrifice. Hence this specific call.
		///
		/// Only `AuthorityOrigin` can perform this call.
		///
		/// Note that sacrifice position will be deprecated in future. There is no longer a need for that.
		///
		/// It works the same way as remove liquidity call, but position is temporary reconstructed.
		///
		#[pallet::call_index(11)]
		#[pallet::weight(<T as Config>::WeightInfo::withdraw_protocol_liquidity())]
		#[transactional]
		pub fn withdraw_protocol_liquidity(
			origin: OriginFor<T>,
			asset_id: T::AssetId,
			amount: Balance,
			price: (Balance, Balance),
			dest: T::AccountId,
		) -> DispatchResult {
			T::AuthorityOrigin::ensure_origin(origin.clone())?;

			let asset_state = Self::load_asset_state(asset_id)?;
			ensure!(amount <= asset_state.protocol_shares, Error::<T>::InsufficientShares);

			// dev note: as we no longer have the position details for sacrificed one, we just need to
			// construct temporary position.
			// Note that amount is ok to set to zero in this case. Although the remove liquidity calculation
			// calculates the delta for this field, it does not make any difference afterwards.
			let position = hydra_dx_math::omnipool::types::Position::<Balance> {
				amount: 0,
				price,
				shares: amount,
			};

			let state_changes = hydra_dx_math::omnipool::calculate_remove_liquidity_state_changes(
				&(&asset_state).into(),
				amount,
				&position,
				FixedU128::zero(),
			)
			.ok_or(ArithmeticError::Overflow)?;

			let mut new_asset_state = asset_state
				.delta_update(&state_changes.asset)
				.ok_or(ArithmeticError::Overflow)?;

			new_asset_state.protocol_shares = new_asset_state.protocol_shares.saturating_sub(amount);

			T::Currency::transfer(
				asset_id,
				&Self::protocol_account(),
				&dest,
				*state_changes.asset.delta_reserve,
				ExistenceRequirement::AllowDeath,
			)?;

			// burn only difference between delta hub and lp hub amount.
			Self::update_hub_asset_liquidity(
				&state_changes
					.asset
					.total_delta_hub_reserve()
					.merge(BalanceUpdate::Increase(state_changes.lp_hub_amount))
					.ok_or(ArithmeticError::Overflow)?,
			)?;

			// LP receives some hub asset
			Self::process_hub_amount(state_changes.lp_hub_amount, &dest)?;

			// Callback hook info
			let info: AssetInfo<T::AssetId, Balance> =
				AssetInfo::new(asset_id, &asset_state, &new_asset_state, &state_changes.asset, true);

			Self::set_asset_state(asset_id, new_asset_state);

			Self::deposit_event(Event::ProtocolLiquidityRemoved {
				who: dest,
				asset_id,
				amount: *state_changes.asset.delta_reserve,
				hub_amount: state_changes.lp_hub_amount,
				shares_removed: amount,
			});

			T::OmnipoolHooks::on_liquidity_changed(origin, info)?;
			Ok(())
		}

		/// Removes token from Omnipool.
		///
		/// Asset's tradability must be FROZEN, otherwise `AssetNotFrozen` error is returned.
		///
		/// Remaining shares must belong to protocol, otherwise `SharesRemaining` error is returned.
		///
		/// Protocol's liquidity is transferred to the beneficiary account and hub asset amount is burned.
		///
		/// Only `AuthorityOrigin` can perform this call.
		///
		/// Emits `TokenRemoved` event when successful.
		#[pallet::call_index(12)]
		#[pallet::weight(<T as Config>::WeightInfo::remove_token())]
		#[transactional]
		pub fn remove_token(origin: OriginFor<T>, asset_id: T::AssetId, beneficiary: T::AccountId) -> DispatchResult {
			T::AuthorityOrigin::ensure_origin(origin)?;
			let asset_state = Self::load_asset_state(asset_id)?;

			// Allow only if no shares owned by LPs and asset is frozen.
			ensure!(asset_state.tradable == Tradability::FROZEN, Error::<T>::AssetNotFrozen);
			ensure!(
				asset_state.shares == asset_state.protocol_shares,
				Error::<T>::SharesRemaining
			);
			T::Currency::withdraw(
				T::HubAssetId::get(),
				&Self::protocol_account(),
				asset_state.hub_reserve,
				ExistenceRequirement::AllowDeath,
			)?;
			T::Currency::transfer(
				asset_id,
				&Self::protocol_account(),
				&beneficiary,
				asset_state.reserve,
				ExistenceRequirement::AllowDeath,
			)?;
			<Assets<T>>::remove(asset_id);
			SlipFeeLevel::<T>::remove(asset_id);
			Self::deposit_event(Event::TokenRemoved {
				asset_id,
				amount: asset_state.reserve,
				hub_withdrawn: asset_state.hub_reserve,
			});
			Ok(())
		}

		/// Set or clear slip fee configuration.
		///
		/// When set to `Some(config)`, slip fees are enabled with the given parameters.
		/// When set to `None`, slip fees are disabled.
		///
		/// Can only be called by `UpdateTradabilityOrigin`.
		///
		/// Emits `SlipFeeSet` event.
		#[pallet::call_index(16)]
		#[pallet::weight(<T as Config>::WeightInfo::set_slip_fee())]
		pub fn set_slip_fee(origin: OriginFor<T>, slip_fee: Option<SlipFeeConfig>) -> DispatchResult {
			T::UpdateTradabilityOrigin::ensure_origin(origin)?;

			if let Some(ref config) = slip_fee {
				ensure!(
					config.max_slip_fee <= Permill::from_percent(90),
					Error::<T>::MaxSlipFeeTooHigh
				);
			}

			match slip_fee {
				Some(ref config) => {
					SlipFee::<T>::put(config);
				}
				None => {
					SlipFee::<T>::kill();
				}
			}

			Self::deposit_event(Event::SlipFeeSet { slip_fee });

			Ok(())
		}

		/// Set the slip fee levels of a single asset, one for each trade direction.
		///
		/// A level is the slip fee charged on the asset, in percent of the full fee: `100` is the full
		/// fee, `0` switches it off, values above `100` raise it, still capped by the global
		/// `max_slip_fee`. The in level applies when the asset is sold into the pool, the out level when
		/// it is bought from it. A level above `100` also limits the asset's net hub asset outflow per
		/// block to `100 / level` of its hub reserve for trades in that direction: trades reaching it
		/// fail. Levels have no effect while the global slip fee is disabled.
		///
		/// Parameters:
		/// - `origin`: Must be `T::UpdateTradabilityOrigin`
		/// - `asset_id`: Omnipool asset to update
		/// - `level_in`: Level applied when the asset is `asset_in` of a trade, in percent of the full fee
		/// - `level_out`: Level applied when the asset is `asset_out` of a trade, in percent of the full fee
		///
		/// Emits `AssetSlipFeeLevelSet` event when successful.
		///
		#[pallet::call_index(18)]
		#[pallet::weight(<T as Config>::WeightInfo::set_asset_slip_fee_level())]
		pub fn set_asset_slip_fee_level(
			origin: OriginFor<T>,
			asset_id: T::AssetId,
			level_in: u8,
			level_out: u8,
		) -> DispatchResult {
			T::UpdateTradabilityOrigin::ensure_origin(origin)?;

			ensure!(Assets::<T>::contains_key(asset_id), Error::<T>::AssetNotFound);

			let levels = SlipFeeLevels { level_in, level_out };
			if levels == SlipFeeLevels::default() {
				SlipFeeLevel::<T>::remove(asset_id);
			} else {
				SlipFeeLevel::<T>::insert(asset_id, levels);
			}

			Self::deposit_event(Event::AssetSlipFeeLevelSet {
				asset_id,
				level_in,
				level_out,
			});
			Ok(())
		}
	}

	#[pallet::hooks]
	impl<T: Config> Hooks<BlockNumberFor<T>> for Pallet<T> {
		fn on_initialize(_n: BlockNumberFor<T>) -> Weight {
			if SlipFee::<T>::get().is_none() {
				return T::DbWeight::get().reads(1);
			}
			// Reserve weight for clearing both maps in on_finalize.
			// Worst case: every omnipool asset was touched this block.
			let max_entries = Assets::<T>::iter_keys().count() as u64;
			T::DbWeight::get()
				.reads(1) // SlipFee config read
				.saturating_add(T::DbWeight::get().reads_writes(max_entries * 2, max_entries * 2))
		}

		fn on_finalize(_n: BlockNumberFor<T>) {
			let r = SlipFeeHubReserveAtBlockStart::<T>::clear(u32::MAX, None);
			if r.maybe_cursor.is_some() {
				defensive!("SlipFeeHubReserveAtBlockStart::clear did not complete");
			}
			let r = SlipFeeDelta::<T>::clear(u32::MAX, None);
			if r.maybe_cursor.is_some() {
				defensive!("SlipFeeDelta::clear did not complete");
			}
		}

		fn integrity_test() {
			assert_ne!(
				T::MinimumPoolLiquidity::get(),
				Balance::zero(),
				"Minimum pool liquidity is 0."
			);
			assert_ne!(
				T::MinimumTradingLimit::get(),
				Balance::zero(),
				"Minimum trading limit is 0."
			);
			assert_ne!(T::MaxInRatio::get(), Balance::zero(), "MaxInRatio is 0.");
			assert_ne!(T::MaxOutRatio::get(), Balance::zero(), "MaxOutRatio is 0.");
		}

		#[cfg(feature = "try-runtime")]
		fn try_state(_n: BlockNumberFor<T>) -> Result<(), DispatchError> {
			use sp_std::collections::btree_map::BTreeMap;
			let asset_hub_amount: Balance = Assets::<T>::iter_values().map(|v| v.hub_reserve).sum();
			let account_balance = T::Currency::free_balance(T::HubAssetId::get(), &Self::protocol_account());
			assert_eq!(
				account_balance, asset_hub_amount,
				"LRNA amount in assets != amount in account"
			);

			let mut shares: BTreeMap<T::AssetId, u128> = BTreeMap::new();
			for position in Positions::<T>::iter_values() {
				if let Some(current) = shares.get(&position.asset_id) {
					shares.insert(position.asset_id, position.shares + current);
				} else {
					shares.insert(position.asset_id, position.shares);
				}
			}
			for (asset_id, total) in shares.into_iter() {
				let state = Assets::<T>::get(asset_id).unwrap();
				assert_eq!(
					state.shares - state.protocol_shares,
					total,
					"Asset {asset_id:?} shares in positions is not equal to shares in asset state",
				);
			}
			Ok(())
		}
	}
}

use crate::traits::ExternalPriceProvider;
use frame_support::{defensive, traits::DefensiveOption};

impl<T: Config> Pallet<T> {
	/// Protocol account address
	pub fn protocol_account() -> T::AccountId {
		PalletId(*b"omnipool").into_account_truncating()
	}

	/// Retrieve state of asset from the pool and its pool balance
	pub fn load_asset_state(asset_id: T::AssetId) -> Result<AssetReserveState<Balance>, DispatchError> {
		let state = <Assets<T>>::get(asset_id).ok_or(Error::<T>::AssetNotFound)?;
		let reserve = T::Currency::free_balance(asset_id, &Self::protocol_account());
		Ok((state, reserve).into())
	}

	/// Load slip fee parameters for a two-asset trade, lazily snapshotting Q₀
	/// for both assets on first call per block.
	/// Returns None if slip fees are disabled (SlipFee storage is None).
	/// Writes to storage (snapshots Q₀) — use only in extrinsic execution context.
	fn load_trade_slip_fees(
		asset_in: T::AssetId,
		asset_in_hub_reserve: Balance,
		asset_out: T::AssetId,
		asset_out_hub_reserve: Balance,
	) -> Option<TradeSlipFees> {
		let config = SlipFee::<T>::get()?;
		let (asset_in_hub_reserve, asset_in_max_slip_fee) = apply_slip_fee_level(
			Self::snapshot_q0(asset_in, asset_in_hub_reserve),
			config.max_slip_fee,
			SlipFeeLevel::<T>::get(asset_in).level_in,
		);
		let (asset_out_hub_reserve, asset_out_max_slip_fee) = apply_slip_fee_level(
			Self::snapshot_q0(asset_out, asset_out_hub_reserve),
			config.max_slip_fee,
			SlipFeeLevel::<T>::get(asset_out).level_out,
		);

		Some(TradeSlipFees {
			asset_in_hub_reserve,
			asset_in_delta: SlipFeeDelta::<T>::get(asset_in),
			asset_out_hub_reserve,
			asset_out_delta: SlipFeeDelta::<T>::get(asset_out),
			asset_in_max_slip_fee,
			asset_out_max_slip_fee,
		})
	}

	/// Load slip fee parameters for a hub asset trade (buy-side only).
	/// Returns None if slip fees are disabled.
	fn load_hub_trade_slip_fees(asset_out: T::AssetId, asset_out_hub_reserve: Balance) -> Option<HubTradeSlipFees> {
		let config = SlipFee::<T>::get()?;
		let (asset_hub_reserve, max_slip_fee) = apply_slip_fee_level(
			Self::snapshot_q0(asset_out, asset_out_hub_reserve),
			config.max_slip_fee,
			SlipFeeLevel::<T>::get(asset_out).level_out,
		);

		Some(HubTradeSlipFees {
			asset_hub_reserve,
			asset_delta: SlipFeeDelta::<T>::get(asset_out),
			max_slip_fee,
		})
	}

	/// Lazily snapshot Q₀ for an asset. Returns the snapshotted value.
	fn snapshot_q0(asset_id: T::AssetId, current_hub_reserve: Balance) -> Balance {
		match SlipFeeHubReserveAtBlockStart::<T>::get(asset_id) {
			Some(q0) => q0,
			None => {
				SlipFeeHubReserveAtBlockStart::<T>::insert(asset_id, current_hub_reserve);
				current_hub_reserve
			}
		}
	}

	/// Ensure Q₀ is snapshotted for an asset if slip fees are enabled.
	/// No-op when slip fees are disabled. Used by LP operations to capture
	/// pre-manipulation hub_reserve before state changes.
	fn ensure_q0_snapshot(asset_id: T::AssetId, current_hub_reserve: Balance) {
		if SlipFee::<T>::get().is_some() {
			Self::snapshot_q0(asset_id, current_hub_reserve);
		}
	}

	/// Read-only version of load_trade_slip_fees for router quotes.
	/// Falls back to current_hub_reserve if Q₀ has not been snapshotted yet this block.
	///
	/// Note: Quoted amounts may diverge from execution if intervening trades modify
	/// the cumulative deltas between quote time and execution. Users are protected
	/// by their slippage limit parameters.
	fn peek_trade_slip_fees(
		asset_in: T::AssetId,
		asset_in_hub_reserve: Balance,
		asset_out: T::AssetId,
		asset_out_hub_reserve: Balance,
	) -> Option<TradeSlipFees> {
		let config = SlipFee::<T>::get()?;
		let (asset_in_hub_reserve, asset_in_max_slip_fee) = apply_slip_fee_level(
			SlipFeeHubReserveAtBlockStart::<T>::get(asset_in).unwrap_or(asset_in_hub_reserve),
			config.max_slip_fee,
			SlipFeeLevel::<T>::get(asset_in).level_in,
		);
		let (asset_out_hub_reserve, asset_out_max_slip_fee) = apply_slip_fee_level(
			SlipFeeHubReserveAtBlockStart::<T>::get(asset_out).unwrap_or(asset_out_hub_reserve),
			config.max_slip_fee,
			SlipFeeLevel::<T>::get(asset_out).level_out,
		);

		Some(TradeSlipFees {
			asset_in_hub_reserve,
			asset_in_delta: SlipFeeDelta::<T>::get(asset_in),
			asset_out_hub_reserve,
			asset_out_delta: SlipFeeDelta::<T>::get(asset_out),
			asset_in_max_slip_fee,
			asset_out_max_slip_fee,
		})
	}

	/// Read-only version of load_hub_trade_slip_fees for router quotes.
	fn peek_hub_trade_slip_fees(asset_out: T::AssetId, asset_out_hub_reserve: Balance) -> Option<HubTradeSlipFees> {
		let config = SlipFee::<T>::get()?;
		let (asset_hub_reserve, max_slip_fee) = apply_slip_fee_level(
			SlipFeeHubReserveAtBlockStart::<T>::get(asset_out).unwrap_or(asset_out_hub_reserve),
			config.max_slip_fee,
			SlipFeeLevel::<T>::get(asset_out).level_out,
		);

		Some(HubTradeSlipFees {
			asset_hub_reserve,
			asset_delta: SlipFeeDelta::<T>::get(asset_out),
			max_slip_fee,
		})
	}

	/// Update the cumulative hub asset deltas after a successful two-asset trade.
	fn update_slip_fee_delta(
		asset_in: T::AssetId,
		delta_hub_in: Balance,
		asset_out: T::AssetId,
		delta_hub_out: Balance,
	) -> DispatchResult {
		if SlipFee::<T>::get().is_none() {
			return Ok(());
		}
		// Sell pool: hub asset leaves → negative delta.
		SlipFeeDelta::<T>::try_mutate(asset_in, |d| -> DispatchResult {
			*d = d
				.checked_add(SignedBalance::Negative(delta_hub_in))
				.ok_or(ArithmeticError::Overflow)?;
			Ok(())
		})?;
		// Buy pool: hub asset enters → positive delta (D_net, the actual amount entering)
		SlipFeeDelta::<T>::try_mutate(asset_out, |d| -> DispatchResult {
			*d = d
				.checked_add(SignedBalance::Positive(delta_hub_out))
				.ok_or(ArithmeticError::Overflow)?;
			Ok(())
		})?;
		Ok(())
	}

	/// Update slip fee delta for hub asset trades (only buy side).
	fn update_slip_fee_delta_hub_trade(asset_out: T::AssetId, delta_hub_out: Balance) -> DispatchResult {
		if SlipFee::<T>::get().is_none() {
			return Ok(());
		}
		SlipFeeDelta::<T>::try_mutate(asset_out, |d| -> DispatchResult {
			*d = d
				.checked_add(SignedBalance::Positive(delta_hub_out))
				.ok_or(ArithmeticError::Overflow)?;
			Ok(())
		})?;
		Ok(())
	}

	/// Set new state of asset.
	/// This converts the new state into correct state type ( by removing the reserve)
	fn set_asset_state(asset_id: T::AssetId, new_state: AssetReserveState<Balance>) {
		<Assets<T>>::insert(asset_id, Into::<AssetState<Balance>>::into(new_state));
	}

	/// Generate an nft instance id and mint NFT into the class and instance.
	#[require_transactional]
	fn create_and_mint_position_instance(owner: &T::AccountId) -> Result<T::PositionItemId, DispatchError> {
		<NextPositionId<T>>::try_mutate(|current_value| -> Result<T::PositionItemId, DispatchError> {
			let next_position_id = *current_value;

			T::NFTHandler::mint_into(&T::NFTCollectionId::get(), &next_position_id, owner)?;

			*current_value = current_value
				.checked_add(&T::PositionItemId::one())
				.ok_or(ArithmeticError::Overflow)?;

			Ok(next_position_id)
		})
	}

	/// Process protocol fee.
	/// Given the total `protocol_fee` and already `burned` portion of the fee, offer the rest to the
	/// `consume_protocol_fee` hook and add what it leaves to HDX subpool.
	/// Returns information where the fee amounts were transferred/burned for fee reporting.
	fn process_protocol_fee(
		origin: T::RuntimeOrigin,
		protocol_fee: Balance,
		burned: Balance,
	) -> Result<Vec<Fee<T::AccountId>>, DispatchError> {
		if protocol_fee.is_zero() {
			return Ok(vec![]);
		}

		debug_assert!(burned <= protocol_fee);
		let mut fee_report = vec![];

		let remaining_protocol_fee = protocol_fee.saturating_sub(burned);

		if burned > Balance::zero() {
			fee_report.push(Fee::new(T::HubAssetId::get().into(), burned, Destination::Burned));
		}

		if remaining_protocol_fee.is_zero() {
			return Ok(fee_report);
		}

		Self::update_hub_asset_liquidity(&BalanceUpdate::Increase(remaining_protocol_fee))?;

		// The hook takes its part out of the protocol account. A wrong reported amount breaks the
		// hub supply check at the end of the trade.
		let consumed = T::OmnipoolHooks::consume_protocol_fee(Self::protocol_account(), remaining_protocol_fee)?;
		let consumed_amount = consumed.as_ref().map(|(amount, _)| *amount).unwrap_or_default();
		let hdx_subpool_amount = remaining_protocol_fee
			.checked_sub(consumed_amount)
			.ok_or(Error::<T>::FeeOverdraft)?;

		Self::increase_hdx_subpool_hub_reserve(origin, hdx_subpool_amount)?;

		if let Some((amount, consumer)) = consumed.filter(|(amount, _)| !amount.is_zero()) {
			fee_report.push(Fee::new(
				T::HubAssetId::get().into(),
				amount,
				Destination::Account(consumer),
			));
		}
		if !hdx_subpool_amount.is_zero() {
			fee_report.push(Fee::new(
				T::HubAssetId::get().into(),
				hdx_subpool_amount,
				Destination::Account(Self::protocol_account()),
			));
		}

		Ok(fee_report)
	}

	/// Mint or burn hub asset amount
	#[require_transactional]
	fn update_hub_asset_liquidity(delta_amount: &BalanceUpdate<Balance>) -> DispatchResult {
		match delta_amount {
			BalanceUpdate::Increase(amount) => {
				T::Currency::deposit(T::HubAssetId::get(), &Self::protocol_account(), *amount)
			}
			BalanceUpdate::Decrease(amount) => T::Currency::withdraw(
				T::HubAssetId::get(),
				&Self::protocol_account(),
				*amount,
				ExistenceRequirement::AllowDeath,
			),
		}
	}

	#[require_transactional]
	fn increase_hdx_subpool_hub_reserve(origin: T::RuntimeOrigin, amount: Balance) -> DispatchResult {
		if amount.is_zero() {
			return Ok(());
		}

		let hdx_state_before = Self::load_asset_state(T::HdxAssetId::get())?;

		Assets::<T>::try_mutate(T::HdxAssetId::get(), |maybe_asset| -> DispatchResult {
			let asset_state = maybe_asset.as_mut().ok_or(Error::<T>::AssetNotFound)?;
			asset_state.hub_reserve = asset_state
				.hub_reserve
				.checked_add(amount)
				.ok_or(ArithmeticError::Overflow)?;
			Ok(())
		})?;

		let hdx_state_after = Self::load_asset_state(T::HdxAssetId::get())?;

		let hdx_delta_changes = AssetStateChange {
			delta_hub_reserve: BalanceUpdate::Increase(amount),
			..Default::default()
		};

		let hdx_info: AssetInfo<T::AssetId, Balance> = AssetInfo::new(
			T::HdxAssetId::get(),
			&hdx_state_before,
			&hdx_state_after,
			&hdx_delta_changes,
			false,
		);

		T::OmnipoolHooks::on_hub_asset_trade(origin, hdx_info)?;

		// Update HDX dynamic fee to keep it in sync with the oracle update
		// Fees must be updated on any liquidity change
		let _ = T::Fee::get_and_store((T::HdxAssetId::get(), hdx_state_after.reserve));

		Ok(())
	}

	/// Check if assets can be traded - asset_in must be allowed to be sold and asset_out allowed to be bought.
	fn allow_assets(asset_in: &AssetReserveState<Balance>, asset_out: &AssetReserveState<Balance>) -> bool {
		asset_in.tradable.contains(Tradability::SELL) && asset_out.tradable.contains(Tradability::BUY)
	}

	/// Swap hub asset for asset_out.
	/// Special handling of sell trade where asset in is Hub Asset.
	fn sell_hub_asset(
		origin: T::RuntimeOrigin,
		who: &T::AccountId,
		asset_out: T::AssetId,
		amount: Balance,
		limit: Balance,
	) -> DispatchResult {
		ensure!(
			HubAssetTradability::<T>::get().contains(Tradability::SELL),
			Error::<T>::NotAllowed
		);

		let asset_state = Self::load_asset_state(asset_out)?;

		ensure!(asset_state.tradable.contains(Tradability::BUY), Error::<T>::NotAllowed);
		ensure!(
			amount
				<= asset_state
					.hub_reserve
					.checked_div(T::MaxInRatio::get())
					.ok_or(ArithmeticError::DivisionByZero)?, // Note: this can only fail if MaxInRatio is zero.
			Error::<T>::MaxInRatioExceeded
		);

		let (asset_fee, _) = T::Fee::get_and_store((asset_out, asset_state.reserve));

		let slip = Self::load_hub_trade_slip_fees(asset_out, asset_state.hub_reserve);

		let state_changes = hydra_dx_math::omnipool::calculate_sell_hub_state_changes(
			&(&asset_state).into(),
			amount,
			asset_fee,
			slip.as_ref(),
		)
		.ok_or(ArithmeticError::Overflow)?;

		ensure!(
			*state_changes.asset.delta_reserve >= limit,
			Error::<T>::BuyLimitNotReached
		);

		ensure!(
			*state_changes.asset.delta_reserve
				<= asset_state
					.reserve
					.checked_div(T::MaxOutRatio::get())
					.ok_or(ArithmeticError::DivisionByZero)?, // Note: this can only fail if MaxInRatio is zero.
			Error::<T>::MaxOutRatioExceeded
		);

		let (taken_fee, trade_fees) = Self::process_trade_fee(who, asset_out, state_changes.fee.asset_fee)?;
		let state_changes = state_changes.account_for_fee_taken(taken_fee);

		ensure!(
			matches!(state_changes.asset.delta_hub_reserve, BalanceUpdate::Increase(_)),
			Error::<T>::HubAssetUpdateError
		);

		let new_asset_out_state = asset_state
			.delta_update(&state_changes.asset)
			.ok_or(ArithmeticError::Overflow)?;

		// Token updates
		T::Currency::transfer(
			T::HubAssetId::get(),
			who,
			&Self::protocol_account(),
			*state_changes.asset.delta_hub_reserve, // note: here we cannot use total_delta_hub_reserve as it included the extra minted amount!
			ExistenceRequirement::AllowDeath,
		)?;
		T::Currency::transfer(
			asset_out,
			&Self::protocol_account(),
			who,
			*state_changes.asset.delta_reserve,
			ExistenceRequirement::AllowDeath,
		)?;

		// we need to mint the new extra hub amount
		Self::update_hub_asset_liquidity(&state_changes.asset.extra_hub_reserve_amount)?;

		let info: AssetInfo<T::AssetId, Balance> = AssetInfo::new(
			asset_out,
			&asset_state,
			&new_asset_out_state,
			&state_changes.asset,
			false,
		);

		Self::set_asset_state(asset_out, new_asset_out_state);

		Self::update_slip_fee_delta_hub_trade(asset_out, *state_changes.asset.delta_hub_reserve)?;

		Self::deposit_event(Event::SellExecuted {
			who: who.clone(),
			asset_in: T::HubAssetId::get(),
			asset_out,
			amount_in: *state_changes.asset.delta_hub_reserve,
			amount_out: *state_changes.asset.delta_reserve,
			hub_amount_in: 0,
			hub_amount_out: 0,
			asset_fee_amount: state_changes.fee.asset_fee,
			protocol_fee_amount: state_changes.fee.protocol_fee,
		});

		// No protocol fee in case of selling hub asset
		pallet_broadcast::Pallet::<T>::deposit_trade_event(
			who.clone(),
			Self::protocol_account(),
			pallet_broadcast::types::Filler::Omnipool,
			pallet_broadcast::types::TradeOperation::ExactIn,
			vec![Asset::new(
				T::HubAssetId::get().into(),
				*state_changes.asset.delta_hub_reserve,
			)],
			vec![Asset::new(asset_out.into(), *state_changes.asset.delta_reserve)],
			trade_fees,
		);

		T::OmnipoolHooks::on_hub_asset_trade(origin, info)?;

		Ok(())
	}

	/// Swap asset for Hub Asset
	/// Special handling of buy trade where asset in is Hub Asset.
	fn buy_asset_for_hub_asset(
		origin: T::RuntimeOrigin,
		who: &T::AccountId,
		asset_out: T::AssetId,
		amount: Balance,
		limit: Balance,
	) -> DispatchResult {
		ensure!(
			HubAssetTradability::<T>::get().contains(Tradability::SELL),
			Error::<T>::NotAllowed
		);

		let asset_state = Self::load_asset_state(asset_out)?;

		ensure!(asset_state.tradable.contains(Tradability::BUY), Error::<T>::NotAllowed);

		ensure!(
			amount
				<= asset_state
					.reserve
					.checked_div(T::MaxOutRatio::get())
					.ok_or(ArithmeticError::DivisionByZero)?, // Note: this can only fail if MaxInRatio is zero.
			Error::<T>::MaxOutRatioExceeded
		);

		let (asset_fee, _) = T::Fee::get_and_store((asset_out, asset_state.reserve));

		let slip = Self::load_hub_trade_slip_fees(asset_out, asset_state.hub_reserve);

		let state_changes = hydra_dx_math::omnipool::calculate_buy_for_hub_asset_state_changes(
			&(&asset_state).into(),
			amount,
			asset_fee,
			slip.as_ref(),
		)
		.ok_or(ArithmeticError::Overflow)?;

		ensure!(
			*state_changes.asset.delta_hub_reserve <= limit,
			Error::<T>::SellLimitExceeded
		);

		ensure!(
			*state_changes.asset.delta_hub_reserve
				<= asset_state
					.hub_reserve
					.checked_div(T::MaxInRatio::get())
					.ok_or(ArithmeticError::DivisionByZero)?, // Note: this can only fail if MaxInRatio is zero.
			Error::<T>::MaxInRatioExceeded
		);

		ensure!(
			matches!(state_changes.asset.delta_hub_reserve, BalanceUpdate::Increase(_)),
			Error::<T>::HubAssetUpdateError
		);

		let (taken_fee, trade_fees) = Self::process_trade_fee(who, asset_out, state_changes.fee.asset_fee)?;
		let state_changes = state_changes.account_for_fee_taken(taken_fee);

		let new_asset_out_state = asset_state
			.delta_update(&state_changes.asset)
			.ok_or(ArithmeticError::Overflow)?;

		T::Currency::transfer(
			T::HubAssetId::get(),
			who,
			&Self::protocol_account(),
			*state_changes.asset.delta_hub_reserve, //note: here we cannot use total_delta_hub_reserve as it included the extra minted amount!
			ExistenceRequirement::AllowDeath,
		)?;
		T::Currency::transfer(
			asset_out,
			&Self::protocol_account(),
			who,
			*state_changes.asset.delta_reserve,
			ExistenceRequirement::AllowDeath,
		)?;

		// we need to mint the new extra hub amount
		Self::update_hub_asset_liquidity(&state_changes.asset.extra_hub_reserve_amount)?;

		let info: AssetInfo<T::AssetId, Balance> = AssetInfo::new(
			asset_out,
			&asset_state,
			&new_asset_out_state,
			&state_changes.asset,
			false,
		);

		Self::set_asset_state(asset_out, new_asset_out_state);

		Self::update_slip_fee_delta_hub_trade(asset_out, *state_changes.asset.delta_hub_reserve)?;

		// TODO: Deprecated, remove when ready
		Self::deposit_event(Event::BuyExecuted {
			who: who.clone(),
			asset_in: T::HubAssetId::get(),
			asset_out,
			amount_in: *state_changes.asset.delta_hub_reserve,
			amount_out: *state_changes.asset.delta_reserve,
			hub_amount_in: 0,
			hub_amount_out: 0,
			asset_fee_amount: state_changes.fee.asset_fee,
			protocol_fee_amount: state_changes.fee.protocol_fee,
		});

		// No protocol fee in case of buying asset for hub asset
		pallet_broadcast::Pallet::<T>::deposit_trade_event(
			who.clone(),
			Self::protocol_account(),
			pallet_broadcast::types::Filler::Omnipool,
			pallet_broadcast::types::TradeOperation::ExactOut,
			vec![Asset::new(
				T::HubAssetId::get().into(),
				*state_changes.asset.delta_hub_reserve,
			)],
			vec![Asset::new(asset_out.into(), *state_changes.asset.delta_reserve)],
			trade_fees,
		);

		T::OmnipoolHooks::on_hub_asset_trade(origin, info)?;

		Ok(())
	}

	/// Buy hub asset from the pool
	/// Special handling of buy trade where asset out is Hub Asset.
	fn buy_hub_asset(_who: &T::AccountId, _asset_in: T::AssetId, _amount: Balance, _limit: Balance) -> DispatchResult {
		ensure!(
			HubAssetTradability::<T>::get().contains(Tradability::BUY),
			Error::<T>::NotAllowed
		);

		// Note: Currently not allowed at all, neither math is done for this case
		// this is already ready when hub asset will be allowed to be bought from the pool

		Err(Error::<T>::NotAllowed.into())
	}

	/// Swap asset for Hub Asset
	/// Special handling of sell trade where asset out is Hub Asset.
	fn sell_asset_for_hub_asset(
		_who: &T::AccountId,
		_asset_in: T::AssetId,
		_amount: Balance,
		_limit: Balance,
	) -> DispatchResult {
		ensure!(
			HubAssetTradability::<T>::get().contains(Tradability::BUY),
			Error::<T>::NotAllowed
		);

		// Note: Currently not allowed at all, neither math is done for this case
		// this is already ready when hub asset will be allowed to be bought from the pool

		Err(Error::<T>::NotAllowed.into())
	}

	/// Remove asset from list of Omnipool assets.
	/// No events emitted.
	pub fn remove_asset(asset_id: T::AssetId) -> DispatchResult {
		<Assets<T>>::remove(asset_id);
		SlipFeeLevel::<T>::remove(asset_id);
		Ok(())
	}

	/// Insert or update position with given position data.
	pub fn set_position(position_id: T::PositionItemId, position: &Position<Balance, T::AssetId>) -> DispatchResult {
		<Positions<T>>::insert(position_id, position);
		Ok(())
	}

	/// Add new asset to list of Omnipool assets.
	/// No events emitted.
	pub fn add_asset(asset_id: T::AssetId, state: AssetState<Balance>) -> DispatchResult {
		ensure!(!Assets::<T>::contains_key(asset_id), Error::<T>::AssetAlreadyAdded);
		ensure!(T::AssetRegistry::exists(asset_id), Error::<T>::AssetNotRegistered);

		<Assets<T>>::insert(asset_id, state);

		Ok(())
	}

	/// Load state of an asset and update it with given delta changes.
	pub fn update_asset_state(asset_id: T::AssetId, delta: AssetStateChange<Balance>) -> DispatchResult {
		let state = Self::load_asset_state(asset_id)?;
		let updated_state = state.delta_update(&delta).ok_or(ArithmeticError::Overflow)?;
		Self::set_asset_state(asset_id, updated_state);

		Ok(())
	}

	/// Load position and check its owner
	/// Returns Forbidden if not position owner
	pub fn load_position(
		position_id: T::PositionItemId,
		owner: T::AccountId,
	) -> Result<Position<Balance, T::AssetId>, DispatchError> {
		ensure!(
			T::NFTHandler::owner(&T::NFTCollectionId::get(), &position_id) == Some(owner),
			Error::<T>::Forbidden
		);

		Positions::<T>::get(position_id).ok_or_else(|| Error::<T>::PositionNotFound.into())
	}

	pub fn is_hub_asset_allowed(operation: Tradability) -> bool {
		HubAssetTradability::<T>::get().contains(operation)
	}

	/// Returns `true` if `asset` exists in the omnipool or `false`
	pub fn exists(asset: T::AssetId) -> bool {
		Assets::<T>::contains_key(asset)
	}

	/// Calls `on_trade_fee` hook and ensures that no more than the fee amount is transferred.
	#[allow(clippy::type_complexity)]
	fn process_trade_fee(
		trader: &T::AccountId,
		asset: T::AssetId,
		amount: Balance,
	) -> Result<(Balance, Vec<Fee<T::AccountId>>), DispatchError> {
		let account = Self::protocol_account();
		let original_asset_reserve = T::Currency::free_balance(asset, &account);

		// Let's give a little bit less to process. Subtracting one due to potential rounding errors
		let allowed_amount = amount.saturating_sub(Balance::one());
		let taken_fee = T::OmnipoolHooks::on_trade_fee(account.clone(), trader.clone(), asset, allowed_amount)?;
		let taken_fee_entries: Vec<Fee<T::AccountId>> = taken_fee
			.iter()
			.filter_map(|opt| {
				opt.clone().map(|(balance, recipient)| {
					Fee::new(asset.into(), balance, Destination::Account(recipient.clone()))
				})
			})
			.filter(|fee| fee.amount > 0) // filter out when we zero percentage is configured for fees
			.collect();

		// Total fee taken as reported from the hook
		let taken_fee_total: Balance = taken_fee_entries
			.iter()
			.try_fold(Balance::zero(), |acc, fee| acc.checked_add(fee.amount))
			.ok_or(ArithmeticError::Overflow)?;

		let asset_reserve = T::Currency::free_balance(asset, &account);
		let actual_fee_taken = original_asset_reserve.saturating_sub(asset_reserve);

		// We allowed `allowed_amount` as the max fee that can be taken by external sources
		// To support Atokens, we need to allow a tolerance of 10 extra units.
		ensure!(
			actual_fee_taken <= allowed_amount.saturating_add(10u128),
			Error::<T>::FeeOverdraft
		);
		// And the actual fee taken must be equal to the reported amount!
		debug_assert!(
			actual_fee_taken.abs_diff(taken_fee_total) <= Balance::one(),
			"Fee Overdraft - actual taken amount {actual_fee_taken:?} is not equal to reported amount {taken_fee_total:?}",
		);

		let protocol_fee_amount = amount.saturating_sub(taken_fee_total);

		let mut all_trade_fees = vec![Fee {
			asset: asset.into(),
			amount: protocol_fee_amount,
			destination: Destination::Account(Self::protocol_account()),
		}];

		all_trade_fees.extend(taken_fee_entries);

		Ok((taken_fee_total, all_trade_fees))
	}

	pub fn process_hub_amount(amount: Balance, dest: &T::AccountId) -> DispatchResult {
		if amount > Balance::zero() {
			// If transfers fails and the amount is less than ED, it failed due to ED limit, so we simply burn it
			if let Err(e) = T::Currency::transfer(
				T::HubAssetId::get(),
				&Self::protocol_account(),
				dest,
				amount,
				ExistenceRequirement::AllowDeath,
			) {
				if amount < 400_000_000u128 {
					T::Currency::withdraw(
						T::HubAssetId::get(),
						&Self::protocol_account(),
						amount,
						ExistenceRequirement::AllowDeath,
					)?;
				} else {
					return Err(e);
				}
			}
		}
		Ok(())
	}

	#[require_transactional]
	pub fn do_add_liquidity(
		origin: OriginFor<T>,
		asset: T::AssetId,
		amount: Balance,
		min_shares_limit: Balance,
	) -> Result<T::PositionItemId, DispatchError> {
		let who = ensure_signed(origin.clone())?;

		ensure!(
			amount >= T::MinimumPoolLiquidity::get(),
			Error::<T>::InsufficientLiquidity
		);

		ensure!(
			T::Currency::ensure_can_withdraw(asset, &who, amount).is_ok(),
			Error::<T>::InsufficientBalance
		);

		let asset_state = Self::load_asset_state(asset)?;

		// Snapshot Q0 before any state changes so slip fee denominator
		// captures the pre-LP hub_reserve (prevents manipulation via add_liquidity).
		Self::ensure_q0_snapshot(asset, asset_state.hub_reserve);

		ensure!(
			asset_state.tradable.contains(Tradability::ADD_LIQUIDITY),
			Error::<T>::NotAllowed
		);

		T::PriceBarrier::ensure_price(
			&who,
			T::HubAssetId::get(),
			asset,
			EmaPrice::new(asset_state.hub_reserve, asset_state.reserve),
		)
		.map_err(|_| Error::<T>::PriceDifferenceTooHigh)?;

		// We need to call this to ensure that the fee is calculated correctly
		// Although we dont need, but we need the fee to update.
		let _ = T::Fee::get_and_store((asset, asset_state.reserve));

		let state_changes =
			hydra_dx_math::omnipool::calculate_add_liquidity_state_changes(&(&asset_state).into(), amount)
				.ok_or(ArithmeticError::Overflow)?;

		ensure!(
			*state_changes.asset.delta_shares >= min_shares_limit,
			Error::<T>::SlippageLimit
		);

		let new_asset_state = asset_state
			.delta_update(&state_changes.asset)
			.ok_or(ArithmeticError::Overflow)?;

		// Using total balance to include reserved LRNA in balance calculations.
		// Speciically important uin case when LRNA is in lockdown by our deposit limit circuit breaker
		// If we used free_balance, ratio will increase as more LRNA gets locked, causing add liquidity to fail.
		let hub_reserve_ratio = FixedU128::checked_from_rational(
			new_asset_state.hub_reserve,
			T::Currency::total_balance(T::HubAssetId::get(), &Self::protocol_account())
				.checked_add(*state_changes.asset.total_delta_hub_reserve())
				.ok_or(ArithmeticError::Overflow)?,
		)
		.ok_or(ArithmeticError::DivisionByZero)?;

		ensure!(
			hub_reserve_ratio <= new_asset_state.weight_cap(),
			Error::<T>::AssetWeightCapExceeded
		);

		// Create LP position with given shares
		let lp_position = Position::<Balance, T::AssetId> {
			asset_id: asset,
			amount,
			shares: *state_changes.asset.delta_shares,
			// Note: position needs price after asset state is updated.
			price: (new_asset_state.hub_reserve, new_asset_state.reserve),
		};

		let instance_id = Self::create_and_mint_position_instance(&who)?;

		<Positions<T>>::insert(instance_id, lp_position);

		Self::deposit_event(Event::PositionCreated {
			position_id: instance_id,
			owner: who.clone(),
			asset,
			amount,
			shares: *state_changes.asset.delta_shares,
			price: new_asset_state.price().ok_or(ArithmeticError::DivisionByZero)?,
		});

		T::Currency::transfer(
			asset,
			&who,
			&Self::protocol_account(),
			*state_changes.asset.delta_reserve,
			ExistenceRequirement::AllowDeath,
		)?;

		debug_assert_eq!(*state_changes.asset.delta_reserve, amount);

		// Callback hook info
		let info: AssetInfo<T::AssetId, Balance> =
			AssetInfo::new(asset, &asset_state, &new_asset_state, &state_changes.asset, false);

		Self::update_hub_asset_liquidity(&state_changes.asset.total_delta_hub_reserve())?;

		Self::set_asset_state(asset, new_asset_state);

		Self::deposit_event(Event::LiquidityAdded {
			who,
			asset_id: asset,
			amount,
			position_id: instance_id,
		});

		T::OmnipoolHooks::on_liquidity_changed(origin, info)?;

		Self::ensure_liquidity_invariant((asset, asset_state, new_asset_state))?;

		Ok(instance_id)
	}

	/// Internal method to remove liquidity with limit.
	/// Returns the actual amount of asset transferred to the user.
	///
	/// This is the core logic for liquidity removal, extracted to allow
	/// other pallets to call it and receive the transferred amount.
	#[require_transactional]
	pub fn do_remove_liquidity(
		origin: OriginFor<T>,
		position_id: T::PositionItemId,
		amount: Balance,
		min_limit: Balance,
	) -> Result<Balance, DispatchError> {
		let who = ensure_signed(origin.clone())?;

		ensure!(amount > Balance::zero(), Error::<T>::InvalidSharesAmount);

		ensure!(
			T::NFTHandler::owner(&T::NFTCollectionId::get(), &position_id) == Some(who.clone()),
			Error::<T>::Forbidden
		);

		let position = Positions::<T>::get(position_id).ok_or(Error::<T>::PositionNotFound)?;

		ensure!(position.shares >= amount, Error::<T>::InsufficientShares);

		let asset_id = position.asset_id;

		let asset_state = Self::load_asset_state(asset_id)?;

		// Snapshot Q0 before any state changes so slip fee denominator
		// captures the pre-LP hub_reserve (prevents manipulation via remove_liquidity).
		Self::ensure_q0_snapshot(asset_id, asset_state.hub_reserve);

		ensure!(
			asset_state.tradable.contains(Tradability::REMOVE_LIQUIDITY),
			Error::<T>::NotAllowed
		);

		// We need to call this to ensure that the fee is calculated correctly
		// Although we dont need, but we need the fee to update.
		let _ = T::Fee::get_and_store((asset_id, asset_state.reserve));

		let safe_withdrawal = asset_state.tradable.is_safe_withdrawal();
		// Skip price check if safe withdrawal - trading disabled.
		if !safe_withdrawal {
			T::PriceBarrier::ensure_price(
				&who,
				T::HubAssetId::get(),
				asset_id,
				EmaPrice::new(asset_state.hub_reserve, asset_state.reserve),
			)
			.map_err(|_| Error::<T>::PriceDifferenceTooHigh)?;
		}
		let ext_asset_price = T::ExternalPriceOracle::get_price(T::HubAssetId::get(), asset_id)?;

		if ext_asset_price.is_zero() {
			return Err(Error::<T>::InvalidOraclePrice.into());
		}
		let withdrawal_fee = hydra_dx_math::omnipool::calculate_withdrawal_fee(
			asset_state.price().ok_or(ArithmeticError::DivisionByZero)?,
			FixedU128::checked_from_rational(ext_asset_price.n, ext_asset_price.d)
				.defensive_ok_or(Error::<T>::InvalidOraclePrice)?,
			T::MinWithdrawalFee::get(),
		);

		let state_changes = hydra_dx_math::omnipool::calculate_remove_liquidity_state_changes(
			&(&asset_state).into(),
			amount,
			&(&position).into(),
			withdrawal_fee,
		)
		.ok_or(ArithmeticError::Overflow)?;

		ensure!(
			*state_changes.asset.delta_reserve >= min_limit,
			Error::<T>::SlippageLimit
		);

		let new_asset_state = asset_state
			.delta_update(&state_changes.asset)
			.ok_or(ArithmeticError::Overflow)?;

		// Update position state
		let updated_position = position
			.delta_update(
				&state_changes.delta_position_reserve,
				&state_changes.delta_position_shares,
			)
			.ok_or(ArithmeticError::Overflow)?;

		T::Currency::transfer(
			asset_id,
			&Self::protocol_account(),
			&who,
			*state_changes.asset.delta_reserve,
			ExistenceRequirement::AllowDeath,
		)?;

		// burn only difference between delta hub and lp hub amount.
		Self::update_hub_asset_liquidity(
			&state_changes
				.asset
				.total_delta_hub_reserve()
				.merge(BalanceUpdate::Increase(state_changes.lp_hub_amount))
				.ok_or(ArithmeticError::Overflow)?,
		)?;

		// LP receives some hub asset
		Self::process_hub_amount(state_changes.lp_hub_amount, &who)?;

		if updated_position.shares == Balance::zero() {
			// All liquidity removed, remove position and burn NFT instance

			<Positions<T>>::remove(position_id);
			T::NFTHandler::burn(&T::NFTCollectionId::get(), &position_id, Some(&who))?;

			Self::deposit_event(Event::PositionDestroyed {
				position_id,
				owner: who.clone(),
			});
		} else {
			Self::deposit_event(Event::PositionUpdated {
				position_id,
				owner: who.clone(),
				asset: asset_id,
				amount: updated_position.amount,
				shares: updated_position.shares,
				price: updated_position
					.price_from_rational()
					.ok_or(ArithmeticError::DivisionByZero)?,
			});

			<Positions<T>>::insert(position_id, updated_position);
		}

		// Callback hook info
		let info: AssetInfo<T::AssetId, Balance> = AssetInfo::new(
			asset_id,
			&asset_state,
			&new_asset_state,
			&state_changes.asset,
			safe_withdrawal,
		);

		Self::set_asset_state(asset_id, new_asset_state);

		Self::deposit_event(Event::LiquidityRemoved {
			who,
			position_id,
			asset_id,
			shares_removed: amount,
			fee: withdrawal_fee,
		});

		T::OmnipoolHooks::on_liquidity_changed(origin, info)?;

		Self::ensure_liquidity_invariant((asset_id, asset_state, new_asset_state))?;

		Ok(*state_changes.asset.delta_reserve)
	}

	fn hub_balance_excluding_swap_assets(
		asset_in: T::AssetId,
		asset_in_state: &AssetReserveState<Balance>,
		asset_out: T::AssetId,
		asset_out_state: &AssetReserveState<Balance>,
	) -> Result<Balance, DispatchError> {
		let hub_supply = T::Currency::free_balance(T::HubAssetId::get(), &Self::protocol_account());

		let mut sum_asset_hub_reserves = asset_in_state
			.hub_reserve
			.checked_add(asset_out_state.hub_reserve)
			.ok_or(Error::<T>::InvariantError)?;

		let hdx_id = T::HdxAssetId::get();
		if hdx_id != asset_in && hdx_id != asset_out {
			let hdx_state = Self::load_asset_state(hdx_id)?;
			sum_asset_hub_reserves = sum_asset_hub_reserves
				.checked_add(hdx_state.hub_reserve)
				.ok_or(Error::<T>::InvariantError)?;
		}

		debug_assert!(
			hub_supply >= sum_asset_hub_reserves,
			"Omnipool hub supply less than sum of asset hub reserves"
		);
		ensure!(
			hub_supply >= sum_asset_hub_reserves,
			Error::<T>::InvalidOmnipoolHubReserve
		);

		Ok(hub_supply.saturating_sub(sum_asset_hub_reserves))
	}

	fn ensure_trade_invariant(
		asset_in: (T::AssetId, AssetReserveState<Balance>, AssetReserveState<Balance>),
		asset_out: (T::AssetId, AssetReserveState<Balance>, AssetReserveState<Balance>),
		hub_balance_excluding_swap_assets: Balance,
	) -> DispatchResult {
		let r: DispatchResult = (|| {
			let asset_in_id = asset_in.0;
			let asset_out_id = asset_out.0;
			let old_in_state = &asset_in.1;
			let new_in_state = &asset_in.2;

			// Per-asset R·Q monotone on the input side. Uses in-memory values
			// (trade-math result) — this is the curve-shape check.
			let in_new_reserve = U256::from(new_in_state.reserve);
			let in_new_hub_reserve = U256::from(new_in_state.hub_reserve);
			let in_old_reserve = U256::from(old_in_state.reserve);
			let in_old_hub_reserve = U256::from(old_in_state.hub_reserve);

			let rq_before = in_old_reserve
				.checked_mul(in_old_hub_reserve)
				.ok_or(Error::<T>::InvariantError)?;
			let rq_after = in_new_reserve
				.checked_mul(in_new_hub_reserve)
				.ok_or(Error::<T>::InvariantError)?;
			ensure!(rq_after >= rq_before, Error::<T>::InvariantError);

			let in_store = <Assets<T>>::get(asset_in_id).ok_or(Error::<T>::InvariantError)?;
			let out_store = <Assets<T>>::get(asset_out_id).ok_or(Error::<T>::InvariantError)?;

			let mut expected_hub_supply = hub_balance_excluding_swap_assets
				.checked_add(in_store.hub_reserve)
				.ok_or(Error::<T>::InvariantError)?
				.checked_add(out_store.hub_reserve)
				.ok_or(Error::<T>::InvariantError)?;

			let hdx_id = T::HdxAssetId::get();
			if hdx_id != asset_in_id && hdx_id != asset_out_id {
				let hdx_store = <Assets<T>>::get(hdx_id).ok_or(Error::<T>::InvariantError)?;
				expected_hub_supply = expected_hub_supply
					.checked_add(hdx_store.hub_reserve)
					.ok_or(Error::<T>::InvariantError)?;
			}

			let actual_hub_supply = T::Currency::free_balance(T::HubAssetId::get(), &Self::protocol_account());
			ensure!(expected_hub_supply == actual_hub_supply, Error::<T>::InvariantError);

			Ok(())
		})();
		debug_assert!(r.is_ok(), "Omnipool trade invariant: {r:?}");
		r
	}

	fn ensure_liquidity_invariant(
		asset: (T::AssetId, AssetReserveState<Balance>, AssetReserveState<Balance>),
	) -> DispatchResult {
		let r: DispatchResult = (|| {
			let old_state = &asset.1;
			let new_state = &asset.2;

			let new_reserve = U256::from(new_state.reserve);
			let new_hub_reserve = U256::from(new_state.hub_reserve);
			let old_reserve = U256::from(old_state.reserve);
			let old_hub_reserve = U256::from(old_state.hub_reserve);

			let one = U256::from(1_000_000_000_000u128);

			let left = new_hub_reserve
				.saturating_sub(one)
				.checked_mul(old_reserve)
				.ok_or(Error::<T>::InvariantError)?;
			let middle = old_hub_reserve
				.checked_mul(new_reserve)
				.ok_or(Error::<T>::InvariantError)?;
			let right = new_hub_reserve
				.checked_add(one)
				.ok_or(Error::<T>::InvariantError)?
				.checked_mul(old_reserve)
				.ok_or(Error::<T>::InvariantError)?;

			ensure!(left <= middle, Error::<T>::InvariantError);
			ensure!(middle <= right, Error::<T>::InvariantError);

			Ok(())
		})();
		debug_assert!(r.is_ok(), "Omnipool liquidity invariant: {r:?}");
		r
	}
}
