//                    :                     $$\   $$\                 $$\                    $$$$$$$\  $$\   $$\
//                  !YJJ^                   $$ |  $$ |                $$ |                   $$  __$$\ $$ |  $$ |
//                7B5. ~B5^                 $$ |  $$ |$$\   $$\  $$$$$$$ | $$$$$$\  $$$$$$\  $$ |  $$ |\$$\ $$  |
//             .?B@G    ~@@P~               $$$$$$$$ |$$ |  $$ |$$  __$$ |$$  __$$\ \____$$\ $$ |  $$ | \$$$$  /
//           :?#@@@Y    .&@@@P!.            $$  __$$ |$$ |  $$ |$$ /  $$ |$$ |  \__|$$$$$$$ |$$ |  $$ | $$  $$<
//         ^?J^7P&@@!  .5@@#Y~!J!.          $$ |  $$ |$$ |  $$ |$$ |  $$ |$$ |     $$  __$$ |$$ |  $$ |$$  /\$$\
//       ^JJ!.   :!J5^ ?5?^    ^?Y7.        $$ |  $$ |\$$$$$$$ |\$$$$$$$ |$$ |     \$$$$$$$ |$$$$$$$  |$$ /  $$ |
//     ~PP: 7#B5!.         :?P#G: 7G?.      \__|  \__| \____$$ | \_______|\__|      \_______|\_______/ \__|  \__|
//  .!P@G    7@@@#Y^    .!P@@@#.   ~@&J:              $$\   $$ |
//  !&@@J    :&@@@@P.   !&@@@@5     #@@P.             \$$$$$$  |
//   :J##:   Y@@&P!      :JB@@&~   ?@G!                \______/
//     .?P!.?GY7:   .. .    ^?PP^:JP~
//       .7Y7.  .!YGP^ ?BP?^   ^JJ^         This file is part of https://github.com/galacticcouncil/HydraDX-node
//         .!Y7Y#@@#:   ?@@@G?JJ^           Built with <3 for decentralisation.
//            !G@@@Y    .&@@&J:
//              ^5@#.   7@#?.               Copyright (C) 2021-2023  Intergalactic, Limited (GIB).
//                :5P^.?G7.                 SPDX-License-Identifier: Apache-2.0
//                  :?Y!                    Licensed under the Apache License, Version 2.0 (the "License");
//                                          you may not use this file except in compliance with the License.
//                                          http://www.apache.org/licenses/LICENSE-2.0

use crate::evm::evm_fee::FeeCurrencyOverrideOrDefault;
pub use crate::evm::evm_fee::{clear_evm_fee_payer, evm_fee_payer, set_evm_fee_payer, EvmFeePayerImpl};
pub use crate::evm::gas_to_weight_mapping::FixedHydraGasWeightMapping;
use crate::evm::runner::WrapRunner;
use crate::origins::GeneralAdmin;
use crate::types::TenMinutesOraclePrice;
pub use crate::{
	evm::accounts_conversion::{ExtendedAddressMapping, FindAuthorTruncated},
	AssetLocation, Aura, NORMAL_DISPATCH_RATIO,
};
use crate::{AssetRegistry, FeePriceOracle, MultiTransactionPayment, Runtime};
pub use fp_evm::GenesisAccount as EvmGenesisAccount;
use frame_support::traits::ConstBool;
use frame_support::{
	dispatch::RawOrigin,
	parameter_types,
	sp_runtime::traits::One,
	traits::{EitherOf, FindAuthor},
	weights::{constants::WEIGHT_REF_TIME_PER_SECOND, Weight},
	ConsensusEngineId,
};
use frame_system::EnsureRoot;
use hydradx_adapters::price::ConvertBalance;
use hydradx_traits::{evm::InspectEvmAccounts, oracle::OraclePeriod};
use orml_tokens::CurrencyAdapter;
use pallet_currencies::fungibles::FungibleCurrencies;
use pallet_evm::{EnsureAddressOrigin, EnsureCreateOrigin, FrameSystemAccountProvider};
use pallet_transaction_payment::Multiplier;
use primitives::{constants::chain::MAXIMUM_BLOCK_WEIGHT, AssetId, EvmAddress};
use sp_arithmetic::FixedU128;
use sp_core::{crypto::AccountId32, Get, U256};

pub mod aave_trade_executor;
mod accounts_conversion;
pub(crate) mod erc20_currency;
pub mod event_logs;
pub mod evm_error_decoder;
mod evm_fee;
pub mod executor;
mod gas_to_weight_mapping;
pub mod permit;
pub mod precompiles;
mod runner;
pub mod synthetic_logs;
pub mod uniswap_v3_trade_executor;

use crate::circuit_breaker::IgnoreWithdrawFuse;
pub use erc20_currency::Erc20Currency;
pub use erc20_currency::Function;
pub use erc20_currency::HOLDING_ADDRESS;
pub use executor::Executor;
pub use primitives::AccountId as AccountIdType;

// Current approximation of the gas per second consumption considering
// EVM execution over compiled WASM (on 4.4Ghz CPU).
// Given the 500ms Weight, from which 75% only are used for transactions,
// the total EVM execution gas limit is: GAS_PER_SECOND * 0.500 * 0.75 ~=
// 15_000_000.
pub const GAS_PER_SECOND: u64 = 40_000_000;
// Approximate ratio of the amount of Weight per Gas.
const WEIGHT_PER_GAS: u64 = WEIGHT_REF_TIME_PER_SECOND / GAS_PER_SECOND;

// Fixed gas price of 0.016 gwei per gas
pub const DEFAULT_BASE_FEE_PER_GAS: u128 = 15_000_000;

parameter_types! {
	// We allow for a 75% fullness of a 0.5s block
	pub BlockGasLimit: U256 = U256::from(NORMAL_DISPATCH_RATIO * MAXIMUM_BLOCK_WEIGHT.ref_time() / WEIGHT_PER_GAS);
	// Fallback to BlockGasLimit
	pub TransactionGasLimit: Option<U256> = None;

	pub PrecompilesValue: precompiles::HydraDXPrecompiles<Runtime> = precompiles::HydraDXPrecompiles::<_>::new();
	pub WeightPerGas: Weight = Weight::from_parts(WEIGHT_PER_GAS, 0);
}

// evm gas denomination, pinned by asset id: resolving it through the xcm location would zero the
// gas asset the moment the registry entry moves (mrl→ntt repoint of asset 20 to the local erc20).
pub const WETH_ASSET_ID: AssetId = 20;

pub struct WethAssetId;
impl Get<AssetId> for WethAssetId {
	fn get() -> AssetId {
		WETH_ASSET_ID
	}
}

type WethCurrency = CurrencyAdapter<Runtime, WethAssetId>;

parameter_types! {
	pub PostLogContent: pallet_ethereum::PostLogContent = pallet_ethereum::PostLogContent::BlockAndTxnHashes;
}

pub struct TransactionPaymentMultiplier;

impl Get<Multiplier> for TransactionPaymentMultiplier {
	fn get() -> Multiplier {
		crate::TransactionPayment::next_fee_multiplier()
	}
}

pub const USDT: AssetId = 10u32;

parameter_types! {
	/// The amount of gas per pov. A ratio of 4 if we convert ref_time to gas and we compare
	/// it with the pov_size for a block. E.g.
	/// ceil(
	///     (max_extrinsic.ref_time() / max_extrinsic.proof_size()) / WEIGHT_PER_GAS
	/// )
	pub const GasLimitPovSizeRatio: u64 = 4;
	/// The amount of gas per storage (in bytes): BLOCK_GAS_LIMIT / BLOCK_STORAGE_LIMIT
	/// The current definition of BLOCK_STORAGE_LIMIT is 40 KB, resulting in a value of 366.
	pub GasLimitStorageGrowthRatio: u64 = 366;

	pub const OracleEvmPeriod: OraclePeriod = OraclePeriod::Short;

	pub const SuicideQuickClearLimit: u32 = 0;
}

pub struct EnsureAddressTruncated<M>(sp_std::marker::PhantomData<M>);

impl<M, OuterOrigin> EnsureAddressOrigin<OuterOrigin> for EnsureAddressTruncated<M>
where
	M: InspectEvmAccounts<AccountId32>,
	OuterOrigin: Into<Result<RawOrigin<AccountId32>, OuterOrigin>> + From<RawOrigin<AccountId32>>,
{
	type Success = AccountId32;

	fn try_address_origin(address: &sp_core::H160, origin: OuterOrigin) -> Result<AccountId32, OuterOrigin> {
		if address.is_zero() {
			return Err(origin);
		}

		origin.into().and_then(|o| match o {
			RawOrigin::Signed(who)
				if who == M::truncated_account_id(*address)
					|| AsRef::<[u8; 32]>::as_ref(&who)[0..20] == address[0..20] =>
			{
				Ok(who)
			}
			r => Err(OuterOrigin::from(r)),
		})
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::RuntimeOrigin;
	use sp_core::H160;

	#[test]
	fn ensure_address_truncated_should_reject_origin_when_evm_address_is_zero() {
		let mut signer = [0u8; 32];
		signer[31] = 0x80;
		let origin = RuntimeOrigin::signed(AccountId32::new(signer));

		assert!(EnsureAddressTruncated::<EvmAccounts<Runtime>>::try_address_origin(&H160::zero(), origin).is_err());
	}

	#[test]
	fn ensure_address_truncated_should_accept_origin_when_non_zero_prefix_matches() {
		let address = H160::from_low_u64_be(1);
		let mut signer = [0u8; 32];
		signer[..20].copy_from_slice(address.as_bytes());
		let account = AccountId32::new(signer);
		let origin = RuntimeOrigin::signed(account.clone());

		let result = EnsureAddressTruncated::<EvmAccounts<Runtime>>::try_address_origin(&address, origin);

		assert!(matches!(result, Ok(who) if who == account));
	}

	#[test]
	fn ensure_address_truncated_should_accept_origin_when_non_zero_mapped_account_matches() {
		let address = H160::from_low_u64_be(1);
		let account = EvmAccounts::<Runtime>::truncated_account_id(address);
		let origin = RuntimeOrigin::signed(account.clone());

		let result = EnsureAddressTruncated::<EvmAccounts<Runtime>>::try_address_origin(&address, origin);

		assert!(matches!(result, Ok(who) if who == account));
	}
}

pub struct EnsureWhitelistedDeployer<M>(sp_std::marker::PhantomData<M>);

impl<M, T> EnsureCreateOrigin<T> for EnsureWhitelistedDeployer<M>
where
	M: InspectEvmAccounts<AccountId32>,
	T: pallet_evm::Config,
{
	fn check_create_origin(address: &EvmAddress) -> Result<(), pallet_evm::Error<T>> {
		if M::can_deploy_contracts(*address) {
			Ok(())
		} else {
			Err(pallet_evm::Error::<T>::CreateOriginNotAllowed)
		}
	}
}

impl pallet_evm::Config for Runtime {
	type AccountProvider = FrameSystemAccountProvider<Runtime>;
	type FeeCalculator = crate::DynamicEvmFee;
	type GasWeightMapping = FixedHydraGasWeightMapping<Self>;
	type WeightPerGas = WeightPerGas;
	type BlockHashMapping = pallet_ethereum::EthereumBlockHashMapping<Self>;
	type CallOrigin = EnsureAddressTruncated<EvmAccounts<Runtime>>;
	type WithdrawOrigin = EnsureAddressTruncated<EvmAccounts<Runtime>>;
	type AddressMapping = ExtendedAddressMapping;
	type Currency = WethCurrency;
	type PrecompilesType = precompiles::HydraDXPrecompiles<Self>;
	type PrecompilesValue = PrecompilesValue;
	type ChainId = crate::EVMChainId;
	type BlockGasLimit = BlockGasLimit;
	type TransactionGasLimit = TransactionGasLimit;
	type Runner = WrapRunner<
		Self,
		pallet_evm::runner::stack::Runner<Self>, // Evm runner that we wrap
		hydradx_adapters::price::FeeAssetBalanceInCurrency<
			Runtime,
			ConvertBalance<TenMinutesOraclePrice>,
			FeeCurrencyOverrideOrDefault, // Get account's fee payment asset
			FungibleCurrencies<Runtime>,  // Account balance inspector
		>,
		FeeCurrencyOverrideOrDefault, // Get account's fee payment asset
	>;
	type OnChargeTransaction = evm_fee::TransferEvmFees<
		evm_fee::DepositEvmFeeToTreasury,
		FeeCurrencyOverrideOrDefault, // Get account's fee payment asset
		WethAssetId,
		ConvertBalance<TenMinutesOraclePrice>,
		FungibleCurrencies<Runtime>, // Multi currency support
		IgnoreWithdrawFuse<Runtime>,
	>;
	type OnCreate = ();
	type FindAuthor = FindAuthorTruncated<Runtime, Aura>;
	type GasLimitPovSizeRatio = GasLimitPovSizeRatio;
	type GasLimitStorageGrowthRatio = GasLimitStorageGrowthRatio;
	type Timestamp = crate::Timestamp;
	type CreateOriginFilter = EnsureWhitelistedDeployer<EvmAccounts<Runtime>>;
	type CreateInnerOriginFilter = ();
	type WeightInfo = pallet_evm::weights::SubstrateWeight<Runtime>;
}

impl pallet_evm_chain_id::Config for Runtime {}

impl pallet_ethereum::Config for Runtime {
	type StateRoot = pallet_ethereum::IntermediateStateRoot<Self::Version>;
	type PostLogContent = PostLogContent;
	type ExtraDataLength = sp_core::ConstU32<1>;
	type AllowUnprotectedTxs = ConstBool<false>;
}

pub struct EvmNonceProvider;
impl pallet_evm_accounts::EvmNonceProvider for EvmNonceProvider {
	fn get_nonce(evm_address: sp_core::H160) -> U256 {
		crate::EVM::account_basic(&evm_address).0.nonce
	}
}

type EvmAccounts<T> = pallet_evm_accounts::Pallet<T>;

impl pallet_evm_accounts::Config for Runtime {
	type EvmNonceProvider = EvmNonceProvider;
	type FeeMultiplier = sp_core::ConstU32<50>;
	type ControllerOrigin = EitherOf<EnsureRoot<Self::AccountId>, GeneralAdmin>;
	// faster than ControllerOrigin (TC majority) so NTT mint/burn can be stopped in minutes
	type NttEmergencyOrigin =
		EitherOf<EnsureRoot<Self::AccountId>, EitherOf<crate::governance::TechCommitteeMajority, GeneralAdmin>>;
	type AssetId = AssetId;
	type Currency = FungibleCurrencies<Runtime>;
	type ExistentialDeposits = AssetRegistry;
	type FeeCurrency = MultiTransactionPayment;
	type WeightInfo = crate::weights::pallet_evm_accounts::HydraWeight<Runtime>;
}

pub struct BaseFeePerGasMultiplier;

impl Get<FixedU128> for BaseFeePerGasMultiplier {
	fn get() -> FixedU128 {
		if crate::Parameters::is_testnet() {
			FixedU128::from_rational(1, 10)
		} else {
			FixedU128::one()
		}
	}
}

parameter_types! {
	pub const DefaultBaseFeePerGas: u128 = DEFAULT_BASE_FEE_PER_GAS;
	pub const MinBaseFeePerGas: u128 = DEFAULT_BASE_FEE_PER_GAS.saturating_div(10);
	pub const MaxBaseFeePerGas: u128 = 14415000000; //To reach 10 dollar per omnipool trade
}

impl pallet_dynamic_evm_fee::Config for Runtime {
	type AssetId = AssetId;
	type DefaultBaseFeePerGas = DefaultBaseFeePerGas;
	type MinBaseFeePerGas = MinBaseFeePerGas;
	type MaxBaseFeePerGas = MaxBaseFeePerGas;
	type FeeMultiplier = TransactionPaymentMultiplier;
	type NativePriceOracle = FeePriceOracle;
	type WethAssetId = WethAssetId;
	type BaseFeePerGasMultiplier = BaseFeePerGasMultiplier;
	type WeightInfo = crate::weights::pallet_dynamic_evm_fee::HydraWeight<Runtime>;
}
