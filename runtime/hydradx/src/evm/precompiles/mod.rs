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

use core::marker::PhantomData;

use crate::evm::precompiles::{
	chainlink_adapter::{is_oracle_address, ChainlinkOraclePrecompile},
	erc20_mapping::is_asset_address,
	multicurrency::MultiCurrencyPrecompile,
};
use codec::{Decode, DecodeLimit};
use frame_support::dispatch::{DispatchClass, GetDispatchInfo, Pays, PostDispatchInfo};
use pallet_evm::{
	AddressMapping, ExitError, ExitRevert, ExitSucceed, IsPrecompileResult, Precompile, PrecompileFailure,
	PrecompileHandle, PrecompileOutput, PrecompileResult, PrecompileSet,
};
use pallet_evm_precompile_simple::{ECRecover, Identity, Ripemd160, Sha256};
use sp_runtime::traits::{Dispatchable, One};

use codec::alloc;
use ethabi::Token;
use frame_support::pallet_prelude::{Get, IsType};
use hex_literal::hex;
use primitive_types::{H160, U256};
use sp_core::crypto::AccountId32;
use sp_std::{borrow::ToOwned, vec::Vec};

pub mod chainlink_adapter;
pub mod costs;
pub mod erc20_mapping;
pub mod handle;
pub mod multicurrency;
pub mod pricing;
pub mod substrate;

pub type EvmResult<T = ()> = Result<T, PrecompileFailure>;

#[cfg(test)]
mod tests;

/// The `address` type of Solidity.
/// H160 could represent 2 types of data (bytes20 and address) that are not encoded the same way.
/// To avoid issues writing H160 is thus not supported.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Address(pub H160);

impl From<H160> for Address {
	fn from(a: H160) -> Address {
		Address(a)
	}
}

impl From<Address> for H160 {
	fn from(a: Address) -> H160 {
		a.0
	}
}

pub struct HydraDXPrecompiles<R>(PhantomData<R>);

impl<R> HydraDXPrecompiles<R> {
	#[allow(clippy::new_without_default)] // We'll never use Default and can't derive it.
	pub fn new() -> Self {
		Self(Default::default())
	}
}

// Same as Moonbean and Centrifuge, should benefit interoperability
// See also
// https://docs.moonbeam.network/builders/pallets-precompiles/precompiles/overview/#precompiled-contract-addresses
pub const DISPATCH_ADDR: H160 = addr(1025);

pub const ECRECOVER: H160 = H160(hex!("0000000000000000000000000000000000000001"));
pub const SHA256: H160 = H160(hex!("0000000000000000000000000000000000000002"));
pub const RIPEMD: H160 = H160(hex!("0000000000000000000000000000000000000003"));
pub const IDENTITY: H160 = H160(hex!("0000000000000000000000000000000000000004"));
pub const MODEXP: H160 = H160(hex!("0000000000000000000000000000000000000005"));
pub const BN_ADD: H160 = H160(hex!("0000000000000000000000000000000000000006"));
pub const BN_MUL: H160 = H160(hex!("0000000000000000000000000000000000000007"));
pub const BN_PAIRING: H160 = H160(hex!("0000000000000000000000000000000000000008"));
pub const BLAKE2F: H160 = H160(hex!("0000000000000000000000000000000000000009"));
pub const CALLPERMIT: H160 = H160(hex!("000000000000000000000000000000000000080a"));
pub const FLASH_LOAN_RECEIVER: H160 = H160(hex!("000000000000000000000000000000000000090a"));
/// Lock-manager precompile address consumed by `LockableAToken.sol`.
pub const LOCK_MANAGER: H160 = H160(hex!("0000000000000000000000000000000000000806"));

pub const ETH_PRECOMPILE_END: H160 = BLAKE2F;

pub fn is_standard_precompile(address: H160) -> bool {
	!address.is_zero() && address <= ETH_PRECOMPILE_END
}

pub struct AllowedFlashLoanCallers;

impl Get<sp_std::vec::Vec<H160>> for AllowedFlashLoanCallers {
	fn get() -> sp_std::vec::Vec<H160> {
		let Some(flash_minter) = pallet_hsm::Pallet::<crate::Runtime>::flash_minter() else {
			log::warn!(target: "precompiles", "No flash minter configured, no flash loan precompile will be available");
			return sp_std::vec![];
		};
		sp_std::vec![flash_minter]
	}
}

/// EVM address of the GIGAHDX aToken contract — the only token allowed to
/// query the lock-manager precompile. Resolved through the asset registry
/// at call time so it tracks any asset-id remapping.
pub struct GigaHdxATokenAddress;

impl Get<H160> for GigaHdxATokenAddress {
	fn get() -> H160 {
		<crate::evm::precompiles::erc20_mapping::HydraErc20Mapping as hydradx_traits::evm::Erc20Mapping<
			primitives::AssetId,
		>>::asset_address(crate::assets::GigaHdxAssetIdConst::get())
	}
}

impl<R> PrecompileSet for HydraDXPrecompiles<R>
where
	R: pallet_evm::Config
		+ pallet_currencies::Config
		+ pallet_evm_accounts::Config
		+ pallet_stableswap::Config
		+ pallet_liquidation::Config
		+ pallet_hsm::Config
		+ pallet_gigahdx::Config,
	<R as frame_system::Config>::RuntimeCall: Dispatchable<PostInfo = PostDispatchInfo> + GetDispatchInfo + Decode,
	<<R as frame_system::Config>::RuntimeCall as Dispatchable>::RuntimeOrigin: From<Option<pallet_evm::AccountIdOf<R>>>,
	MultiCurrencyPrecompile<R>: Precompile,
	ChainlinkOraclePrecompile<R>: Precompile,
	<R as frame_system::pallet::Config>::AccountId: AsRef<[u8; 32]> + IsType<AccountId32>,
	<R as pallet_stableswap::pallet::Config>::AssetId: From<u32>,
	R::AddressMapping: pallet_evm::AddressMapping<R::AccountId>,
	pallet_evm::AccountIdOf<R>: From<R::AccountId>,
{
	fn execute(&self, handle: &mut impl PrecompileHandle) -> Option<PrecompileResult> {
		let context = handle.context();
		let address = handle.code_address();

		// Disallow calling custom precompiles with DELEGATECALL or CALLCODE
		if context.address != address && is_precompile(address) && !is_standard_precompile(address) {
			return Some(Err(PrecompileFailure::Revert {
				exit_status: ExitRevert::Reverted,
				output: "precompile cannot be called with DELEGATECALL or CALLCODE".into(),
			}));
		}

		if address == ECRECOVER {
			Some(ECRecover::execute(handle))
		} else if address == SHA256 {
			Some(Sha256::execute(handle))
		} else if address == RIPEMD {
			Some(Ripemd160::execute(handle))
		} else if address == IDENTITY {
			Some(Identity::execute(handle))
		} else if address == MODEXP {
			Some(pricing::Modexp::<R, PrecompileWeights<R>>::execute(handle))
		} else if address == BN_ADD {
			Some(pricing::Bn128Add::<R, PrecompileWeights<R>>::execute(handle))
		} else if address == BN_MUL {
			Some(pricing::Bn128Mul::<R, PrecompileWeights<R>>::execute(handle))
		} else if address == BN_PAIRING {
			Some(pricing::Bn128Pairing::<R, PrecompileWeights<R>>::execute(handle))
		} else if address == BLAKE2F {
			Some(pricing::Blake2F::<R, PrecompileWeights<R>>::execute(handle))
		} else if address == CALLPERMIT {
			Some(pallet_evm_precompile_call_permit::CallPermitPrecompile::<R>::execute(
				handle,
			))
		} else if address == FLASH_LOAN_RECEIVER {
			Some(pallet_evm_precompile_flash_loan::FlashLoanReceiverPrecompile::<
				R,
				AllowedFlashLoanCallers,
			>::execute(handle))
		} else if address == LOCK_MANAGER {
			Some(pallet_evm_precompile_lock_manager::LockManagerPrecompile::<
				R,
				crate::evm::precompiles::GigaHdxATokenAddress,
				TokenLookupProof,
				AccountMappingProof,
			>::execute(handle))
		} else if address == DISPATCH_ADDR {
			Some(dispatch::<R>(handle))
		} else if is_asset_address(address) {
			Some(MultiCurrencyPrecompile::<R>::execute(handle))
		} else if is_oracle_address(address) {
			Some(ChainlinkOraclePrecompile::<R>::execute(handle))
		} else {
			None
		}
	}

	fn is_precompile(&self, address: H160, _remaining_gas: u64) -> IsPrecompileResult {
		IsPrecompileResult::Answer {
			is_precompile: is_precompile(address),
			extra_cost: 0,
		}
	}
}

type PrecompileWeights<R> = crate::weights::evm_precompiles::HydraWeight<R>;

/// frontier's default `Dispatch` decode depth
const DISPATCH_DECODE_LIMIT: u32 = 8;

/// frontier's dispatch precompile, except that the dispatched call is always charged its actual
/// weight: `Pays::No` waives the fee of a signed extrinsic, not the block time of a call made here
fn dispatch<R>(handle: &mut impl PrecompileHandle) -> PrecompileResult
where
	R: pallet_evm::Config,
	R::AddressMapping: AddressMapping<<R as frame_system::Config>::AccountId>,
	<R as frame_system::Config>::RuntimeCall: Dispatchable<PostInfo = PostDispatchInfo> + GetDispatchInfo + Decode,
	<<R as frame_system::Config>::RuntimeCall as Dispatchable>::RuntimeOrigin: From<Option<pallet_evm::AccountIdOf<R>>>,
{
	// both address mappings plus the two nonce reads around the dispatch
	substrate::RuntimeHelper::<R>::record_read::<pallet_evm_accounts::AccountExtension<crate::Runtime>>(handle)?;
	substrate::RuntimeHelper::<R>::record_read::<pallet_evm_accounts::AccountExtension<crate::Runtime>>(handle)?;
	substrate::RuntimeHelper::<R>::record_read::<frame_system::Account<crate::Runtime>>(handle)?;
	substrate::RuntimeHelper::<R>::record_read::<frame_system::Account<crate::Runtime>>(handle)?;

	let call =
		<R as frame_system::Config>::RuntimeCall::decode_with_depth_limit(DISPATCH_DECODE_LIMIT, &mut handle.input())
			.map_err(|_| PrecompileFailure::Error {
			exit_status: ExitError::Other("decode failed".into()),
		})?;
	let info = call.get_dispatch_info();
	if !(info.pays_fee == Pays::Yes && info.class == DispatchClass::Normal) {
		return Err(PrecompileFailure::Error {
			exit_status: ExitError::Other("invalid call".into()),
		});
	}
	let declared = info.total_weight();
	if let Some(gas) = handle.gas_limit() {
		let affordable = <R::GasWeightMapping as pallet_evm::GasWeightMapping>::gas_to_weight(gas, false);
		if declared.ref_time() > affordable.ref_time() {
			return Err(PrecompileFailure::Error {
				exit_status: ExitError::OutOfGas,
			});
		}
	}
	handle.record_external_cost(Some(declared.ref_time()), Some(declared.proof_size()), None)?;

	let caller = handle.context().caller;
	let origin = <R::AddressMapping as AddressMapping<pallet_evm::AccountIdOf<R>>>::into_account_id(caller);
	let caller_account =
		<R::AddressMapping as AddressMapping<<R as frame_system::Config>::AccountId>>::into_account_id(caller);
	let original_nonce = frame_system::Pallet::<R>::account_nonce(caller_account.clone());

	let post_info = call
		.dispatch(Some(origin).into())
		.map_err(|e| PrecompileFailure::Error {
			exit_status: ExitError::Other(
				smallvec::alloc::format!("dispatch execution failed: {}", <&'static str>::from(e)).into(),
			),
		})?;
	let actual = post_info.calc_actual_weight(&info);
	handle.record_cost(<R::GasWeightMapping as pallet_evm::GasWeightMapping>::weight_to_gas(
		actual,
	))?;
	handle.refund_external_cost(
		Some(declared.ref_time().saturating_sub(actual.ref_time())),
		Some(declared.proof_size().saturating_sub(actual.proof_size())),
	);

	let nonce_after = frame_system::Pallet::<R>::account_nonce(caller_account.clone());
	if nonce_after > original_nonce {
		let target = original_nonce + One::one();

		if nonce_after != target {
			handle.record_cost(substrate::RuntimeHelper::<R>::db_write_gas_cost())?;
			frame_system::Account::<R>::mutate(caller_account, |acc| acc.nonce = target);
		}
	}

	Ok(PrecompileOutput {
		exit_status: ExitSucceed::Stopped,
		output: Default::default(),
	})
}

/// proof of resolving the GIGAHDX aToken address: the registry asset entry and its location
pub struct TokenLookupProof;

impl Get<u64> for TokenLookupProof {
	fn get() -> u64 {
		substrate::storage_proof_size::<pallet_asset_registry::Assets<crate::Runtime>>().saturating_add(
			substrate::storage_proof_size::<pallet_asset_registry::AssetLocations<crate::Runtime>>(),
		)
	}
}

/// proof of mapping an evm address to its account
pub struct AccountMappingProof;

impl Get<u64> for AccountMappingProof {
	fn get() -> u64 {
		substrate::storage_proof_size::<pallet_evm_accounts::AccountExtension<crate::Runtime>>()
	}
}

// must list every address `execute` serves
pub fn is_precompile(address: H160) -> bool {
	address == DISPATCH_ADDR
		|| address == CALLPERMIT
		|| address == FLASH_LOAN_RECEIVER
		|| address == LOCK_MANAGER
		|| is_asset_address(address)
		|| is_oracle_address(address)
		|| is_standard_precompile(address)
}

/// emits ERC-20 `Approval(owner, spender, value)` inline at the precompile's address.
pub fn emit_approval_log(
	handle: &mut impl PrecompileHandle,
	owner: H160,
	spender: H160,
	amount: U256,
) -> EvmResult<()> {
	use crate::evm::synthetic_logs::{encode_u256_be, h160_to_h256, APPROVAL_TOPIC};
	let topics = sp_std::vec![APPROVAL_TOPIC, h160_to_h256(owner), h160_to_h256(spender)];
	let data = encode_u256_be(amount).to_vec();
	let cost = costs::log_costs(topics.len(), data.len()).map_err(|_| PrecompileFailure::Error {
		exit_status: ExitError::OutOfGas,
	})?;
	handle.record_cost(cost)?;
	let address = handle.code_address();
	handle.log(address, topics, data)?;
	Ok(())
}

// This is a reimplementation of the upstream u64->H160 conversion
// function, made `const` to make our precompile address `const`s a
// bit cleaner. It can be removed when upstream has a const conversion
// function.
pub const fn addr(a: u64) -> H160 {
	let b = a.to_be_bytes();
	H160([
		0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
	])
}

#[must_use]
pub fn error<T: Into<alloc::borrow::Cow<'static, str>>>(text: T) -> PrecompileFailure {
	PrecompileFailure::Error {
		exit_status: ExitError::Other(text.into()),
	}
}

#[must_use]
pub fn revert(output: impl AsRef<[u8]>) -> PrecompileFailure {
	PrecompileFailure::Revert {
		exit_status: ExitRevert::Reverted,
		output: output.as_ref().to_owned(),
	}
}

/// Reverts with a Solidity custom error: `keccak(signature)[..4] ++ abi.encode(args)`.
#[must_use]
pub fn revert_custom_error(signature: &str, args: &[Token]) -> PrecompileFailure {
	let selector = sp_io::hashing::keccak_256(signature.as_bytes());
	let mut output = selector[..4].to_vec();
	output.extend(ethabi::encode(args));
	PrecompileFailure::Revert {
		exit_status: ExitRevert::Reverted,
		output,
	}
}

#[must_use]
pub fn succeed(output: impl AsRef<[u8]>) -> PrecompileOutput {
	PrecompileOutput {
		exit_status: ExitSucceed::Returned,
		output: output.as_ref().to_owned(),
	}
}

pub struct Output;

impl Output {
	pub fn encode_bool(b: bool) -> Vec<u8> {
		ethabi::encode(&[Token::Bool(b)])
	}

	pub fn encode_uint<T>(b: T) -> Vec<u8>
	where
		U256: From<T>,
	{
		ethabi::encode(&[Token::Uint(U256::from(b))])
	}

	pub fn encode_uint_tuple<T>(b: Vec<T>) -> Vec<u8>
	where
		U256: From<T>,
	{
		ethabi::encode(&[Token::Tuple(b.into_iter().map(U256::from).map(Token::Uint).collect())])
	}

	pub fn encode_uint_array<T>(b: Vec<T>) -> Vec<u8>
	where
		U256: From<T>,
	{
		ethabi::encode(&[Token::Array(b.into_iter().map(U256::from).map(Token::Uint).collect())])
	}

	pub fn encode_bytes(b: &[u8]) -> Vec<u8> {
		ethabi::encode(&[Token::Bytes(b.to_vec())])
	}

	pub fn encode_fixed_bytes(b: &[u8]) -> Vec<u8> {
		ethabi::encode(&[Token::FixedBytes(b.to_vec())])
	}

	pub fn encode_address(b: H160) -> Vec<u8> {
		ethabi::encode(&[Token::Address(b)])
	}

	pub fn encode_address_tuple(b: Vec<H160>) -> Vec<u8> {
		ethabi::encode(&[Token::Tuple(b.into_iter().map(Token::Address).collect())])
	}

	pub fn encode_address_array(b: Vec<H160>) -> Vec<u8> {
		ethabi::encode(&[Token::Array(b.into_iter().map(Token::Address).collect())])
	}
}

/// The `bytes`/`string` type of Solidity.
/// It is different from `Vec<u8>` which will be serialized with padding for each `u8` element
/// of the array, while `Bytes` is tightly packed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Bytes(pub Vec<u8>);

impl Bytes {
	/// Interpret as `bytes`.
	pub fn as_bytes(&self) -> &[u8] {
		&self.0
	}

	/// Interpret as `string`.
	/// Can fail if the string is not valid UTF8.
	pub fn as_str(&self) -> Result<&str, sp_std::str::Utf8Error> {
		sp_std::str::from_utf8(&self.0)
	}
}

impl From<&[u8]> for Bytes {
	fn from(a: &[u8]) -> Self {
		Self(a.to_owned())
	}
}

impl From<&str> for Bytes {
	fn from(a: &str) -> Self {
		a.as_bytes().into()
	}
}

impl From<Bytes> for Vec<u8> {
	fn from(val: Bytes) -> Self {
		val.0
	}
}
