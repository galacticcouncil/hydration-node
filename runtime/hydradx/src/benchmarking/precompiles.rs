// Copyright (C) 2020-2024  Intergalactic, Limited (GIB).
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

use crate::benchmarking::{register_external_asset, worst_case_egress};
use crate::evm::precompiles::{pricing, BLAKE2F, BN_ADD, BN_MUL, BN_PAIRING, MODEXP};
use crate::weights::evm_precompiles::HydraWeight;
use crate::{Currencies, Runtime};
use fp_evm::{Context, Transfer};
use frame_benchmarking::{account, BenchmarkError};
use frame_support::{assert_ok, traits::ExistenceRequirement};
use hex_literal::hex;
use orml_benchmarking::runtime_benchmarks;
use orml_traits::{MultiCurrency, MultiCurrencyExtended};
use pallet_evm::{ExitError, ExitReason, PrecompileHandle, PrecompileResult};
use primitives::{AccountId, AssetId, Balance};
use sp_core::{H160, H256, U256};
use sp_std::{vec, vec::Vec};

// frontier test vectors: bnadd_0_0, bnmul_0_0, the first pair of bnpair_2_0, blake2F vector 4
const BN_ADD_INPUT: [u8; 128] = hex!("089142debb13c461f61523586a60732d8b69c5b38a3380a74da7b2961d867dbf2d5fc7bbc013c16d7945f190b232eacc25da675c0eb093fe6b9f1b4b4e107b3625f8c89ea3437f44f8fc8b6bfbb6312074dc6f983809a5e809ff4e1d076dd5850b38c7ced6e4daef9c4347f370d6d8b58f4b1d8dc61a3c59d651a0644a2a27cf");
const BN_MUL_INPUT: [u8; 96] = hex!("089142debb13c461f61523586a60732d8b69c5b38a3380a74da7b2961d867dbf2d5fc7bbc013c16d7945f190b232eacc25da675c0eb093fe6b9f1b4b4e107b36ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff");
const BN_PAIR: [u8; 192] = hex!("1a4db8abfea95acd4ac4bdf3d9082de13dcb9b2a73d6aa98a296a7d7d1009a8a1e8a143f9ed8661a223e211c4f70b1ac1d5057d71e31f182637b6f26de9a59190e817e9fb476d397b0f09aa07d290cc830ceac3ef815c5b8f45caf2cdafd90e209888f93aab917c7b6a9f8ee7174ff889961ff3509256873a774926c0c5b9a0f1005b845c9f53465d9371efb0eb934ecc8db144d466eaf06614e89c77305c35501951dfd5ce7f374b05b2b2a0737a5251ce4d9f53f0ee7fe79399aa09d6bfe94");
const BLAKE2F_INPUT: [u8; 213] = hex!("0000000048c9bdf267e6096a3ba7ca8485ae67bb2bf894fe72f36e3cf1361d5f3af54fa5d182e6ad7f520e511f6c3e2b8c68059b6bbd41fbabd9831f79217e1319cde05b61626300000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000300000000000000000000000000000001");

const FUNDS: Balance = 1_000_000 * primitives::constants::currency::UNITS;
const AMOUNT: Balance = 1_000 * primitives::constants::currency::UNITS;

fn fund(asset_id: AssetId, who: &AccountId) {
	assert_ok!(<Currencies as MultiCurrencyExtended<AccountId>>::update_balance(
		asset_id,
		who,
		FUNDS as i128
	));
}

fn external_asset() -> Result<AssetId, BenchmarkError> {
	register_external_asset(b"EXT".to_vec()).map_err(|_| BenchmarkError::Stop("asset registration failed"))
}

struct BenchHandle {
	input: Vec<u8>,
	context: Context,
}

impl BenchHandle {
	fn new(address: H160, input: Vec<u8>) -> Self {
		Self {
			input,
			context: Context {
				address,
				caller: H160::zero(),
				apparent_value: U256::zero(),
			},
		}
	}

	/// 1024-byte base, `e + 1` all-ones exponent limbs and an all-ones (odd) modulus of `mod_len` bytes
	fn modexp_odd(mod_len: usize, e: u32) -> Self {
		let exp_len = 4 * (e as usize + 1);
		let mut input = vec![0u8; 96];
		input[30..32].copy_from_slice(&1024u16.to_be_bytes());
		input[62..64].copy_from_slice(&(exp_len as u16).to_be_bytes());
		input[94..96].copy_from_slice(&(mod_len as u16).to_be_bytes());
		input.extend(vec![0xa5; 1024]);
		input.extend(vec![0xff; exp_len]);
		input.extend(vec![0xff; mod_len]);
		Self::new(MODEXP, input)
	}

	fn execute(&mut self) -> PrecompileResult {
		let address = self.context.address;
		if address == MODEXP {
			pricing::Modexp::<Runtime, HydraWeight<Runtime>>::execute(self)
		} else if address == BN_ADD {
			pricing::Bn128Add::<Runtime, HydraWeight<Runtime>>::execute(self)
		} else if address == BN_MUL {
			pricing::Bn128Mul::<Runtime, HydraWeight<Runtime>>::execute(self)
		} else if address == BN_PAIRING {
			pricing::Bn128Pairing::<Runtime, HydraWeight<Runtime>>::execute(self)
		} else {
			pricing::Blake2F::<Runtime, HydraWeight<Runtime>>::execute(self)
		}
	}

	fn output_len(&mut self) -> Option<usize> {
		self.execute().ok().map(|out| out.output.len())
	}
}

impl PrecompileHandle for BenchHandle {
	fn call(
		&mut self,
		_: H160,
		_: Option<Transfer>,
		_: Vec<u8>,
		_: Option<u64>,
		_: bool,
		_: &Context,
	) -> (ExitReason, Vec<u8>) {
		unimplemented!()
	}

	fn record_cost(&mut self, _: u64) -> Result<(), ExitError> {
		Ok(())
	}

	fn record_external_cost(&mut self, _: Option<u64>, _: Option<u64>, _: Option<u64>) -> Result<(), ExitError> {
		Ok(())
	}

	fn refund_external_cost(&mut self, _: Option<u64>, _: Option<u64>) {}

	fn remaining_gas(&self) -> u64 {
		u64::MAX
	}

	fn log(&mut self, _: H160, _: Vec<H256>, _: Vec<u8>) -> Result<(), ExitError> {
		Ok(())
	}

	fn code_address(&self) -> H160 {
		self.context.address
	}

	fn input(&self) -> &[u8] {
		&self.input
	}

	fn context(&self) -> &Context {
		&self.context
	}

	fn origin(&self) -> H160 {
		H160::zero()
	}

	fn is_static(&self) -> bool {
		true
	}

	fn gas_limit(&self) -> Option<u64> {
		None
	}

	fn is_contract_being_constructed(&self, _: H160) -> bool {
		false
	}
}

runtime_benchmarks! {
	{ Runtime, evm_precompiles }

	currency_transfer_native {
		let asset_id = crate::system::NativeAssetId::get();
		let from: AccountId = account("from", 0, 1);
		let to: AccountId = account("to", 0, 1);
		worst_case_egress(asset_id, &to)?;
		fund(asset_id, &from);
	}: {
		assert_ok!(<Currencies as MultiCurrency<AccountId>>::transfer(asset_id, &from, &to, AMOUNT, ExistenceRequirement::AllowDeath));
	}
	verify {}

	currency_transfer {
		let asset_id = external_asset()?;
		let from: AccountId = account("from", 0, 1);
		let to: AccountId = account("to", 0, 1);
		worst_case_egress(asset_id, &to)?;
		fund(asset_id, &from);
	}: {
		assert_ok!(<Currencies as MultiCurrency<AccountId>>::transfer(asset_id, &from, &to, AMOUNT, ExistenceRequirement::AllowDeath));
	}
	verify {}

	currency_deposit {
		let asset_id = external_asset()?;
		let who: AccountId = account("who", 0, 1);
		worst_case_egress(asset_id, &account("egress", 0, 1))?;
	}: {
		assert_ok!(<Currencies as MultiCurrency<AccountId>>::deposit(asset_id, &who, AMOUNT));
	}
	verify {}

	currency_withdraw {
		let asset_id = external_asset()?;
		let who: AccountId = account("who", 0, 1);
		worst_case_egress(asset_id, &account("egress", 0, 1))?;
		fund(asset_id, &who);
	}: {
		assert_ok!(<Currencies as MultiCurrency<AccountId>>::withdraw(asset_id, &who, AMOUNT, ExistenceRequirement::AllowDeath));
	}
	verify {}

	modexp_odd_32 {
		let e in 0 .. 31;
		let mut handle = BenchHandle::modexp_odd(32, e);
	}: {
		assert_eq!(handle.output_len(), Some(32));
	}
	verify {}

	modexp_odd_128 {
		let e in 0 .. 31;
		let mut handle = BenchHandle::modexp_odd(128, e);
	}: {
		assert_eq!(handle.output_len(), Some(128));
	}
	verify {}

	modexp_odd_256 {
		let e in 0 .. 31;
		let mut handle = BenchHandle::modexp_odd(256, e);
	}: {
		assert_eq!(handle.output_len(), Some(256));
	}
	verify {}

	modexp_odd_512 {
		let e in 0 .. 31;
		let mut handle = BenchHandle::modexp_odd(512, e);
	}: {
		assert_eq!(handle.output_len(), Some(512));
	}
	verify {}

	modexp_odd_1024 {
		let e in 0 .. 31;
		let mut handle = BenchHandle::modexp_odd(1024, e);
	}: {
		assert_eq!(handle.output_len(), Some(1024));
	}
	verify {}

	bn128_add {
		let mut handle = BenchHandle::new(BN_ADD, BN_ADD_INPUT.to_vec());
	}: {
		assert_eq!(handle.output_len(), Some(64));
	}
	verify {}

	bn128_mul {
		let mut handle = BenchHandle::new(BN_MUL, BN_MUL_INPUT.to_vec());
	}: {
		assert_eq!(handle.output_len(), Some(64));
	}
	verify {}

	bn128_pairing {
		let n in 1 .. 16;
		let mut handle = BenchHandle::new(BN_PAIRING, BN_PAIR.repeat(n as usize));
	}: {
		assert_eq!(handle.output_len(), Some(32));
	}
	verify {}

	blake2f {
		let r in 0 .. 1200;
		let mut input = BLAKE2F_INPUT;
		input[..4].copy_from_slice(&r.to_be_bytes());
		let mut handle = BenchHandle::new(BLAKE2F, input.to_vec());
	}: {
		assert_eq!(handle.output_len(), Some(64));
	}
	verify {}
}

#[cfg(test)]
mod tests {
	use super::*;
	use orml_benchmarking::impl_benchmark_test_suite;
	use sp_runtime::BuildStorage;

	fn new_test_ext() -> sp_io::TestExternalities {
		frame_system::GenesisConfig::<crate::Runtime>::default()
			.build_storage()
			.unwrap()
			.into()
	}

	impl_benchmark_test_suite!(new_test_ext(),);
}
