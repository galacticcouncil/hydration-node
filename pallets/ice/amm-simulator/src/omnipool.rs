#![cfg_attr(not(feature = "std"), no_std)]

use codec::Decode;
use codec::Encode;
use core::marker::PhantomData;
use hydra_dx_math::omnipool::apply_slip_fee_level;
use hydra_dx_math::omnipool::types::HubTradeSlipFees;
use hydra_dx_math::omnipool::types::SignedBalance;
use hydra_dx_math::omnipool::types::TradeFee;
use hydra_dx_math::omnipool::types::TradeSlipFees;
use hydra_dx_math::support::rational::round_to_rational;
use hydra_dx_math::support::rational::Rounding;
use hydra_dx_math::types::Ratio;
use hydradx_traits::amm::AmmSimulator;
use hydradx_traits::amm::SimulatorError;
use hydradx_traits::amm::TradeResult;
use hydradx_traits::router::{PoolEdge, PoolType};
use ice_support::AssetId;
use ice_support::Balance;
use pallet_omnipool::types::AssetReserveState;
use pallet_omnipool::types::AssetState;
use pallet_omnipool::types::SlipFeeConfig;
use pallet_omnipool::types::SlipFeeLevels;
use pallet_omnipool::types::Tradability;
use primitive_types::U256;
use primitives::constants::chain::CORE_ASSET_ID;
use sp_runtime::traits::Zero;
use sp_runtime::Permill;
use sp_std::collections::btree_map::BTreeMap;
use sp_std::vec::Vec;

pub trait DataProvider {
	type AccountId;

	fn protocol_account() -> Self::AccountId;

	fn assets() -> impl Iterator<Item = (AssetId, AssetState<Balance>)>;

	fn free_balance(currncy_id: AssetId, who: &Self::AccountId) -> Balance;

	fn fee(key: (AssetId, Balance)) -> (Permill, Permill);

	fn hub_asset_id() -> AssetId;

	fn min_trading_limit() -> Balance;

	fn max_in_ratio() -> Balance;

	fn max_out_ratio() -> Balance;

	fn slip_fee() -> Option<SlipFeeConfig>;

	fn slip_fee_levels() -> impl Iterator<Item = (AssetId, SlipFeeLevels)>;

	/// Whether the protocol fee leaves the pool instead of going to HDX's hub reserve.
	fn protocol_fee_consumed() -> bool;
}

/// Snapshot of Omnipool state for simulation purposes.
///
/// Contains all asset states needed to simulate trades without
/// accessing chain storage.
#[derive(Clone, Debug, Default, Encode, Decode)]
pub struct OmnipoolSnapshot {
	/// Asset states: AssetId -> AssetReserveState
	pub assets: BTreeMap<AssetId, AssetReserveState<Balance>>,
	/// Asset fees: AssetId -> (asset_fee, protocol_fee)
	/// Stored separately to avoid changing AssetReserveState type
	pub fees: BTreeMap<AssetId, (Permill, Permill)>,
	/// Hub asset id
	pub hub_asset_id: AssetId,
	/// Minimum trading limit
	pub min_trading_limit: Balance,
	/// Max in ratio
	pub max_in_ratio: Balance,
	/// Max out ratio
	pub max_out_ratio: Balance,
	/// Global slip fee configuration.
	pub slip_fee: Option<SlipFeeConfig>,
	/// Snapshot of each asset's hub_reserve at the start of the current block.
	pub slip_fee_hubreserve_at_block_start: BTreeMap<AssetId, Balance>,
	/// Cumulative net hub asset delta per asset in the current block.
	pub slip_fee_delta: BTreeMap<AssetId, SignedBalance>,
	/// Mirrors `Omnipool::HubAssetTradability` lacking `SELL`. Set by the node, not
	/// shipped: skipping it keeps the encoding the runtime produces unchanged.
	#[codec(skip)]
	pub hub_sells_disabled: bool,
	/// Mirrors `Omnipool::SlipFeeLevel`; absent = 100 / 100. Filled by `snapshot()` in-process and by
	/// the node after decoding: skipping it keeps the encoding the runtime produces unchanged.
	#[codec(skip)]
	pub slip_fee_levels: BTreeMap<AssetId, SlipFeeLevels>,
	/// Base (asset fee, protocol fee) per asset. When set, sells use these and no slip fee, as a
	/// liquidation sale does on-chain. Set by the node, not shipped.
	#[codec(skip)]
	pub base_fees: Option<BTreeMap<AssetId, (Permill, Permill)>>,
	/// Set while a protocol fee receiver is configured: the fee then leaves the pool and HDX's hub
	/// reserve does not grow. Filled by `snapshot()` in-process and by the node after decoding.
	#[codec(skip)]
	pub protocol_fee_consumed: bool,
}

impl OmnipoolSnapshot {
	pub fn get_asset(&self, asset_id: AssetId) -> Option<&AssetReserveState<Balance>> {
		self.assets.get(&asset_id)
	}

	pub fn get_fees(&self, asset_id: AssetId) -> (Permill, Permill) {
		self.fees
			.get(&asset_id)
			.copied()
			.unwrap_or((Permill::zero(), Permill::zero()))
	}

	pub fn with_updated_asset(mut self, asset_id: AssetId, state: AssetReserveState<Balance>) -> Self {
		self.assets.insert(asset_id, state);
		self
	}

	pub fn with_q0(mut self, asset_id: AssetId, hub_reserve: Balance) -> Self {
		self.slip_fee_hubreserve_at_block_start.insert(asset_id, hub_reserve);
		self
	}

	pub fn with_slip_delta(mut self, asset_id: AssetId, delta: SignedBalance) -> Self {
		self.slip_fee_delta.insert(asset_id, delta);
		self
	}

	/// `pallet_omnipool::process_protocol_fee`: the unburned protocol fee, slip fee
	/// included, is added to HDX's hub reserve after every trade, unless a receiver consumes it.
	fn with_protocol_fee(mut self, fee: &TradeFee<Balance>) -> Self {
		if self.protocol_fee_consumed {
			return self;
		}
		if let Some(hdx) = self.assets.get_mut(&CORE_ASSET_ID) {
			hdx.hub_reserve = hdx
				.hub_reserve
				.saturating_add(fee.protocol_fee.saturating_sub(fee.burned_protocol_fee));
		}
		self
	}

	pub fn load_trade_slip_fees(
		&self,
		asset_in: AssetId,
		asset_in_hub_reserve: Balance,
		asset_out: AssetId,
		asset_out_hub_reserve: Balance,
	) -> Option<TradeSlipFees> {
		let cfg = self.slip_fee.clone()?;
		let (asset_in_hub_reserve, asset_in_max_slip_fee) = self.slip_fee_side(
			asset_in,
			asset_in_hub_reserve,
			cfg.max_slip_fee,
			self.levels(asset_in).level_in,
		);
		let (asset_out_hub_reserve, asset_out_max_slip_fee) = self.slip_fee_side(
			asset_out,
			asset_out_hub_reserve,
			cfg.max_slip_fee,
			self.levels(asset_out).level_out,
		);

		Some(TradeSlipFees {
			asset_in_hub_reserve,
			asset_in_delta: *self.slip_fee_delta.get(&asset_in).unwrap_or(&SignedBalance::default()),
			asset_out_hub_reserve,
			asset_out_delta: *self.slip_fee_delta.get(&asset_out).unwrap_or(&SignedBalance::default()),
			asset_in_max_slip_fee,
			asset_out_max_slip_fee,
		})
	}

	pub fn load_hub_trade_slip_fees(
		&self,
		asset_out: AssetId,
		asset_out_hub_reserve: Balance,
	) -> Option<HubTradeSlipFees> {
		let cfg = self.slip_fee.clone()?;
		let (asset_hub_reserve, max_slip_fee) = self.slip_fee_side(
			asset_out,
			asset_out_hub_reserve,
			cfg.max_slip_fee,
			self.levels(asset_out).level_out,
		);

		Some(HubTradeSlipFees {
			asset_hub_reserve,
			asset_delta: *self.slip_fee_delta.get(&asset_out).unwrap_or(&SignedBalance::default()),
			max_slip_fee,
		})
	}

	/// Raw block-start hub reserve. This, not the level-scaled value, is what gets written back,
	/// otherwise the next trade on the same asset would scale it again.
	fn q0(&self, asset_id: AssetId, current_hub_reserve: Balance) -> Balance {
		*self
			.slip_fee_hubreserve_at_block_start
			.get(&asset_id)
			.unwrap_or(&current_hub_reserve)
	}

	fn levels(&self, asset_id: AssetId) -> SlipFeeLevels {
		self.slip_fee_levels.get(&asset_id).copied().unwrap_or_default()
	}

	fn slip_fee_side(
		&self,
		asset_id: AssetId,
		current_hub_reserve: Balance,
		max_slip_fee: Permill,
		level: u8,
	) -> (Balance, Permill) {
		apply_slip_fee_level(self.q0(asset_id, current_hub_reserve), max_slip_fee, level)
	}

	/// Fills `slip_fee_levels` from raw `Omnipool::SlipFeeLevel` storage. `storage` returns the
	/// value under a key, `None` when unset. A value that does not decode leaves the asset at the default.
	pub fn fill_slip_fee_levels<T>(&mut self, storage: impl Fn(&[u8]) -> Option<Vec<u8>>)
	where
		T: pallet_omnipool::Config<AssetId = AssetId>,
	{
		self.slip_fee_levels = self
			.assets
			.keys()
			.filter_map(|asset_id| {
				let key = pallet_omnipool::SlipFeeLevel::<T>::hashed_key_for(asset_id);
				let levels = SlipFeeLevels::decode(&mut &storage(&key)?[..]).ok()?;
				Some((*asset_id, levels))
			})
			.collect();
	}

	/// Fills `protocol_fee_consumed` from raw `Parameters::FeeReceiver` storage.
	pub fn fill_protocol_fee_consumed<T: pallet_parameters::Config>(
		&mut self,
		storage: impl Fn(&[u8]) -> Option<Vec<u8>>,
	) {
		let key = pallet_parameters::FeeReceiver::<T>::hashed_key_for(pallet_parameters::FeeStream::OmnipoolProtocol);
		self.protocol_fee_consumed = storage(&key).is_some();
	}

	pub fn get_updated_fee_delta(
		&self,
		asset_in: AssetId,
		delta_hub_in: Balance,
		asset_out: AssetId,
		delta_hub_out: Balance,
	) -> Option<(SignedBalance, SignedBalance)> {
		let d_in = (*self.slip_fee_delta.get(&asset_in).unwrap_or(&SignedBalance::default()))
			.checked_add(SignedBalance::Negative(delta_hub_in))?;

		let d_out = (*self.slip_fee_delta.get(&asset_out).unwrap_or(&SignedBalance::default()))
			.checked_add(SignedBalance::Positive(delta_hub_out))?;

		Some((d_in, d_out))
	}
}

pub struct Simulator<DataProvider>(PhantomData<DataProvider>);

impl<DP: DataProvider> AmmSimulator for Simulator<DP> {
	type Snapshot = OmnipoolSnapshot;

	fn pool_type() -> PoolType<AssetId> {
		PoolType::Omnipool
	}

	fn snapshot() -> Self::Snapshot {
		let protocol_account = DP::protocol_account();

		let mut assets: BTreeMap<u32, AssetReserveState<Balance>> = BTreeMap::new();
		let mut fees: BTreeMap<u32, (Permill, Permill)> = BTreeMap::new();

		for (asset_id, state) in DP::assets() {
			let reserve = DP::free_balance(asset_id, &protocol_account);
			let (asset_fee, protocol_fee) = DP::fee((asset_id, reserve));

			let reserve_state = (state, reserve).into();
			assets.insert(asset_id, reserve_state);
			fees.insert(asset_id, (asset_fee, protocol_fee));
		}

		OmnipoolSnapshot {
			assets,
			fees,
			hub_asset_id: DP::hub_asset_id(),
			min_trading_limit: DP::min_trading_limit(),
			max_in_ratio: DP::max_in_ratio(),
			max_out_ratio: DP::max_out_ratio(),
			slip_fee: DP::slip_fee(),
			//NOTE: these are per block and solver is always first in the block so they should be empty
			slip_fee_hubreserve_at_block_start: BTreeMap::new(),
			slip_fee_delta: BTreeMap::new(),
			hub_sells_disabled: false,
			slip_fee_levels: DP::slip_fee_levels().collect(),
			base_fees: None,
			protocol_fee_consumed: DP::protocol_fee_consumed(),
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

		if asset_in == snapshot.hub_asset_id {
			if snapshot.hub_sells_disabled {
				return Err(SimulatorError::Other);
			}
			return sell_hub_asset(asset_out, amount_in, min_amount_out, snapshot);
		}
		if asset_out == snapshot.hub_asset_id {
			return Err(SimulatorError::Other);
		}

		let asset_in_state = snapshot.get_asset(asset_in).ok_or(SimulatorError::AssetNotFound)?;
		let asset_out_state = snapshot.get_asset(asset_out).ok_or(SimulatorError::AssetNotFound)?;

		// Check tradability
		if !asset_in_state.tradable.contains(Tradability::SELL) {
			return Err(SimulatorError::Other);
		}
		if !asset_out_state.tradable.contains(Tradability::BUY) {
			return Err(SimulatorError::Other);
		}

		if amount_in
			> asset_in_state
				.reserve
				.checked_div(snapshot.max_in_ratio)
				.ok_or(SimulatorError::MathError)?
		{
			return Err(SimulatorError::TradeTooLarge);
		}

		let fee_of = |asset| {
			snapshot
				.base_fees
				.as_ref()
				.and_then(|base| base.get(&asset).copied())
				.unwrap_or_else(|| snapshot.get_fees(asset))
		};
		let (asset_fee, _) = fee_of(asset_out);
		let (_, protocol_fee) = fee_of(asset_in);
		let withdraw_fee = Permill::from_percent(0); // Not used in trades

		let slip = snapshot.load_trade_slip_fees(
			asset_in,
			asset_in_state.hub_reserve,
			asset_out,
			asset_out_state.hub_reserve,
		);
		let charged_slip = if snapshot.base_fees.is_some() {
			None
		} else {
			slip.as_ref()
		};

		let state_changes = hydra_dx_math::omnipool::calculate_sell_state_changes(
			&asset_in_state.into(),
			&asset_out_state.into(),
			amount_in,
			asset_fee,
			protocol_fee,
			withdraw_fee,
			charged_slip,
		)
		.ok_or(SimulatorError::MathError)?;

		let amount_out = *state_changes.asset_out.delta_reserve;

		if amount_out == Balance::zero() {
			return Err(SimulatorError::InsufficientLiquidity);
		}

		if amount_out < min_amount_out {
			return Err(SimulatorError::LimitNotMet);
		}

		if amount_out
			> asset_out_state
				.reserve
				.checked_div(snapshot.max_out_ratio)
				.ok_or(SimulatorError::MathError)?
		{
			return Err(SimulatorError::TradeTooLarge);
		}

		let new_asset_in_state = asset_in_state
			.delta_update(&state_changes.asset_in)
			.ok_or(SimulatorError::MathError)?;
		let new_asset_out_state = asset_out_state
			.delta_update(&state_changes.asset_out)
			.ok_or(SimulatorError::MathError)?;

		let mut new_snapshot = snapshot
			.clone()
			.with_updated_asset(asset_in, new_asset_in_state)
			.with_updated_asset(asset_out, new_asset_out_state);

		if slip.is_some() {
			let (d_in, d_out) = snapshot
				.get_updated_fee_delta(
					asset_in,
					*state_changes.asset_in.delta_hub_reserve,
					asset_out,
					*state_changes.asset_out.delta_hub_reserve,
				)
				.ok_or(SimulatorError::Other)?;

			new_snapshot = new_snapshot
				.with_q0(asset_in, snapshot.q0(asset_in, asset_in_state.hub_reserve))
				.with_q0(asset_out, snapshot.q0(asset_out, asset_out_state.hub_reserve))
				.with_slip_delta(asset_in, d_in)
				.with_slip_delta(asset_out, d_out);
		}

		Ok((
			new_snapshot.with_protocol_fee(&state_changes.fee),
			TradeResult::new(amount_in, amount_out),
		))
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

		if asset_in == snapshot.hub_asset_id || asset_out == snapshot.hub_asset_id {
			return Err(SimulatorError::Other);
		}

		let asset_in_state = snapshot.get_asset(asset_in).ok_or(SimulatorError::AssetNotFound)?;
		let asset_out_state = snapshot.get_asset(asset_out).ok_or(SimulatorError::AssetNotFound)?;

		if !asset_in_state.tradable.contains(Tradability::SELL) {
			return Err(SimulatorError::Other);
		}
		if !asset_out_state.tradable.contains(Tradability::BUY) {
			return Err(SimulatorError::Other);
		}

		let (asset_fee, _) = snapshot.get_fees(asset_out);
		let (_, protocol_fee) = snapshot.get_fees(asset_in);
		let withdraw_fee = Permill::from_percent(0); // Not used in trades

		let slip = snapshot.load_trade_slip_fees(
			asset_in,
			asset_in_state.hub_reserve,
			asset_out,
			asset_out_state.hub_reserve,
		);

		let state_changes = hydra_dx_math::omnipool::calculate_buy_state_changes(
			&asset_in_state.into(),
			&asset_out_state.into(),
			amount_out,
			asset_fee,
			protocol_fee,
			withdraw_fee,
			slip.as_ref(),
		)
		.ok_or(SimulatorError::MathError)?;

		let amount_in = *state_changes.asset_in.delta_reserve;

		if amount_in > max_amount_in {
			return Err(SimulatorError::LimitNotMet);
		}

		if amount_in < snapshot.min_trading_limit {
			return Err(SimulatorError::TradeTooSmall);
		}

		if amount_in
			> asset_in_state
				.reserve
				.checked_div(snapshot.max_in_ratio)
				.ok_or(SimulatorError::MathError)?
		{
			return Err(SimulatorError::TradeTooLarge);
		}

		if amount_out
			> asset_out_state
				.reserve
				.checked_div(snapshot.max_out_ratio)
				.ok_or(SimulatorError::MathError)?
		{
			return Err(SimulatorError::TradeTooLarge);
		}

		let new_asset_in_state = asset_in_state
			.delta_update(&state_changes.asset_in)
			.ok_or(SimulatorError::MathError)?;
		let new_asset_out_state = asset_out_state
			.delta_update(&state_changes.asset_out)
			.ok_or(SimulatorError::MathError)?;

		let mut new_snapshot = snapshot
			.clone()
			.with_updated_asset(asset_in, new_asset_in_state)
			.with_updated_asset(asset_out, new_asset_out_state);

		if slip.is_some() {
			let (d_in, d_out) = snapshot
				.get_updated_fee_delta(
					asset_in,
					*state_changes.asset_in.delta_hub_reserve,
					asset_out,
					*state_changes.asset_out.delta_hub_reserve,
				)
				.ok_or(SimulatorError::Other)?;

			new_snapshot = new_snapshot
				.with_q0(asset_in, snapshot.q0(asset_in, asset_in_state.hub_reserve))
				.with_q0(asset_out, snapshot.q0(asset_out, asset_out_state.hub_reserve))
				.with_slip_delta(asset_in, d_in)
				.with_slip_delta(asset_out, d_out);
		}

		Ok((
			new_snapshot.with_protocol_fee(&state_changes.fee),
			TradeResult::new(amount_in, amount_out),
		))
	}

	fn get_spot_price(
		asset_in: AssetId,
		asset_out: AssetId,
		snapshot: &Self::Snapshot,
	) -> Result<Ratio, SimulatorError> {
		if asset_in == snapshot.hub_asset_id {
			// Price of hub asset in terms of asset_out
			// hub_price = reserve_out / hub_reserve_out
			let state_out = snapshot.get_asset(asset_out).ok_or(SimulatorError::AssetNotFound)?;
			Ok(Ratio::new(state_out.reserve, state_out.hub_reserve))
		} else if asset_out == snapshot.hub_asset_id {
			// Price of asset_in in terms of hub asset
			// price = hub_reserve_in / reserve_in
			let state_in = snapshot.get_asset(asset_in).ok_or(SimulatorError::AssetNotFound)?;
			Ok(Ratio::new(state_in.hub_reserve, state_in.reserve))
		} else {
			// Cross-rate: price of asset_in in terms of asset_out
			// price = (hub_reserve_in / reserve_in) / (hub_reserve_out / reserve_out)
			//       = (hub_reserve_in * reserve_out) / (reserve_in * hub_reserve_out)
			let state_in = snapshot.get_asset(asset_in).ok_or(SimulatorError::AssetNotFound)?;
			let state_out = snapshot.get_asset(asset_out).ok_or(SimulatorError::AssetNotFound)?;

			let n = U256::from(state_in.hub_reserve) * U256::from(state_out.reserve);
			let d = U256::from(state_in.reserve) * U256::from(state_out.hub_reserve);

			let (n, d) = round_to_rational((n, d), Rounding::Nearest);
			Ok(Ratio::new(n, d))
		}
	}

	fn can_trade(asset_in: AssetId, asset_out: AssetId, snapshot: &Self::Snapshot) -> Option<PoolType<u32>> {
		// The hub asset can be sold, not bought.
		if asset_out == snapshot.hub_asset_id || (asset_in == snapshot.hub_asset_id && snapshot.hub_sells_disabled) {
			return None;
		}

		let has_in = asset_in == snapshot.hub_asset_id || snapshot.assets.contains_key(&asset_in);
		let has_out = snapshot.assets.contains_key(&asset_out);

		if has_in && has_out {
			Some(PoolType::Omnipool)
		} else {
			None
		}
	}

	fn pool_edges(snapshot: &Self::Snapshot) -> sp_std::vec::Vec<PoolEdge<AssetId>> {
		let mut assets: sp_std::vec::Vec<AssetId> = snapshot.assets.keys().copied().collect();
		if assets.is_empty() {
			return sp_std::vec::Vec::new();
		}
		// A route uses a pool once, so the hub asset can only start or end one;
		// a route ending in it fails `simulate_sell`. Without the edge no route can
		// sell it, including one that reaches it through another pool first.
		if !snapshot.hub_sells_disabled {
			assets.push(snapshot.hub_asset_id);
		}
		sp_std::vec![PoolEdge {
			pool_type: PoolType::Omnipool,
			assets,
		}]
	}
}

/// `pallet_omnipool::sell_hub_asset`. Unlike other sells it charges no protocol fee:
/// the slip fee stays in `asset_out`'s hub reserve and HDX's is untouched.
fn sell_hub_asset(
	asset_out: AssetId,
	amount_in: Balance,
	min_amount_out: Balance,
	snapshot: &OmnipoolSnapshot,
) -> Result<(OmnipoolSnapshot, TradeResult), SimulatorError> {
	let asset_out_state = snapshot.get_asset(asset_out).ok_or(SimulatorError::AssetNotFound)?;

	if !asset_out_state.tradable.contains(Tradability::BUY) {
		return Err(SimulatorError::Other);
	}

	if amount_in
		> asset_out_state
			.hub_reserve
			.checked_div(snapshot.max_in_ratio)
			.ok_or(SimulatorError::MathError)?
	{
		return Err(SimulatorError::TradeTooLarge);
	}

	let (asset_fee, _) = snapshot.get_fees(asset_out);
	let slip = snapshot.load_hub_trade_slip_fees(asset_out, asset_out_state.hub_reserve);

	let state_changes = hydra_dx_math::omnipool::calculate_sell_hub_state_changes(
		&asset_out_state.into(),
		amount_in,
		asset_fee,
		slip.as_ref(),
	)
	.ok_or(SimulatorError::MathError)?;

	let amount_out = *state_changes.asset.delta_reserve;

	if amount_out == Balance::zero() {
		return Err(SimulatorError::InsufficientLiquidity);
	}

	if amount_out < min_amount_out {
		return Err(SimulatorError::LimitNotMet);
	}

	if amount_out
		> asset_out_state
			.reserve
			.checked_div(snapshot.max_out_ratio)
			.ok_or(SimulatorError::MathError)?
	{
		return Err(SimulatorError::TradeTooLarge);
	}

	let new_asset_out_state = asset_out_state
		.delta_update(&state_changes.asset)
		.ok_or(SimulatorError::MathError)?;

	let mut new_snapshot = snapshot.clone().with_updated_asset(asset_out, new_asset_out_state);

	if let Some(s_fees) = slip {
		let delta = s_fees
			.asset_delta
			.checked_add(SignedBalance::Positive(*state_changes.asset.delta_hub_reserve))
			.ok_or(SimulatorError::Other)?;

		new_snapshot = new_snapshot
			.with_q0(asset_out, snapshot.q0(asset_out, asset_out_state.hub_reserve))
			.with_slip_delta(asset_out, delta);
	}

	Ok((new_snapshot, TradeResult::new(amount_in, amount_out)))
}
