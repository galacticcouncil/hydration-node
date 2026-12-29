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
use frame_support::{traits::Get, weights::Weight};
use pallet_evm::{Precompile, PrecompileHandle, PrecompileResult};

const MAX_LEN: usize = 1024;
const BN128_ADD_GAS: u64 = 150;
const BN128_MUL_GAS: u64 = 6_000;
const BN128_PAIRING_BASE_GAS: u64 = 45_000;
const BN128_PAIRING_PER_PAIR_GAS: u64 = 34_000;
const BN128_PAIR_LEN: usize = 192;
const BLAKE2F_INPUT_LEN: usize = 213;

/// benchmarked weights of the precompiles whose ethereum gas price does not cover their wasm cost
pub trait WeightInfo {
	/// odd modulus with a 1024-byte base; `e` is the number of 32-bit exponent limbs beyond the first
	fn modexp_odd_32(e: u32) -> Weight;
	fn modexp_odd_128(e: u32) -> Weight;
	fn modexp_odd_256(e: u32) -> Weight;
	fn modexp_odd_512(e: u32) -> Weight;
	fn modexp_odd_1024(e: u32) -> Weight;
	fn bn128_add() -> Weight;
	fn bn128_mul() -> Weight;
	fn bn128_pairing(n: u32) -> Weight;
	fn blake2f(r: u32) -> Weight;
	/// `MultiCurrency` calls behind the asset erc20 precompiles, circuit-breaker hooks included;
	/// the contract call of a bound asset is metered on top
	fn currency_transfer_native() -> Weight;
	fn currency_transfer() -> Weight;
	fn currency_deposit() -> Weight;
	fn currency_withdraw() -> Weight;
}

/// frontier's modexp, charged at least the benchmarked weight for odd moduli longer than 32 bytes
pub struct Modexp<R, W>(PhantomData<(R, W)>);

impl<R: pallet_evm::Config, W: WeightInfo> Modexp<R, W> {
	pub fn execute(handle: &mut impl PrecompileHandle) -> PrecompileResult {
		record(handle, modexp_surcharge::<W>(handle.input(), weight_per_gas::<R>()))?;
		pallet_evm_precompile_modexp::Modexp::execute(handle)
	}
}

pub struct Bn128Add<R, W>(PhantomData<(R, W)>);

impl<R: pallet_evm::Config, W: WeightInfo> Bn128Add<R, W> {
	pub fn execute(handle: &mut impl PrecompileHandle) -> PrecompileResult {
		record(handle, surcharge(W::bn128_add(), weight_per_gas::<R>(), BN128_ADD_GAS))?;
		pallet_evm_precompile_bn128::Bn128Add::execute(handle)
	}
}

pub struct Bn128Mul<R, W>(PhantomData<(R, W)>);

impl<R: pallet_evm::Config, W: WeightInfo> Bn128Mul<R, W> {
	pub fn execute(handle: &mut impl PrecompileHandle) -> PrecompileResult {
		record(handle, surcharge(W::bn128_mul(), weight_per_gas::<R>(), BN128_MUL_GAS))?;
		pallet_evm_precompile_bn128::Bn128Mul::execute(handle)
	}
}

pub struct Bn128Pairing<R, W>(PhantomData<(R, W)>);

impl<R: pallet_evm::Config, W: WeightInfo> Bn128Pairing<R, W> {
	pub fn execute(handle: &mut impl PrecompileHandle) -> PrecompileResult {
		record(
			handle,
			pairing_surcharge::<W>(handle.input().len(), weight_per_gas::<R>()),
		)?;
		pallet_evm_precompile_bn128::Bn128Pairing::execute(handle)
	}
}

pub struct Blake2F<R, W>(PhantomData<(R, W)>);

impl<R: pallet_evm::Config, W: WeightInfo> Blake2F<R, W> {
	pub fn execute(handle: &mut impl PrecompileHandle) -> PrecompileResult {
		record(handle, blake2f_surcharge::<W>(handle.input(), weight_per_gas::<R>()))?;
		pallet_evm_precompile_blake2::Blake2F::execute(handle)
	}
}

fn weight_per_gas<R: pallet_evm::Config>() -> u64 {
	R::WeightPerGas::get().ref_time()
}

fn record(handle: &mut impl PrecompileHandle, surcharge: u64) -> Result<(), pallet_evm::PrecompileFailure> {
	if surcharge > 0 {
		handle.record_cost(surcharge)?;
	}
	Ok(())
}

/// gas to add on top of frontier's `frontier_gas` so the total covers `weight`
fn surcharge(weight: Weight, weight_per_gas: u64, frontier_gas: u64) -> u64 {
	if weight_per_gas == 0 {
		return 0;
	}
	weight.ref_time().div_ceil(weight_per_gas).saturating_sub(frontier_gas)
}

/// empty and malformed inputs never reach the pairing, so they keep frontier's price
fn pairing_surcharge<W: WeightInfo>(input_len: usize, weight_per_gas: u64) -> u64 {
	if input_len == 0 || input_len % BN128_PAIR_LEN != 0 {
		return 0;
	}
	let pairs = (input_len / BN128_PAIR_LEN) as u64;
	let frontier_gas = BN128_PAIRING_BASE_GAS.saturating_add(BN128_PAIRING_PER_PAIR_GAS.saturating_mul(pairs));
	surcharge(W::bn128_pairing(pairs as u32), weight_per_gas, frontier_gas)
}

fn blake2f_surcharge<W: WeightInfo>(input: &[u8], weight_per_gas: u64) -> u64 {
	if input.len() != BLAKE2F_INPUT_LEN {
		return 0;
	}
	let rounds = u32::from_be_bytes([input[0], input[1], input[2], input[3]]);
	surcharge(W::blake2f(rounds), weight_per_gas, u64::from(rounds))
}

/// gas to add on top of frontier's eip-7883 price so an odd modulus covers the benchmarked weight
fn modexp_surcharge<W: WeightInfo>(input: &[u8], weight_per_gas: u64) -> u64 {
	let (Some(base_len), Some(exp_len), Some(mod_len)) = (read_len(input, 0), read_len(input, 32), read_len(input, 64))
	else {
		return 0;
	};
	if mod_len <= 32 || weight_per_gas == 0 {
		return 0;
	}
	let exp_at = 96 + base_len;
	let mod_at = exp_at + exp_len;
	if byte_at(input, mod_at + mod_len - 1) & 1 == 0 {
		return 0;
	}

	let exp_bits = bit_len(input, exp_at, exp_len);
	let head_bits = bit_len(input, exp_at, exp_len.min(32));
	let exp_limbs = exp_bits.div_ceil(32).max(1);
	let floor = odd_modulus_weight::<W>(mod_len as u32, exp_limbs as u32).div_ceil(weight_per_gas);
	floor.saturating_sub(eip7883_gas(base_len, exp_len, mod_len, exp_bits, head_bits))
}

/// frontier's price for an odd modulus
fn eip7883_gas(base_len: usize, exp_len: usize, mod_len: usize, exp_bits: u64, head_bits: u64) -> u64 {
	let max_len = base_len.max(mod_len) as u64;
	let complexity = if max_len <= 32 {
		16
	} else {
		2 * max_len.div_ceil(8).pow(2)
	};
	let iterations = if exp_len <= 32 {
		exp_bits.saturating_sub(1)
	} else {
		16 * (exp_len as u64 - 32) + head_bits - 1
	};
	complexity.saturating_mul(iterations.max(1)).max(500)
}

/// modulus length in 32-bit limbs and the benchmark measured at it
type Anchor = (u32, fn(u32) -> Weight);

/// benchmarked ref time, interpolated linearly in modulus length counted in 32-bit limbs
fn odd_modulus_weight<W: WeightInfo>(mod_len: u32, exp_limbs: u32) -> u64 {
	let anchors: [Anchor; 5] = [
		(8, W::modexp_odd_32),
		(32, W::modexp_odd_128),
		(64, W::modexp_odd_256),
		(128, W::modexp_odd_512),
		(256, W::modexp_odd_1024),
	];
	let e = exp_limbs.saturating_sub(1);
	let limbs = mod_len.div_ceil(4);
	let hi = anchors
		.iter()
		.position(|(anchor, _)| limbs <= *anchor)
		.unwrap_or(anchors.len() - 1);
	if hi == 0 {
		return (anchors[0].1)(e).ref_time();
	}
	let ((lo_limbs, lo), (hi_limbs, hi)) = (anchors[hi - 1], anchors[hi]);
	let (lo_weight, hi_weight) = (lo(e).ref_time(), hi(e).ref_time());
	let span = u128::from(hi_weight.saturating_sub(lo_weight)) * u128::from(limbs.saturating_sub(lo_limbs))
		/ u128::from(hi_limbs - lo_limbs);
	lo_weight.saturating_add(span as u64)
}

fn read_len(input: &[u8], at: usize) -> Option<usize> {
	if (at..at + 30).any(|i| byte_at(input, i) != 0) {
		return None;
	}
	let len = u16::from_be_bytes([byte_at(input, at + 30), byte_at(input, at + 31)]) as usize;
	(len <= MAX_LEN).then_some(len)
}

fn byte_at(input: &[u8], i: usize) -> u8 {
	input.get(i).copied().unwrap_or(0)
}

fn bit_len(input: &[u8], at: usize, len: usize) -> u64 {
	(0..len)
		.find_map(|i| {
			let b = byte_at(input, at + i);
			(b != 0).then(|| (len - i) as u64 * 8 - u64::from(b.leading_zeros()))
		})
		.unwrap_or(0)
}

#[cfg(test)]
mod tests {
	use super::*;

	const WEIGHT_PER_GAS: u64 = 25_000;

	struct TestWeights;
	impl WeightInfo for TestWeights {
		fn modexp_odd_32(e: u32) -> Weight {
			Weight::from_parts(40_816_281 + 18_964_762 * u64::from(e), 0)
		}
		fn modexp_odd_128(e: u32) -> Weight {
			Weight::from_parts(192_957_782 + 124_754_014 * u64::from(e), 0)
		}
		fn modexp_odd_256(e: u32) -> Weight {
			Weight::from_parts(694_815_300 + 490_676_741 * u64::from(e), 0)
		}
		fn modexp_odd_512(e: u32) -> Weight {
			Weight::from_parts(2_730_780_519 + 2_003_862_887 * u64::from(e), 0)
		}
		fn modexp_odd_1024(e: u32) -> Weight {
			Weight::from_parts(10_891_318_984 + 8_134_784_437 * u64::from(e), 0)
		}
		fn bn128_add() -> Weight {
			Weight::from_parts(16_528_000, 0)
		}
		fn bn128_mul() -> Weight {
			Weight::from_parts(992_530_000, 0)
		}
		fn bn128_pairing(n: u32) -> Weight {
			Weight::from_parts(4_753_150_211 + 6_007_793_645 * u64::from(n), 0)
		}
		fn blake2f(r: u32) -> Weight {
			Weight::from_parts(1_480_121 + 29_667 * u64::from(r), 0)
		}
		fn currency_transfer_native() -> Weight {
			Weight::zero()
		}
		fn currency_transfer() -> Weight {
			Weight::zero()
		}
		fn currency_deposit() -> Weight {
			Weight::zero()
		}
		fn currency_withdraw() -> Weight {
			Weight::zero()
		}
	}

	fn charge(input: &[u8]) -> u64 {
		modexp_surcharge::<TestWeights>(input, WEIGHT_PER_GAS)
	}

	fn input(base_len: usize, exp: &[u8], mod_len: usize, odd: bool) -> Vec<u8> {
		let mut input = vec![0u8; 96];
		input[30..32].copy_from_slice(&(base_len as u16).to_be_bytes());
		input[62..64].copy_from_slice(&(exp.len() as u16).to_be_bytes());
		input[94..96].copy_from_slice(&(mod_len as u16).to_be_bytes());
		input.extend(vec![0xab; base_len]);
		input.extend_from_slice(exp);
		let mut modulus = vec![0xcd; mod_len];
		if let Some(last) = modulus.last_mut() {
			*last = if odd { 0xcd } else { 0xce };
		}
		input.extend(modulus);
		input
	}

	#[test]
	fn eip7883_gas_matches_frontier_vectors() {
		for (base_len, exp_len, mod_len, exp_bits, head_bits, gas) in [
			(64, 1, 64, 2, 0, 500),
			(64, 3, 64, 17, 0, 2048),
			(128, 1, 128, 2, 0, 512),
			(128, 3, 128, 17, 0, 8192),
			(256, 1, 256, 2, 0, 2048),
			(256, 3, 256, 17, 0, 32768),
			(512, 3, 512, 17, 0, 131072),
			(1024, 1, 1024, 2, 0, 32768),
			(1024, 3, 1024, 17, 0, 524288),
			(192, 1, 192, 2, 0, 1152),
			(8, 81, 8, 648, 256, 16624),
			(40, 4, 40, 25, 0, 1200),
			(408, 1, 408, 2, 0, 5202),
			(16, 80, 16, 640, 256, 16368),
			(56, 8, 56, 62, 0, 5978),
			(32, 16, 32, 128, 0, 2032),
			(24, 32, 24, 256, 0, 4080),
		] {
			assert_eq!(
				eip7883_gas(base_len, exp_len, mod_len, exp_bits, head_bits),
				gas,
				"base_len={base_len} exp_len={exp_len} mod_len={mod_len}"
			);
		}
	}

	#[test]
	fn surcharge_lifts_small_exponents_to_benchmarked_weight() {
		assert_eq!(charge(&input(1024, &[0x01], 1024, true)), 435_653 - 32_768);
		assert_eq!(charge(&input(1, &[0x03], 1024, true)), 435_653 - 32_768);
		assert_eq!(charge(&input(1024, &[], 1024, true)), 435_653 - 32_768);
		assert_eq!(charge(&input(256, &[0x02], 256, true)), 27_793 - 2_048);
		assert_eq!(charge(&input(128, &[0x02], 128, true)), 7_719 - 512);
	}

	#[test]
	fn surcharge_is_zero_when_frontier_already_covers_the_work() {
		let rsa_exp = [0x01, 0x00, 0x01];
		for (base_len, exp, mod_len) in [
			(256, &rsa_exp[..], 256),
			(512, &rsa_exp[..], 512),
			(1024, &rsa_exp[..], 1024),
			(1024, &[0xff; 4][..], 1024),
			(1024, &[0xff; 32][..], 1024),
			(1024, &[0xff; 1024][..], 1024),
			(64, &[0xff; 32][..], 64),
			(128, &[0xff; 32][..], 128),
		] {
			assert_eq!(
				charge(&input(base_len, exp, mod_len, true)),
				0,
				"base_len={base_len} exp_len={} mod_len={mod_len}",
				exp.len()
			);
		}
	}

	#[test]
	fn surcharge_skips_even_short_and_invalid_moduli() {
		assert_eq!(charge(&input(1024, &[0x01], 1024, false)), 0);
		assert_eq!(charge(&input(32, &[0x01], 32, true)), 0);
		assert_eq!(charge(&input(32, &[0xff; 32], 32, true)), 0);
		assert_eq!(charge(&input(1024, &[0x01], 0, true)), 0);
		assert_eq!(charge(&input(1025, &[0x01], 1024, true)), 0);

		let mut truncated = input(1024, &[0x01], 1024, true);
		truncated.pop();
		assert_eq!(charge(&truncated), 0);

		let mut huge_len = input(1024, &[0x01], 1024, true);
		huge_len[64] = 1;
		assert_eq!(charge(&huge_len), 0);
	}

	#[test]
	fn odd_modulus_weight_interpolates_between_benchmarks() {
		assert_eq!(odd_modulus_weight::<TestWeights>(1024, 1), 10_891_318_984);
		assert_eq!(
			odd_modulus_weight::<TestWeights>(33, 1),
			odd_modulus_weight::<TestWeights>(36, 1)
		);
		assert_eq!(odd_modulus_weight::<TestWeights>(256, 2), 694_815_300 + 490_676_741);
		assert_eq!(
			odd_modulus_weight::<TestWeights>(192, 1),
			192_957_782 + (694_815_300 - 192_957_782) / 2
		);
		for mod_len in 33..=1024 {
			assert!(odd_modulus_weight::<TestWeights>(mod_len, 1) >= odd_modulus_weight::<TestWeights>(mod_len - 1, 1));
		}
	}

	#[test]
	fn bn128_surcharges_cover_benchmarked_weight() {
		assert_eq!(
			surcharge(TestWeights::bn128_add(), WEIGHT_PER_GAS, BN128_ADD_GAS),
			662 - 150
		);
		assert_eq!(
			surcharge(TestWeights::bn128_mul(), WEIGHT_PER_GAS, BN128_MUL_GAS),
			39_702 - 6_000
		);
		assert_eq!(pairing_surcharge::<TestWeights>(192, WEIGHT_PER_GAS), 430_438 - 79_000);
		assert_eq!(
			pairing_surcharge::<TestWeights>(2 * 192, WEIGHT_PER_GAS),
			670_750 - 113_000
		);
		assert_eq!(pairing_surcharge::<TestWeights>(0, WEIGHT_PER_GAS), 0);
		assert_eq!(pairing_surcharge::<TestWeights>(191, WEIGHT_PER_GAS), 0);
		assert_eq!(
			surcharge(Weight::from_parts(1_000, 0), WEIGHT_PER_GAS, BN128_ADD_GAS),
			0
		);
	}

	#[test]
	fn blake2f_surcharge_reads_rounds() {
		let mut input = [0u8; BLAKE2F_INPUT_LEN];
		input[..4].copy_from_slice(&1_000_000u32.to_be_bytes());
		assert_eq!(
			blake2f_surcharge::<TestWeights>(&input, WEIGHT_PER_GAS),
			1_186_740 - 1_000_000
		);
		input[..4].copy_from_slice(&12u32.to_be_bytes());
		assert_eq!(blake2f_surcharge::<TestWeights>(&input, WEIGHT_PER_GAS), 74 - 12);
		assert_eq!(blake2f_surcharge::<TestWeights>(&input[..212], WEIGHT_PER_GAS), 0);
	}
}
