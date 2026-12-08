//! Stableswap simulator for off-chain trade simulation.
//!
//! This module provides an `AmmSimulator` implementation for the Stableswap pallet,
//! allowing trades to be simulated without modifying chain state. The simulator
//! supports:
//! - Regular swaps between pool assets
//! - Share asset trades (add/remove liquidity)
//! - Spot price calculation

#![cfg_attr(not(feature = "std"), no_std)]

use codec::Decode;
use codec::Encode;
use core::marker::PhantomData;
use hydra_dx_math::stableswap::types::AssetReserve;
use hydra_dx_math::types::Ratio;
use hydradx_traits::amm::AmmSimulator;
use hydradx_traits::amm::SimulatorError;
use hydradx_traits::amm::TradeResult;
use hydradx_traits::router::{PoolEdge, PoolType};
use ice_support::AssetId;
use ice_support::Balance;
use pallet_stableswap::types::PoolInfo;
use pallet_stableswap::types::PoolPegInfo;
use pallet_stableswap::types::PoolSnapshot;
use pallet_stableswap::types::Tradability;
use sp_runtime::FixedPointNumber;
use sp_std::collections::btree_map::BTreeMap;
use sp_std::vec::Vec;

const D_ITERATIONS: u8 = hydra_dx_math::stableswap::MAX_D_ITERATIONS;
const Y_ITERATIONS: u8 = hydra_dx_math::stableswap::MAX_Y_ITERATIONS;

//0.01%
const TEST_SHARES_PERCENTAGE: Balance = 10_000;

pub struct Simulator<DataProvider>(PhantomData<DataProvider>);

/// Snapshot of all Stableswap pools for simulation purposes.
///
/// Contains all pool snapshots needed to simulate trades without
/// accessing chain storage. The pool_id (share asset id) is used as the key.
#[derive(Clone, Debug, Default, Encode, Decode)]
pub struct StableswapSnapshot {
	pub pools: BTreeMap<AssetId, PoolSnapshot<AssetId>>,
	pub min_trading_limit: Balance,
	/// Mirrors `Stableswap::AssetTradability`, keyed by `(pool_id, asset_id)`; absent = every
	/// operation allowed. Filled by the node after decoding, not shipped: skipping it keeps the
	/// encoding the runtime produces unchanged.
	#[codec(skip)]
	pub tradability: BTreeMap<(AssetId, AssetId), Tradability>,
}

impl StableswapSnapshot {
	pub fn get_pool(&self, pool_id: AssetId) -> Option<&PoolSnapshot<AssetId>> {
		self.pools.get(&pool_id)
	}

	pub fn with_updated_pool(mut self, pool_id: AssetId, snapshot: PoolSnapshot<AssetId>) -> Self {
		self.pools.insert(pool_id, snapshot);
		self
	}

	/// Fills `tradability` from raw `Stableswap::AssetTradability` storage. `storage` returns the
	/// value under a key, `None` when unset.
	pub fn fill_asset_tradability<T>(&mut self, storage: impl Fn(&[u8]) -> Option<Vec<u8>>)
	where
		T: pallet_stableswap::Config<AssetId = AssetId>,
	{
		self.tradability = self
			.pools
			.iter()
			.flat_map(|(pool_id, pool)| pool.assets.iter().map(move |asset_id| (*pool_id, *asset_id)))
			.filter_map(|(pool_id, asset_id)| {
				let key = pallet_stableswap::AssetTradability::<T>::hashed_key_for(pool_id, asset_id);
				let state = Tradability::decode(&mut &storage(&key)?[..]).ok()?;
				Some(((pool_id, asset_id), state))
			})
			.collect();
	}
}

pub trait DataProvider {
	type BlockNumber;

	fn pools() -> impl Iterator<Item = (AssetId, PoolInfo<AssetId, Self::BlockNumber>)>;

	fn pool_pegs(pool_id: AssetId) -> Option<PoolPegInfo<Self::BlockNumber, AssetId>>;

	fn create_snapshot(pool_id: AssetId) -> Option<PoolSnapshot<AssetId>>;

	fn min_trading_limit() -> Balance;
}

impl<DP: DataProvider> AmmSimulator for Simulator<DP> {
	type Snapshot = StableswapSnapshot;

	fn pool_type() -> PoolType<AssetId> {
		PoolType::Stableswap(0) // Representative value
	}

	/// Override to match any Stableswap pool, regardless of pool_id
	fn matches_pool_type(pool_type: PoolType<AssetId>) -> bool {
		matches!(pool_type, PoolType::Stableswap(_))
	}

	fn snapshot() -> Self::Snapshot {
		let mut pools = BTreeMap::new();

		for (pool_id, pool) in DP::pools() {
			// TODO: we skip incorrect pools - this was likely due to incorrect snapshots used in tests
			// but verify!
			if let Some(peg_info) = DP::pool_pegs(pool_id) {
				if peg_info.current.len() != pool.assets.len() {
					debug_assert!(false, "all assets should have pegs");
					continue;
				}
			}

			if let Some(pool_snapshot) = DP::create_snapshot(pool_id) {
				// TODO: same here as above
				if pool_snapshot.pegs.len() != pool_snapshot.reserves.len() {
					debug_assert!(false, "all reserves should have pegs");
					continue;
				}

				// TODO: this should be removed, some pools dont have pegs
				// but issue with snapshosting mechanism?!
				if pool_snapshot.pegs.is_empty() {
					continue;
				}

				let assets: Vec<AssetId> = pool_snapshot.assets.iter().copied().collect();
				let snapshot = PoolSnapshot {
					assets: assets.try_into().unwrap_or_default(),
					reserves: pool_snapshot.reserves,
					amplification: pool_snapshot.amplification,
					fee: pool_snapshot.fee,
					block_fee: pool_snapshot.block_fee,
					pegs: pool_snapshot.pegs,
					share_issuance: pool_snapshot.share_issuance,
				};
				pools.insert(pool_id, snapshot);
			}
		}

		StableswapSnapshot {
			pools,
			min_trading_limit: DP::min_trading_limit(),
			tradability: BTreeMap::new(),
		}
	}

	fn simulate_sell(
		asset_in: AssetId,
		asset_out: AssetId,
		amount_in: Balance,
		min_amount_out: Balance,
		snapshot: &Self::Snapshot,
	) -> Result<(Self::Snapshot, TradeResult), SimulatorError> {
		if asset_in == asset_out {
			return Err(SimulatorError::Other);
		}

		if amount_in < snapshot.min_trading_limit {
			return Err(SimulatorError::TradeTooSmall);
		}

		let (pool_id, pool_snapshot) = find_pool(asset_in, asset_out, snapshot)?;

		if !hop_allowed(pool_id, asset_in, asset_out, snapshot) {
			return Err(SimulatorError::Other);
		}

		if asset_in == pool_id {
			return simulate_remove_liquidity_sell(
				pool_id,
				asset_out,
				amount_in,
				min_amount_out,
				pool_snapshot,
				snapshot,
			);
		}

		if asset_out == pool_id {
			return simulate_add_liquidity_sell(pool_id, asset_in, amount_in, min_amount_out, pool_snapshot, snapshot);
		}

		simulate_regular_sell(asset_in, asset_out, amount_in, min_amount_out, pool_snapshot, snapshot)
	}

	fn simulate_buy(
		asset_in: AssetId,
		asset_out: AssetId,
		amount_out: Balance,
		max_amount_in: Balance,
		snapshot: &Self::Snapshot,
	) -> Result<(Self::Snapshot, TradeResult), SimulatorError> {
		if asset_in == asset_out {
			return Err(SimulatorError::Other);
		}

		let (pool_id, pool_snapshot) = find_pool(asset_in, asset_out, snapshot)?;

		if !hop_allowed(pool_id, asset_in, asset_out, snapshot) {
			return Err(SimulatorError::Other);
		}

		if asset_in == pool_id {
			return simulate_remove_liquidity_buy(
				pool_id,
				asset_out,
				amount_out,
				max_amount_in,
				pool_snapshot,
				snapshot,
			);
		}

		if asset_out == pool_id {
			return simulate_add_liquidity_buy(pool_id, asset_in, amount_out, max_amount_in, pool_snapshot, snapshot);
		}

		simulate_regular_buy(asset_in, asset_out, amount_out, max_amount_in, pool_snapshot, snapshot)
	}

	fn get_spot_price(
		asset_in: AssetId,
		asset_out: AssetId,
		snapshot: &Self::Snapshot,
	) -> Result<Ratio, SimulatorError> {
		let (pool_id, pool_snapshot) = find_pool(asset_in, asset_out, snapshot)?;

		if asset_in == pool_id {
			// Price = how much asset_out you get per 1 share
			// Using a small simulation to determine spot price
			let test_shares = pool_snapshot.share_issuance / TEST_SHARES_PERCENTAGE;
			if test_shares == 0 {
				return Err(SimulatorError::InsufficientLiquidity);
			}

			let asset_idx = pool_snapshot
				.asset_idx(asset_out)
				.ok_or(SimulatorError::AssetNotFound)?;
			let pegs: Vec<(Balance, Balance)> = pool_snapshot.pegs.to_vec();

			let (amount_out, _fee) =
				hydra_dx_math::stableswap::calculate_withdraw_one_asset::<D_ITERATIONS, Y_ITERATIONS>(
					&pool_snapshot.reserves,
					test_shares,
					asset_idx,
					pool_snapshot.share_issuance,
					pool_snapshot.amplification,
					pool_snapshot.block_fee,
					&pegs,
				)
				.ok_or(SimulatorError::MathError)?;

			// Price = amount_out / test_shares
			return Ok(Ratio::new(amount_out, test_shares));
		}

		if asset_out == pool_id {
			// Price = how many shares you get per 1 unit of asset_in
			let asset_idx = pool_snapshot.asset_idx(asset_in).ok_or(SimulatorError::AssetNotFound)?;
			let decimals = pool_snapshot.reserves[asset_idx].decimals;
			let test_amount = 10u128.pow(decimals as u32); // 1 unit of asset

			let mut updated_reserves: Vec<AssetReserve> = pool_snapshot.reserves.to_vec();
			updated_reserves[asset_idx].amount = updated_reserves[asset_idx]
				.amount
				.checked_add(test_amount)
				.ok_or(SimulatorError::MathError)?;

			let pegs: Vec<(Balance, Balance)> = pool_snapshot.pegs.to_vec();

			let (shares_out, _fees) = hydra_dx_math::stableswap::calculate_shares::<D_ITERATIONS>(
				&pool_snapshot.reserves,
				&updated_reserves,
				pool_snapshot.amplification,
				pool_snapshot.share_issuance,
				pool_snapshot.block_fee,
				&pegs,
			)
			.ok_or(SimulatorError::MathError)?;

			// Price = shares_out / test_amount
			return Ok(Ratio::new(shares_out, test_amount));
		}

		let mut decimals_in = 0;
		let mut decimals_out = 0;
		let assets_with_reserves: Vec<(u32, AssetReserve)> = pool_snapshot
			.assets
			.iter()
			.zip(pool_snapshot.reserves.iter())
			.map(|(id, r)| {
				if *id == asset_in {
					decimals_in = r.decimals
				}

				if *id == asset_out {
					decimals_out = r.decimals
				}

				(*id, *r)
			})
			.collect();

		let pegs: Vec<(Balance, Balance)> = pool_snapshot.pegs.to_vec();

		//NOTE: calculate_spot_price returns [in/out] so we have to do 1/spot_price
		let spot_price = hydra_dx_math::stableswap::calculate_spot_price(
			pool_id,
			assets_with_reserves,
			pool_snapshot.amplification,
			asset_in,
			asset_out,
			pool_snapshot.share_issuance,
			snapshot.min_trading_limit,
			Some(pool_snapshot.block_fee),
			&pegs,
		)
		.ok_or(SimulatorError::MathError)?
		.reciprocal()
		.ok_or(SimulatorError::MathError)?;

		//NOTE: spot price between 2 assets is normalized to 18 dec. so we have to demormalize it
		if decimals_in > decimals_out {
			let m = 10u128.pow((decimals_in - decimals_out) as u32);
			return Ok(Ratio::new(
				spot_price.into_inner(),
				sp_runtime::FixedU128::DIV.saturating_mul(m),
			));
		} else if decimals_out > decimals_in {
			let m = 10u128.pow((decimals_out - decimals_in) as u32);
			return Ok(Ratio::new(
				spot_price.into_inner().saturating_mul(m),
				sp_runtime::FixedU128::DIV,
			));
		}

		Ok(Ratio::new(spot_price.into_inner(), sp_runtime::FixedU128::DIV))
	}

	fn can_trade(asset_in: AssetId, asset_out: AssetId, snapshot: &Self::Snapshot) -> Option<PoolType<AssetId>> {
		let (pool_id, _) = find_pool(asset_in, asset_out, snapshot).ok()?;
		hop_allowed(pool_id, asset_in, asset_out, snapshot).then_some(PoolType::Stableswap(pool_id))
	}

	fn pool_edges(snapshot: &Self::Snapshot) -> Vec<PoolEdge<AssetId>> {
		snapshot
			.pools
			.iter()
			.map(|(&pool_id, pool)| {
				let mut assets = pool.assets.to_vec();
				// Include the share asset (pool_id) so route discovery can find
				// paths through the pool's share token (e.g., add/remove liquidity routes).
				if !assets.contains(&pool_id) {
					assets.push(pool_id);
				}
				PoolEdge {
					pool_type: PoolType::Stableswap(pool_id),
					assets,
				}
			})
			.collect()
	}
}

/// Whether the pallet would execute the hop: a swap needs `SELL` on `asset_in` and `BUY` on
/// `asset_out`; a hop to or from the share asset is a liquidity operation on the other asset.
fn hop_allowed(pool_id: AssetId, asset_in: AssetId, asset_out: AssetId, snapshot: &StableswapSnapshot) -> bool {
	let allows = |asset_id: AssetId, operation: Tradability| {
		snapshot
			.tradability
			.get(&(pool_id, asset_id))
			.copied()
			.unwrap_or_default()
			.contains(operation)
	};

	if asset_in == pool_id {
		allows(asset_out, Tradability::REMOVE_LIQUIDITY)
	} else if asset_out == pool_id {
		allows(asset_in, Tradability::ADD_LIQUIDITY)
	} else {
		allows(asset_in, Tradability::SELL) && allows(asset_out, Tradability::BUY)
	}
}

fn find_pool(
	asset_a: AssetId,
	asset_b: AssetId,
	snapshot: &StableswapSnapshot,
) -> Result<(AssetId, &PoolSnapshot<AssetId>), SimulatorError> {
	if let Some(pool) = snapshot.pools.get(&asset_a) {
		if pool.assets.contains(&asset_b) {
			return Ok((asset_a, pool));
		}
	}

	if let Some(pool) = snapshot.pools.get(&asset_b) {
		if pool.assets.contains(&asset_a) {
			return Ok((asset_b, pool));
		}
	}

	for (pool_id, pool) in &snapshot.pools {
		let has_a = pool.assets.contains(&asset_a);
		let has_b = pool.assets.contains(&asset_b);
		if has_a && has_b {
			return Ok((*pool_id, pool));
		}
	}

	Err(SimulatorError::AssetNotFound)
}

fn simulate_regular_sell(
	asset_in: AssetId,
	asset_out: AssetId,
	amount_in: Balance,
	min_amount_out: Balance,
	pool_snapshot: &PoolSnapshot<AssetId>,
	snapshot: &StableswapSnapshot,
) -> Result<(StableswapSnapshot, TradeResult), SimulatorError> {
	let index_in = pool_snapshot.asset_idx(asset_in).ok_or(SimulatorError::AssetNotFound)?;
	let index_out = pool_snapshot
		.asset_idx(asset_out)
		.ok_or(SimulatorError::AssetNotFound)?;

	let initial_reserves = &pool_snapshot.reserves;

	if initial_reserves[index_in].is_zero() || initial_reserves[index_out].is_zero() {
		return Err(SimulatorError::InsufficientLiquidity);
	}

	let pegs: Vec<(Balance, Balance)> = pool_snapshot.pegs.to_vec();

	let (amount_out, _fee) = hydra_dx_math::stableswap::calculate_out_given_in_with_fee::<D_ITERATIONS, Y_ITERATIONS>(
		initial_reserves,
		index_in,
		index_out,
		amount_in,
		pool_snapshot.amplification,
		pool_snapshot.fee,
		&pegs,
	)
	.ok_or(SimulatorError::MathError)?;

	if amount_out < min_amount_out {
		return Err(SimulatorError::LimitNotMet);
	}

	let updated_pool = pool_snapshot.clone().update_reserves(
		hydradx_traits::stableswap::AssetAmount::new(asset_in, amount_in),
		hydradx_traits::stableswap::AssetAmount::new(asset_out, amount_out),
	);

	let pool_id = find_pool_id_for_snapshot(pool_snapshot, snapshot)?;
	let updated_snapshot = snapshot.clone().with_updated_pool(pool_id, updated_pool);

	Ok((updated_snapshot, TradeResult::new(amount_in, amount_out)))
}

fn simulate_regular_buy(
	asset_in: AssetId,
	asset_out: AssetId,
	amount_out: Balance,
	max_amount_in: Balance,
	pool_snapshot: &PoolSnapshot<AssetId>,
	snapshot: &StableswapSnapshot,
) -> Result<(StableswapSnapshot, TradeResult), SimulatorError> {
	let index_in = pool_snapshot.asset_idx(asset_in).ok_or(SimulatorError::AssetNotFound)?;
	let index_out = pool_snapshot
		.asset_idx(asset_out)
		.ok_or(SimulatorError::AssetNotFound)?;

	let initial_reserves = &pool_snapshot.reserves;

	if initial_reserves[index_out].amount <= amount_out || initial_reserves[index_in].is_zero() {
		return Err(SimulatorError::InsufficientLiquidity);
	}

	let pegs: Vec<(Balance, Balance)> = pool_snapshot.pegs.to_vec();

	let (amount_in, _fee) = hydra_dx_math::stableswap::calculate_in_given_out_with_fee::<D_ITERATIONS, Y_ITERATIONS>(
		initial_reserves,
		index_in,
		index_out,
		amount_out,
		pool_snapshot.amplification,
		pool_snapshot.fee,
		&pegs,
	)
	.ok_or(SimulatorError::MathError)?;

	if amount_in > max_amount_in {
		return Err(SimulatorError::LimitNotMet);
	}

	// Update reserves
	let updated_pool = pool_snapshot.clone().update_reserves(
		hydradx_traits::stableswap::AssetAmount::new(asset_in, amount_in),
		hydradx_traits::stableswap::AssetAmount::new(asset_out, amount_out),
	);

	let pool_id = find_pool_id_for_snapshot(pool_snapshot, snapshot)?;
	let updated_snapshot = snapshot.clone().with_updated_pool(pool_id, updated_pool);

	Ok((updated_snapshot, TradeResult::new(amount_in, amount_out)))
}

fn simulate_add_liquidity_sell(
	pool_id: AssetId,
	asset_in: AssetId,
	amount_in: Balance,
	min_shares_out: Balance,
	pool_snapshot: &PoolSnapshot<AssetId>,
	snapshot: &StableswapSnapshot,
) -> Result<(StableswapSnapshot, TradeResult), SimulatorError> {
	let asset_idx = pool_snapshot.asset_idx(asset_in).ok_or(SimulatorError::AssetNotFound)?;

	let mut updated_reserves: Vec<AssetReserve> = pool_snapshot.reserves.to_vec();
	updated_reserves[asset_idx].amount = updated_reserves[asset_idx]
		.amount
		.checked_add(amount_in)
		.ok_or(SimulatorError::MathError)?;

	let pegs: Vec<(Balance, Balance)> = pool_snapshot.pegs.to_vec();

	let (shares_out, _fees) = hydra_dx_math::stableswap::calculate_shares::<D_ITERATIONS>(
		&pool_snapshot.reserves,
		&updated_reserves,
		pool_snapshot.amplification,
		pool_snapshot.share_issuance,
		pool_snapshot.block_fee,
		&pegs,
	)
	.ok_or(SimulatorError::MathError)?;

	if shares_out < min_shares_out {
		return Err(SimulatorError::LimitNotMet);
	}

	let updated_pool = pool_snapshot
		.clone()
		.update_shares_and_reserve(asset_in, amount_in as i128, shares_out as i128);
	let updated_snapshot = snapshot.clone().with_updated_pool(pool_id, updated_pool);

	Ok((updated_snapshot, TradeResult::new(amount_in, shares_out)))
}

/// Simulate adding liquidity: buy specific amount of shares with asset
fn simulate_add_liquidity_buy(
	pool_id: AssetId,
	asset_in: AssetId,
	shares_out: Balance,
	max_amount_in: Balance,
	pool_snapshot: &PoolSnapshot<AssetId>,
	snapshot: &StableswapSnapshot,
) -> Result<(StableswapSnapshot, TradeResult), SimulatorError> {
	let asset_idx = pool_snapshot.asset_idx(asset_in).ok_or(SimulatorError::AssetNotFound)?;

	let pegs: Vec<(Balance, Balance)> = pool_snapshot.pegs.to_vec();

	// Calculate how much asset is needed to get the desired shares
	let (amount_in, _fee) = hydra_dx_math::stableswap::calculate_add_one_asset::<D_ITERATIONS, Y_ITERATIONS>(
		&pool_snapshot.reserves,
		shares_out,
		asset_idx,
		pool_snapshot.share_issuance,
		pool_snapshot.amplification,
		pool_snapshot.block_fee,
		&pegs,
	)
	.ok_or(SimulatorError::MathError)?;

	if amount_in > max_amount_in {
		return Err(SimulatorError::LimitNotMet);
	}

	let updated_pool = pool_snapshot
		.clone()
		.update_shares_and_reserve(asset_in, amount_in as i128, shares_out as i128);
	let updated_snapshot = snapshot.clone().with_updated_pool(pool_id, updated_pool);

	Ok((updated_snapshot, TradeResult::new(amount_in, shares_out)))
}

fn simulate_remove_liquidity_sell(
	pool_id: AssetId,
	asset_out: AssetId,
	shares_in: Balance,
	min_amount_out: Balance,
	pool_snapshot: &PoolSnapshot<AssetId>,
	snapshot: &StableswapSnapshot,
) -> Result<(StableswapSnapshot, TradeResult), SimulatorError> {
	let asset_idx = pool_snapshot
		.asset_idx(asset_out)
		.ok_or(SimulatorError::AssetNotFound)?;

	let pegs: Vec<(Balance, Balance)> = pool_snapshot.pegs.to_vec();

	let (amount_out, _fee) = hydra_dx_math::stableswap::calculate_withdraw_one_asset::<D_ITERATIONS, Y_ITERATIONS>(
		&pool_snapshot.reserves,
		shares_in,
		asset_idx,
		pool_snapshot.share_issuance,
		pool_snapshot.amplification,
		pool_snapshot.block_fee,
		&pegs,
	)
	.ok_or(SimulatorError::MathError)?;

	if amount_out < min_amount_out {
		return Err(SimulatorError::LimitNotMet);
	}

	let updated_pool =
		pool_snapshot
			.clone()
			.update_shares_and_reserve(asset_out, -(amount_out as i128), -(shares_in as i128));
	let updated_snapshot = snapshot.clone().with_updated_pool(pool_id, updated_pool);

	Ok((updated_snapshot, TradeResult::new(shares_in, amount_out)))
}

fn simulate_remove_liquidity_buy(
	pool_id: AssetId,
	asset_out: AssetId,
	amount_out: Balance,
	max_shares_in: Balance,
	pool_snapshot: &PoolSnapshot<AssetId>,
	snapshot: &StableswapSnapshot,
) -> Result<(StableswapSnapshot, TradeResult), SimulatorError> {
	let asset_idx = pool_snapshot
		.asset_idx(asset_out)
		.ok_or(SimulatorError::AssetNotFound)?;

	let pegs: Vec<(Balance, Balance)> = pool_snapshot.pegs.to_vec();

	let (shares_in, _fees) = hydra_dx_math::stableswap::calculate_shares_for_amount::<D_ITERATIONS>(
		&pool_snapshot.reserves,
		asset_idx,
		amount_out,
		pool_snapshot.amplification,
		pool_snapshot.share_issuance,
		pool_snapshot.block_fee,
		&pegs,
	)
	.ok_or(SimulatorError::MathError)?;

	if shares_in > max_shares_in {
		return Err(SimulatorError::LimitNotMet);
	}

	let updated_pool =
		pool_snapshot
			.clone()
			.update_shares_and_reserve(asset_out, -(amount_out as i128), -(shares_in as i128));
	let updated_snapshot = snapshot.clone().with_updated_pool(pool_id, updated_pool);

	Ok((updated_snapshot, TradeResult::new(shares_in, amount_out)))
}

fn find_pool_id_for_snapshot(
	pool_snapshot: &PoolSnapshot<AssetId>,
	snapshot: &StableswapSnapshot,
) -> Result<u32, SimulatorError> {
	for (pool_id, pool) in &snapshot.pools {
		if pool.assets == pool_snapshot.assets {
			return Ok(*pool_id);
		}
	}
	Err(SimulatorError::AssetNotFound)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn test_find_pool_with_share_asset() {
		let mut pools = BTreeMap::new();

		let pool_100 = PoolSnapshot {
			assets: vec![10u32, 11, 12].try_into().unwrap(),
			reserves: vec![
				AssetReserve::new(1000, 18),
				AssetReserve::new(1000, 18),
				AssetReserve::new(1000, 18),
			]
			.try_into()
			.unwrap(),
			amplification: 100,
			fee: sp_runtime::Permill::from_percent(1),
			block_fee: sp_runtime::Permill::from_percent(1),
			pegs: vec![(1, 1), (1, 1), (1, 1)].try_into().unwrap(),
			share_issuance: 3000,
		};
		pools.insert(100, pool_100);

		let snapshot = StableswapSnapshot {
			pools,
			min_trading_limit: 1000,
			tradability: BTreeMap::new(),
		};

		let result = find_pool(10, 11, &snapshot);
		assert!(result.is_ok());
		assert_eq!(result.unwrap().0, 100);

		let result = find_pool(100, 10, &snapshot);
		assert!(result.is_ok());
		assert_eq!(result.unwrap().0, 100);

		let result = find_pool(11, 100, &snapshot);
		assert!(result.is_ok());
		assert_eq!(result.unwrap().0, 100);

		let result = find_pool(99, 98, &snapshot);
		assert!(result.is_err());
	}

	struct NoData;

	impl DataProvider for NoData {
		type BlockNumber = u32;

		fn pools() -> impl Iterator<Item = (AssetId, PoolInfo<AssetId, u32>)> {
			core::iter::empty()
		}
		fn pool_pegs(_: AssetId) -> Option<PoolPegInfo<u32, AssetId>> {
			None
		}
		fn create_snapshot(_: AssetId) -> Option<PoolSnapshot<AssetId>> {
			None
		}
		fn min_trading_limit() -> Balance {
			0
		}
	}

	type Sim = Simulator<NoData>;

	const POOL: AssetId = 100;
	const OTHER_POOL: AssetId = 200;
	const A: AssetId = 10;
	const B: AssetId = 11;
	const C: AssetId = 12;
	const TRI_POOL: AssetId = 300;
	const D: AssetId = 20;
	const E: AssetId = 21;
	const F: AssetId = 22;
	const ONE: Balance = 1_000_000_000_000_000_000;
	const AMOUNT: Balance = 1_000 * ONE;

	fn pool(assets: &[AssetId]) -> PoolSnapshot<AssetId> {
		PoolSnapshot {
			assets: assets.to_vec().try_into().unwrap(),
			reserves: vec![AssetReserve::new(1_000_000 * ONE, 18); assets.len()]
				.try_into()
				.unwrap(),
			amplification: 100,
			fee: sp_runtime::Permill::from_parts(400),
			block_fee: sp_runtime::Permill::from_parts(400),
			pegs: vec![(1, 1); assets.len()].try_into().unwrap(),
			share_issuance: assets.len() as Balance * 1_000_000 * ONE,
		}
	}

	/// Pool 100 holds A and B, pool 200 holds A and C, pool 300 holds D, E and F.
	fn snapshot(tradability: &[((AssetId, AssetId), Tradability)]) -> StableswapSnapshot {
		StableswapSnapshot {
			pools: BTreeMap::from([
				(POOL, pool(&[A, B])),
				(OTHER_POOL, pool(&[A, C])),
				(TRI_POOL, pool(&[D, E, F])),
			]),
			min_trading_limit: 1_000,
			tradability: tradability.iter().copied().collect(),
		}
	}

	fn all_but(operation: Tradability) -> Tradability {
		Tradability::default() - operation
	}

	fn sell(
		asset_in: AssetId,
		asset_out: AssetId,
		snapshot: &StableswapSnapshot,
	) -> Result<TradeResult, SimulatorError> {
		Sim::simulate_sell(asset_in, asset_out, AMOUNT, 0, snapshot).map(|(_, trade)| trade)
	}

	fn buy(
		asset_in: AssetId,
		asset_out: AssetId,
		snapshot: &StableswapSnapshot,
	) -> Result<TradeResult, SimulatorError> {
		Sim::simulate_buy(asset_in, asset_out, AMOUNT, Balance::MAX, snapshot).map(|(_, trade)| trade)
	}

	#[test]
	fn simulate_sell_should_fail_when_asset_in_lacks_sell() {
		let snapshot = snapshot(&[((POOL, A), all_but(Tradability::SELL))]);

		assert_eq!(sell(A, B, &snapshot), Err(SimulatorError::Other));
	}

	#[test]
	fn simulate_sell_should_fail_when_asset_out_lacks_buy() {
		let snapshot = snapshot(&[((POOL, B), all_but(Tradability::BUY))]);

		assert_eq!(sell(A, B, &snapshot), Err(SimulatorError::Other));
	}

	#[test]
	fn simulate_sell_should_fail_when_asset_sold_for_shares_lacks_add_liquidity() {
		let snapshot = snapshot(&[((POOL, A), all_but(Tradability::ADD_LIQUIDITY))]);

		assert_eq!(sell(A, POOL, &snapshot), Err(SimulatorError::Other));
	}

	#[test]
	fn simulate_sell_should_fail_when_asset_bought_with_shares_lacks_remove_liquidity() {
		let snapshot = snapshot(&[((POOL, A), all_but(Tradability::REMOVE_LIQUIDITY))]);

		assert_eq!(sell(POOL, A, &snapshot), Err(SimulatorError::Other));
	}

	#[test]
	fn simulate_sell_should_fail_when_asset_in_is_frozen() {
		let snapshot = snapshot(&[((POOL, A), Tradability::FROZEN)]);

		assert_eq!(sell(A, B, &snapshot), Err(SimulatorError::Other));
	}

	#[test]
	fn simulate_buy_should_fail_when_asset_in_lacks_sell() {
		let snapshot = snapshot(&[((POOL, A), all_but(Tradability::SELL))]);

		assert_eq!(buy(A, B, &snapshot), Err(SimulatorError::Other));
	}

	#[test]
	fn simulate_buy_should_fail_when_asset_out_lacks_buy() {
		let snapshot = snapshot(&[((POOL, B), all_but(Tradability::BUY))]);

		assert_eq!(buy(A, B, &snapshot), Err(SimulatorError::Other));
	}

	#[test]
	fn simulate_buy_should_fail_when_asset_paid_for_shares_lacks_add_liquidity() {
		let snapshot = snapshot(&[((POOL, A), all_but(Tradability::ADD_LIQUIDITY))]);

		assert_eq!(buy(A, POOL, &snapshot), Err(SimulatorError::Other));
	}

	#[test]
	fn simulate_buy_should_fail_when_asset_withdrawn_for_shares_lacks_remove_liquidity() {
		let snapshot = snapshot(&[((POOL, A), all_but(Tradability::REMOVE_LIQUIDITY))]);

		assert_eq!(buy(POOL, A, &snapshot), Err(SimulatorError::Other));
	}

	#[test]
	fn can_trade_should_return_none_when_asset_in_lacks_sell() {
		let snapshot = snapshot(&[((POOL, A), all_but(Tradability::SELL))]);

		assert_eq!(Sim::can_trade(A, B, &snapshot), None);
	}

	#[test]
	fn can_trade_should_return_the_pool_when_only_the_opposite_direction_is_disabled() {
		let snapshot = snapshot(&[((POOL, A), all_but(Tradability::SELL))]);

		assert_eq!(Sim::can_trade(B, A, &snapshot), Some(PoolType::Stableswap(POOL)));
	}

	#[test]
	fn simulate_sell_should_match_unrestricted_trade_when_only_the_opposite_direction_is_disabled() {
		let unrestricted = sell(B, A, &snapshot(&[]));
		assert!(unrestricted.is_ok());
		let snapshot = snapshot(&[((POOL, A), Tradability::BUY | Tradability::REMOVE_LIQUIDITY)]);

		assert_eq!(sell(B, A, &snapshot), unrestricted);
	}

	#[test]
	fn simulate_buy_should_match_unrestricted_trade_when_only_the_opposite_direction_is_disabled() {
		let unrestricted = buy(B, A, &snapshot(&[]));
		assert!(unrestricted.is_ok());
		let snapshot = snapshot(&[((POOL, A), Tradability::BUY | Tradability::REMOVE_LIQUIDITY)]);

		assert_eq!(buy(B, A, &snapshot), unrestricted);
	}

	#[test]
	fn simulate_sell_should_match_unrestricted_withdrawal_when_only_sell_and_add_liquidity_are_disabled() {
		let unrestricted = sell(POOL, A, &snapshot(&[]));
		assert!(unrestricted.is_ok());
		let snapshot = snapshot(&[((POOL, A), Tradability::BUY | Tradability::REMOVE_LIQUIDITY)]);

		assert_eq!(sell(POOL, A, &snapshot), unrestricted);
	}

	#[test]
	fn simulate_sell_should_match_unrestricted_trade_when_only_liquidity_flags_are_disabled() {
		let unrestricted = sell(A, B, &snapshot(&[]));
		assert!(unrestricted.is_ok());
		let swaps_only = Tradability::SELL | Tradability::BUY;
		let snapshot = snapshot(&[((POOL, A), swaps_only), ((POOL, B), swaps_only)]);

		assert_eq!(sell(A, B, &snapshot), unrestricted);
	}

	#[test]
	fn simulate_sell_should_match_unrestricted_deposit_when_only_sell_and_buy_are_disabled() {
		let unrestricted = sell(A, POOL, &snapshot(&[]));
		assert!(unrestricted.is_ok());
		let liquidity_only = Tradability::ADD_LIQUIDITY | Tradability::REMOVE_LIQUIDITY;
		let snapshot = snapshot(&[((POOL, A), liquidity_only)]);

		assert_eq!(sell(A, POOL, &snapshot), unrestricted);
	}

	#[test]
	fn simulate_sell_should_match_unrestricted_trade_when_the_asset_is_frozen_in_another_pool() {
		let unrestricted = sell(A, C, &snapshot(&[]));
		assert!(unrestricted.is_ok());
		let snapshot = snapshot(&[((POOL, A), Tradability::FROZEN)]);

		assert_eq!(sell(A, C, &snapshot), unrestricted);
	}

	#[test]
	fn simulate_sell_should_match_unrestricted_trade_when_a_third_asset_of_the_pool_is_frozen() {
		let unrestricted = sell(E, F, &snapshot(&[]));
		assert!(unrestricted.is_ok());
		let snapshot = snapshot(&[((TRI_POOL, D), Tradability::FROZEN)]);

		assert_eq!(sell(E, F, &snapshot), unrestricted);
	}

	#[test]
	fn simulate_buy_should_match_unrestricted_trade_when_a_third_asset_of_the_pool_is_frozen() {
		let unrestricted = buy(E, F, &snapshot(&[]));
		assert!(unrestricted.is_ok());
		let snapshot = snapshot(&[((TRI_POOL, D), Tradability::FROZEN)]);

		assert_eq!(buy(E, F, &snapshot), unrestricted);
	}

	#[test]
	fn simulate_sell_should_match_unrestricted_deposit_when_another_asset_of_the_pool_is_frozen() {
		let unrestricted = sell(E, TRI_POOL, &snapshot(&[]));
		assert!(unrestricted.is_ok());
		let snapshot = snapshot(&[((TRI_POOL, D), Tradability::FROZEN)]);

		assert_eq!(sell(E, TRI_POOL, &snapshot), unrestricted);
	}

	#[test]
	fn simulate_sell_should_fail_when_asset_out_is_frozen() {
		let snapshot = snapshot(&[((TRI_POOL, D), Tradability::FROZEN)]);

		assert_eq!(sell(E, D, &snapshot), Err(SimulatorError::Other));
	}

	#[test]
	fn can_trade_should_return_the_pool_when_a_third_asset_of_the_pool_is_frozen() {
		let snapshot = snapshot(&[((TRI_POOL, D), Tradability::FROZEN)]);

		assert_eq!(Sim::can_trade(E, F, &snapshot), Some(PoolType::Stableswap(TRI_POOL)));
	}

	#[test]
	fn simulate_sell_should_keep_tradability_in_the_returned_snapshot() {
		let snapshot = snapshot(&[((POOL, A), all_but(Tradability::SELL))]);

		let (after, _) = Sim::simulate_sell(B, A, AMOUNT, 0, &snapshot).unwrap();

		assert_eq!(after.tradability, snapshot.tradability);
	}

	#[test]
	fn get_spot_price_should_match_unrestricted_price_when_the_direction_is_disabled() {
		let unrestricted = Sim::get_spot_price(A, B, &snapshot(&[])).map(|price| (price.n, price.d));
		assert!(unrestricted.is_ok());
		let snapshot = snapshot(&[((POOL, A), all_but(Tradability::SELL))]);

		assert_eq!(
			Sim::get_spot_price(A, B, &snapshot).map(|price| (price.n, price.d)),
			unrestricted
		);
	}

	#[test]
	fn snapshot_encoding_should_not_change_when_tradability_is_set() {
		let shipped = snapshot(&[]).encode();

		assert_eq!(snapshot(&[((POOL, A), Tradability::FROZEN)]).encode(), shipped);
	}
}
