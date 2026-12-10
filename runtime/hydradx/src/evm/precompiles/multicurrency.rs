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

use crate::evm::erc20_currency::Function;
use crate::evm::precompiles::pricing::WeightInfo as PrecompileWeightInfo;
use crate::evm::precompiles::{revert, revert_custom_error};
use crate::{
	evm::{
		precompiles::{
			erc20_mapping::HydraErc20Mapping,
			handle::{EvmDataWriter, FunctionModifier, PrecompileHandleExt},
			substrate::RuntimeHelper,
			succeed, Address, Output,
		},
		ExtendedAddressMapping,
	},
	Currencies,
};
use codec::{Encode, EncodeLike};
use ethabi::Token;
use frame_support::traits::StorageInfoTrait;
use frame_support::traits::{ExistenceRequirement, IsType, OriginTrait};
use frame_support::weights::Weight;
use hydradx_traits::evm::nested_evm;
use hydradx_traits::evm::{Erc20Encoding, InspectEvmAccounts};
use hydradx_traits::registry::Inspect as InspectRegistry;
use orml_traits::{MultiCurrency as MultiCurrencyT, MultiCurrency};
use pallet_evm::ExitError;
use pallet_evm::{AddressMapping, ExitRevert, Precompile, PrecompileFailure, PrecompileHandle, PrecompileResult};
use primitive_types::{H160, U256};
use primitives::{constants::chain::CORE_ASSET_ID, AssetId, Balance};
use sp_runtime::traits::Dispatchable;
use sp_std::marker::PhantomData;

type PrecompileWeights = crate::weights::evm_precompiles::HydraWeight<crate::Runtime>;

// `ApprovedContract` and `Allowances` are pallet-private: 32-byte prefix, blake2_128-concat keys, value
const APPROVED_CONTRACT_ENTRY_SIZE: u64 = 32 + (16 + 20);
const ALLOWANCE_ENTRY_SIZE: u64 = 32 + (16 + 4) + 2 * (16 + 20) + 16;

pub struct MultiCurrencyPrecompile<Runtime>(PhantomData<Runtime>);

impl<Runtime> Precompile for MultiCurrencyPrecompile<Runtime>
where
	Runtime: frame_system::Config
		+ pallet_evm::Config
		+ pallet_asset_registry::Config
		+ pallet_currencies::Config
		+ pallet_evm_accounts::Config
		+ pallet_circuit_breaker::Config,
	AssetId: EncodeLike<<Runtime as pallet_asset_registry::Config>::AssetId>,
	<<Runtime as frame_system::Config>::RuntimeCall as Dispatchable>::RuntimeOrigin: OriginTrait,
	<Runtime as pallet_asset_registry::Config>::AssetId: From<AssetId>,
	Currencies: MultiCurrency<Runtime::AccountId, CurrencyId = AssetId, Balance = Balance>,
	pallet_currencies::Pallet<Runtime>: MultiCurrency<Runtime::AccountId, CurrencyId = AssetId, Balance = Balance>,
	<Runtime as frame_system::Config>::AccountId:
		From<sp_runtime::AccountId32> + IsType<sp_runtime::AccountId32> + AsRef<[u8; 32]>,
{
	fn execute(handle: &mut impl PrecompileHandle) -> PrecompileResult {
		let address = handle.code_address();
		if let Some(asset_id) = HydraErc20Mapping::decode_evm_address(address) {
			log::debug!(target: "evm", "multicurrency: currency id: {asset_id:?}");

			let selector = handle.read_selector()?;

			handle.check_function_modifier(match selector {
				Function::Transfer => FunctionModifier::NonPayable,
				Function::TransferFrom => FunctionModifier::NonPayable,
				Function::Approve => FunctionModifier::NonPayable,
				Function::Mint => FunctionModifier::NonPayable,
				Function::Burn => FunctionModifier::NonPayable,
				_ => FunctionModifier::View,
			})?;

			return match selector {
				Function::Name => Self::name(asset_id, handle),
				Function::Symbol => Self::symbol(asset_id, handle),
				Function::Decimals => Self::decimals(asset_id, handle),
				Function::TotalSupply => Self::total_supply(asset_id, handle),
				Function::BalanceOf => Self::balance_of(asset_id, handle),
				Function::Transfer => Self::transfer(asset_id, handle),
				Function::Allowance => Self::allowance(asset_id, handle),
				Function::Approve => Self::approve(asset_id, handle),
				Function::TransferFrom => Self::transfer_from(asset_id, handle),
				Function::Mint => Self::mint(asset_id, handle),
				Function::Burn => Self::burn(asset_id, handle),
			};
		}
		Err(PrecompileFailure::Revert {
			exit_status: ExitRevert::Reverted,
			output: "invalid currency id".into(),
		})
	}
}

impl<Runtime> MultiCurrencyPrecompile<Runtime>
where
	Runtime: frame_system::Config
		+ pallet_evm::Config
		+ pallet_asset_registry::Config
		+ pallet_currencies::Config
		+ pallet_evm_accounts::Config
		+ pallet_circuit_breaker::Config,
	AssetId: EncodeLike<<Runtime as pallet_asset_registry::Config>::AssetId>,
	<Runtime as pallet_asset_registry::Config>::AssetId: From<AssetId>,
	Currencies: MultiCurrency<Runtime::AccountId, CurrencyId = AssetId, Balance = Balance>,
	pallet_currencies::Pallet<Runtime>: MultiCurrency<Runtime::AccountId, CurrencyId = AssetId, Balance = Balance>,
	<Runtime as frame_system::Config>::AccountId:
		From<sp_runtime::AccountId32> + IsType<sp_runtime::AccountId32> + AsRef<[u8; 32]>,
	<<Runtime as frame_system::Config>::RuntimeCall as Dispatchable>::RuntimeOrigin: OriginTrait,
{
	fn name(asset_id: AssetId, handle: &mut impl PrecompileHandle) -> PrecompileResult {
		handle.record_cost(RuntimeHelper::<Runtime>::db_read_gas_cost())?;

		// Parse input
		let input = handle.read_input()?;
		input.expect_arguments(0)?;

		match <pallet_asset_registry::Pallet<Runtime>>::asset_name(asset_id.into()) {
			Some(name) => {
				log::debug!(target: "evm", "multicurrency: symbol: {name:?}");

				let encoded = Output::encode_bytes(name.as_slice());

				Ok(succeed(encoded))
			}
			None => Err(PrecompileFailure::Error {
				exit_status: pallet_evm::ExitError::Other("Non-existing asset.".into()),
			}),
		}
	}

	fn symbol(asset_id: AssetId, handle: &mut impl PrecompileHandle) -> PrecompileResult {
		handle.record_cost(RuntimeHelper::<Runtime>::db_read_gas_cost())?;

		// Parse input
		let input = handle.read_input()?;
		input.expect_arguments(0)?;

		match <pallet_asset_registry::Pallet<Runtime>>::asset_symbol(asset_id.into()) {
			Some(symbol) => {
				log::debug!(target: "evm", "multicurrency: name: {symbol:?}");

				let encoded = Output::encode_bytes(symbol.as_slice());

				Ok(succeed(encoded))
			}
			None => Err(PrecompileFailure::Error {
				exit_status: pallet_evm::ExitError::Other("Non-existing asset.".into()),
			}),
		}
	}

	fn decimals(asset_id: AssetId, handle: &mut impl PrecompileHandle) -> PrecompileResult {
		handle.record_cost(RuntimeHelper::<Runtime>::db_read_gas_cost())?;

		// Parse input
		let input = handle.read_input()?;
		input.expect_arguments(0)?;

		match <pallet_asset_registry::Pallet<Runtime>>::decimals(asset_id.into()) {
			Some(decimals) => {
				log::debug!(target: "evm", "multicurrency: decimals: {decimals:?}");

				let encoded = Output::encode_uint::<u8>(decimals);

				Ok(succeed(encoded))
			}
			None => Err(PrecompileFailure::Error {
				exit_status: pallet_evm::ExitError::Other("Non-existing asset.".into()),
			}),
		}
	}

	fn total_supply(asset_id: AssetId, handle: &mut impl PrecompileHandle) -> PrecompileResult {
		Self::read_registry(handle, asset_id)?;
		Self::read_issuance(handle, asset_id)?;

		// Parse input
		let input = handle.read_input()?;
		input.expect_arguments(0)?;

		let total_issuance = Self::with_nested_evm(handle, || Currencies::total_issuance(asset_id))?;

		log::debug!(target: "evm", "multicurrency: totalSupply: {total_issuance:?}");

		let encoded = Output::encode_uint::<u128>(total_issuance);

		Ok(succeed(encoded))
	}

	fn balance_of(asset_id: AssetId, handle: &mut impl PrecompileHandle) -> PrecompileResult {
		Self::read::<pallet_evm_accounts::AccountExtension<crate::Runtime>>(handle)?;
		Self::read_registry(handle, asset_id)?;
		Self::read_balance(handle, asset_id)?;

		// Parse input
		let mut input = handle.read_input()?;
		input.expect_arguments(1)?;

		let owner: H160 = input.read::<Address>()?.into();
		let who: Runtime::AccountId = ExtendedAddressMapping::into_account_id(owner).into(); //TODO: use pallet?

		let free_balance = Self::with_nested_evm(handle, || Currencies::free_balance(asset_id, &who))?;

		log::debug!(target: "evm", "multicurrency: balanceOf: {free_balance:?}");

		let encoded = Output::encode_uint::<u128>(free_balance);

		Ok(succeed(encoded))
	}

	fn transfer(asset_id: AssetId, handle: &mut impl PrecompileHandle) -> PrecompileResult {
		// both account mappings
		Self::read::<pallet_evm_accounts::AccountExtension<crate::Runtime>>(handle)?;
		Self::read::<pallet_evm_accounts::AccountExtension<crate::Runtime>>(handle)?;
		Self::charge_weight(handle, Self::transfer_weight(asset_id))?;

		// Parse input
		let mut input = handle.read_input()?;
		input.expect_arguments(2)?;

		let to: H160 = input.read::<Address>()?.into();
		let amount = input.read::<Balance>()?;

		let origin = ExtendedAddressMapping::into_account_id(handle.context().caller);
		let to = ExtendedAddressMapping::into_account_id(to);

		log::debug!(target: "evm", "multicurrency: transfer from: {origin:?}, to: {to:?}, amount: {amount:?}");

		Self::with_nested_evm(handle, || {
			<pallet_currencies::Pallet<Runtime> as MultiCurrency<Runtime::AccountId>>::transfer(
				asset_id,
				&(<sp_runtime::AccountId32 as Into<Runtime::AccountId>>::into(origin)),
				&(<sp_runtime::AccountId32 as Into<Runtime::AccountId>>::into(to)),
				amount,
				ExistenceRequirement::AllowDeath,
			)
		})?
		.map_err(|e| PrecompileFailure::Revert {
			exit_status: ExitRevert::Reverted,
			output: e.encode(),
		})?;

		Ok(succeed(EvmDataWriter::new().write(true).build()))
	}

	fn allowance(asset_id: AssetId, handle: &mut impl PrecompileHandle) -> PrecompileResult {
		RuntimeHelper::<Runtime>::record_read_of(handle, APPROVED_CONTRACT_ENTRY_SIZE)?;
		RuntimeHelper::<Runtime>::record_read_of(handle, ALLOWANCE_ENTRY_SIZE)?;

		// Parse input
		let mut input = handle.read_input()?;
		input.expect_arguments(2)?;

		let owner: H160 = input.read::<Address>()?.into();
		let spender: H160 = input.read::<Address>()?.into();

		let allowance =
			if <pallet_evm_accounts::Pallet<Runtime> as InspectEvmAccounts<Runtime::AccountId>>::is_approved_contract(
				spender,
			) {
				Balance::MAX
			} else {
				pallet_evm_accounts::Pallet::<Runtime>::get_allowance(asset_id.into(), owner, spender)
			};

		let encoded = Output::encode_uint::<u128>(allowance);
		Ok(succeed(encoded))
	}

	fn approve(asset_id: AssetId, handle: &mut impl PrecompileHandle) -> PrecompileResult {
		RuntimeHelper::<Runtime>::record_read_of(handle, ALLOWANCE_ENTRY_SIZE)?;
		handle.record_cost(RuntimeHelper::<Runtime>::db_write_gas_cost())?;

		let mut input = handle.read_input()?;
		input.expect_arguments(2)?;

		let spender: H160 = input.read::<Address>()?.into();
		let amount: Balance = input.read::<Balance>()?;

		let owner: H160 = handle.context().caller;

		if amount != 0 && pallet_evm_accounts::Pallet::<Runtime>::get_allowance(asset_id.into(), owner, spender) == 0 {
			handle.record_external_cost(None, None, Some(ALLOWANCE_ENTRY_SIZE))?;
		}
		pallet_evm_accounts::Pallet::<Runtime>::set_allowance(asset_id.into(), owner, spender, amount);

		crate::evm::precompiles::emit_approval_log(handle, owner, spender, U256::from(amount))?;

		Ok(succeed(EvmDataWriter::new().write(true).build()))
	}

	fn transfer_from(asset_id: AssetId, handle: &mut impl PrecompileHandle) -> PrecompileResult {
		// approved-contract flag, allowance and both account mappings
		RuntimeHelper::<Runtime>::record_read_of(handle, APPROVED_CONTRACT_ENTRY_SIZE)?;
		RuntimeHelper::<Runtime>::record_read_of(handle, ALLOWANCE_ENTRY_SIZE)?;
		Self::read::<pallet_evm_accounts::AccountExtension<crate::Runtime>>(handle)?;
		Self::read::<pallet_evm_accounts::AccountExtension<crate::Runtime>>(handle)?;
		Self::charge_weight(handle, Self::transfer_weight(asset_id))?;

		// Parse input
		let mut input = handle.read_input()?;
		input.expect_arguments(3)?;

		let origin: H160 = handle.context().caller;
		let from: H160 = input.read::<Address>()?.into();
		let to: H160 = input.read::<Address>()?.into();
		let amount = input.read::<Balance>()?;

		let spender_is_approved =
			<pallet_evm_accounts::Pallet<Runtime> as InspectEvmAccounts<Runtime::AccountId>>::is_approved_contract(
				origin,
			);

		if !spender_is_approved {
			let allowed: Balance = pallet_evm_accounts::Pallet::<Runtime>::get_allowance(asset_id.into(), from, origin);

			if allowed < amount {
				return Err(revert("ERC20: insufficient allowance"));
			}

			// Some ERC-20 tokens treat `type(uint256).max` as an “infinite allowance” and do not decrement it
			// on `transferFrom`. We mirror that behavior: if `allowed == Balance::MAX`, we skip updating the
			// stored allowance; otherwise we decrement by `amount`.
			if allowed != Balance::MAX {
				handle.record_cost(RuntimeHelper::<Runtime>::db_write_gas_cost())?;
				pallet_evm_accounts::Pallet::<Runtime>::set_allowance(
					asset_id.into(),
					from,
					origin,
					allowed.saturating_sub(amount),
				);
			}
		}

		let from = ExtendedAddressMapping::into_account_id(from);
		let to = ExtendedAddressMapping::into_account_id(to);

		log::debug!(target: "evm", "multicurrency: transferFrom from: {from:?}, to: {to:?}, amount: {amount:?}");

		Self::with_nested_evm(handle, || {
			<pallet_currencies::Pallet<Runtime> as MultiCurrency<Runtime::AccountId>>::transfer(
				asset_id,
				&(<sp_runtime::AccountId32 as Into<Runtime::AccountId>>::into(from)),
				&(<sp_runtime::AccountId32 as Into<Runtime::AccountId>>::into(to)),
				amount,
				ExistenceRequirement::AllowDeath,
			)
		})?
		.map_err(|e| PrecompileFailure::Revert {
			exit_status: ExitRevert::Reverted,
			output: e.encode(),
		})?;

		Ok(succeed(EvmDataWriter::new().write(true).build()))
	}

	/// INttToken mint: only the NTT minter bound to the asset can call it. Over-limit mints take
	/// the deposit's PostDeposit circuit-breaker path (reserve excess + lockdown), same as XCM.
	fn mint(asset_id: AssetId, handle: &mut impl PrecompileHandle) -> PrecompileResult {
		Self::read::<pallet_evm_accounts::NttMinters<crate::Runtime>>(handle)?;
		Self::read::<pallet_evm_accounts::AccountExtension<crate::Runtime>>(handle)?;
		Self::charge_weight(handle, <PrecompileWeights as PrecompileWeightInfo>::currency_deposit())?;

		// Parse input
		let mut input = handle.read_input()?;
		input.expect_arguments(2)?;

		let to: H160 = input.read::<Address>()?.into();
		let amount = input.read::<Balance>()?;

		Self::ensure_ntt_minter(asset_id, handle.context().caller)?;

		let to = ExtendedAddressMapping::into_account_id(to);

		log::debug!(target: "evm", "multicurrency: mint to: {to:?}, amount: {amount:?}");

		Self::with_nested_evm(handle, || {
			<pallet_currencies::Pallet<Runtime> as MultiCurrency<Runtime::AccountId>>::deposit(
				asset_id,
				&(<sp_runtime::AccountId32 as Into<Runtime::AccountId>>::into(to)),
				amount,
			)
		})?
		.map_err(|e| PrecompileFailure::Revert {
			exit_status: ExitRevert::Reverted,
			output: e.encode(),
		})?;

		Ok(succeed(EvmDataWriter::new().build()))
	}

	/// INttToken burn: burns the caller's own balance; only the NTT minter can call it.
	fn burn(asset_id: AssetId, handle: &mut impl PrecompileHandle) -> PrecompileResult {
		Self::read::<pallet_evm_accounts::NttMinters<crate::Runtime>>(handle)?;
		Self::read::<pallet_evm_accounts::AccountExtension<crate::Runtime>>(handle)?;
		Self::read_registry(handle, asset_id)?;
		Self::read_balance(handle, asset_id)?;
		Self::charge_weight(handle, <PrecompileWeights as PrecompileWeightInfo>::currency_withdraw())?;

		// Parse input
		let mut input = handle.read_input()?;
		input.expect_arguments(1)?;

		let amount = input.read::<Balance>()?;

		let caller = handle.context().caller;
		Self::ensure_ntt_minter(asset_id, caller)?;

		let from: Runtime::AccountId = <sp_runtime::AccountId32 as Into<Runtime::AccountId>>::into(
			ExtendedAddressMapping::into_account_id(caller),
		);

		let balance = Self::with_nested_evm(handle, || {
			<pallet_currencies::Pallet<Runtime> as MultiCurrency<Runtime::AccountId>>::free_balance(asset_id, &from)
		})?;
		if balance < amount {
			return Err(revert_custom_error(
				"InsufficientBalance(uint256,uint256)",
				&[Token::Uint(U256::from(balance)), Token::Uint(U256::from(amount))],
			));
		}

		log::debug!(target: "evm", "multicurrency: burn from: {from:?}, amount: {amount:?}");

		Self::with_nested_evm(handle, || {
			<pallet_currencies::Pallet<Runtime> as MultiCurrency<Runtime::AccountId>>::withdraw(
				asset_id,
				&from,
				amount,
				ExistenceRequirement::AllowDeath,
			)
		})?
		.map_err(|e| PrecompileFailure::Revert {
			exit_status: ExitRevert::Reverted,
			output: e.encode(),
		})?;

		Ok(succeed(EvmDataWriter::new().build()))
	}

	fn read<S: StorageInfoTrait>(handle: &mut impl PrecompileHandle) -> Result<(), PrecompileFailure> {
		RuntimeHelper::<Runtime>::record_read::<S>(handle)?;
		Ok(())
	}

	/// the contract lookup behind a non-native asset: its kind, then its location
	fn read_registry(handle: &mut impl PrecompileHandle, asset_id: AssetId) -> Result<(), PrecompileFailure> {
		if asset_id != CORE_ASSET_ID {
			Self::read::<pallet_asset_registry::Assets<crate::Runtime>>(handle)?;
			Self::read::<pallet_asset_registry::AssetLocations<crate::Runtime>>(handle)?;
		}
		Ok(())
	}

	fn read_balance(handle: &mut impl PrecompileHandle, asset_id: AssetId) -> Result<(), PrecompileFailure> {
		if asset_id == CORE_ASSET_ID {
			Self::read::<frame_system::Account<crate::Runtime>>(handle)
		} else {
			Self::read::<orml_tokens::Accounts<crate::Runtime>>(handle)
		}
	}

	fn read_issuance(handle: &mut impl PrecompileHandle, asset_id: AssetId) -> Result<(), PrecompileFailure> {
		if asset_id == CORE_ASSET_ID {
			Self::read::<pallet_balances::TotalIssuance<crate::Runtime>>(handle)
		} else {
			Self::read::<orml_tokens::TotalIssuance<crate::Runtime>>(handle)
		}
	}

	fn charge_weight(handle: &mut impl PrecompileHandle, weight: Weight) -> Result<(), PrecompileFailure> {
		RuntimeHelper::<Runtime>::record_weight(handle, weight)?;
		Ok(())
	}

	fn transfer_weight(asset_id: AssetId) -> Weight {
		if asset_id == CORE_ASSET_ID {
			<PrecompileWeights as PrecompileWeightInfo>::currency_transfer_native()
		} else {
			<PrecompileWeights as PrecompileWeightInfo>::currency_transfer()
		}
	}

	/// runs `f` and charges the nested evm calls it makes, capped at what the caller can still pay
	fn with_nested_evm<T>(handle: &mut impl PrecompileHandle, f: impl FnOnce() -> T) -> Result<T, PrecompileFailure> {
		let remaining_gas = handle.remaining_gas();
		// the proof the remaining gas could pay for, as frontier limits a direct call
		let proof_budget = remaining_gas
			/ <<Runtime as pallet_evm::Config>::GasLimitPovSizeRatio as frame_support::traits::Get<u64>>::get();
		let (result, usage) = nested_evm::meter(Some(remaining_gas), Some(proof_budget), f);
		handle.record_cost(usage.gas)?;
		handle.record_external_cost(None, Some(usage.weight.proof_size()), None)?;
		if usage.out_of_budget {
			return Err(PrecompileFailure::Error {
				exit_status: ExitError::OutOfGas,
			});
		}
		Ok(result)
	}

	fn ensure_ntt_minter(asset_id: AssetId, caller: H160) -> Result<(), PrecompileFailure> {
		let asset_id: <Runtime as pallet_evm_accounts::Config>::AssetId = asset_id.into();
		match pallet_evm_accounts::Pallet::<Runtime>::ntt_minter(asset_id) {
			Some(minter) if minter == caller => Ok(()),
			_ => Err(revert_custom_error(
				"CallerNotMinter(address)",
				&[Token::Address(caller)],
			)),
		}
	}
}
