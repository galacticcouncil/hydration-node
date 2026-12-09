// This file is part of HydraDX.

// Copyright (C) 2020-2024  Intergalactic, Limited (GIB).
// SPDX-License-Identifier: Apache-2.0

// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
// http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! placeholder weights for `evm_precompile_modexp`: the `modexp_odd_*` results of polkadot-sdk#14177
//! (asset-hub-westend reference machine). regenerate with `scripts/benchmarking.sh` on the bench machine.

#![cfg_attr(rustfmt, rustfmt_skip)]
#![allow(unused_parens)]
#![allow(unused_imports)]
#![allow(missing_docs)]

use frame_support::{traits::Get, weights::{Weight, constants::RocksDbWeight}};
use core::marker::PhantomData;
use crate::*;

/// Weights for `evm_precompile_modexp`.
pub struct WeightInfo<T>(PhantomData<T>);

/// Weights for `evm_precompile_modexp` using the HydraDX node and recommended hardware.
pub struct HydraWeight<T>(PhantomData<T>);
impl<T: frame_system::Config> evm_precompile_modexp::WeightInfo for HydraWeight<T> {
	/// The range of component `e` is `[0, 31]`.
	fn modexp_odd_32(e: u32, ) -> Weight {
		// Minimum execution time: 39_789_000 picoseconds.
		Weight::from_parts(40_816_281, 0)
			.saturating_add(Weight::from_parts(18_964_762, 0).saturating_mul(e.into()))
	}
	/// The range of component `e` is `[0, 31]`.
	fn modexp_odd_128(e: u32, ) -> Weight {
		// Minimum execution time: 185_966_000 picoseconds.
		Weight::from_parts(192_957_782, 0)
			.saturating_add(Weight::from_parts(124_754_014, 0).saturating_mul(e.into()))
	}
	/// The range of component `e` is `[0, 31]`.
	fn modexp_odd_256(e: u32, ) -> Weight {
		// Minimum execution time: 676_012_000 picoseconds.
		Weight::from_parts(694_815_300, 0)
			.saturating_add(Weight::from_parts(490_676_741, 0).saturating_mul(e.into()))
	}
	/// The range of component `e` is `[0, 31]`.
	fn modexp_odd_512(e: u32, ) -> Weight {
		// Minimum execution time: 2_697_879_000 picoseconds.
		Weight::from_parts(2_730_780_519, 0)
			.saturating_add(Weight::from_parts(2_003_862_887, 0).saturating_mul(e.into()))
	}
	/// The range of component `e` is `[0, 31]`.
	fn modexp_odd_1024(e: u32, ) -> Weight {
		// Minimum execution time: 10_857_102_000 picoseconds.
		Weight::from_parts(10_891_318_984, 0)
			.saturating_add(Weight::from_parts(8_134_784_437, 0).saturating_mul(e.into()))
	}
}
