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

use crate::evm::precompiles::{modexp::Modexp, MODEXP};
use crate::weights::evm_precompile_modexp::HydraWeight;
use crate::Runtime;
use fp_evm::{Context, Transfer};
use orml_benchmarking::runtime_benchmarks;
use pallet_evm::{ExitError, ExitReason, PrecompileHandle, PrecompileResult};
use sp_core::{H160, H256, U256};
use sp_std::{vec, vec::Vec};

struct BenchHandle {
	input: Vec<u8>,
	context: Context,
}

impl BenchHandle {
	/// 1024-byte base, `e + 1` all-ones exponent limbs and an all-ones (odd) modulus of `mod_len` bytes.
	fn odd_modulus(mod_len: usize, e: u32) -> Self {
		let exp_len = 4 * (e as usize + 1);
		let mut input = vec![0u8; 96];
		input[30..32].copy_from_slice(&1024u16.to_be_bytes());
		input[62..64].copy_from_slice(&(exp_len as u16).to_be_bytes());
		input[94..96].copy_from_slice(&(mod_len as u16).to_be_bytes());
		input.extend(vec![0xa5; 1024]);
		input.extend(vec![0xff; exp_len]);
		input.extend(vec![0xff; mod_len]);
		Self {
			input,
			context: Context {
				address: MODEXP,
				caller: H160::zero(),
				apparent_value: U256::zero(),
			},
		}
	}

	fn execute(&mut self) -> PrecompileResult {
		Modexp::<Runtime, HydraWeight<Runtime>>::execute(self)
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
		MODEXP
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
	{ Runtime, evm_precompile_modexp }

	modexp_odd_32 {
		let e in 0 .. 31;
		let mut handle = BenchHandle::odd_modulus(32, e);
	}: {
		assert_eq!(handle.execute().map(|out| out.output.len()), Ok(32));
	}
	verify {}

	modexp_odd_128 {
		let e in 0 .. 31;
		let mut handle = BenchHandle::odd_modulus(128, e);
	}: {
		assert_eq!(handle.execute().map(|out| out.output.len()), Ok(128));
	}
	verify {}

	modexp_odd_256 {
		let e in 0 .. 31;
		let mut handle = BenchHandle::odd_modulus(256, e);
	}: {
		assert_eq!(handle.execute().map(|out| out.output.len()), Ok(256));
	}
	verify {}

	modexp_odd_512 {
		let e in 0 .. 31;
		let mut handle = BenchHandle::odd_modulus(512, e);
	}: {
		assert_eq!(handle.execute().map(|out| out.output.len()), Ok(512));
	}
	verify {}

	modexp_odd_1024 {
		let e in 0 .. 31;
		let mut handle = BenchHandle::odd_modulus(1024, e);
	}: {
		assert_eq!(handle.execute().map(|out| out.output.len()), Ok(1024));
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
