use crate::omnipool::types::{
	AssetReserveState, BalanceUpdate, HubTradeSlipFees, Position, SignedBalance, TradeFee, TradeSlipFees,
};
use crate::omnipool::{
	calculate_add_liquidity_state_changes, calculate_buy_for_hub_asset_state_changes, calculate_buy_state_changes,
	calculate_cap_difference, calculate_fee_amount_for_buy, calculate_remove_liquidity_state_changes,
	calculate_sell_hub_state_changes, calculate_sell_state_changes, calculate_slip_fee_amount,
	calculate_tvl_cap_difference, calculate_withdrawal_fee, verify_asset_cap,
};
use crate::types::Balance;
use num_traits::{One, Zero};
use sp_arithmetic::{FixedU128, Permill};
use std::str::FromStr;

const UNIT: Balance = 1_000_000_000_000;

#[test]
fn calculate_sell_should_work_when_correct_input_provided() {
	let asset_in_state = AssetReserveState {
		reserve: 10 * UNIT,
		hub_reserve: 20 * UNIT,
		shares: 10 * UNIT,
		protocol_shares: 0u128,
	};
	let asset_out_state = AssetReserveState {
		reserve: 5 * UNIT,
		hub_reserve: 5 * UNIT,
		shares: 20 * UNIT,
		protocol_shares: 0u128,
	};

	let amount_to_sell = 4 * UNIT;
	let asset_fee = Permill::from_percent(0);
	let protocol_fee = Permill::from_percent(0);
	let burn_fee = Permill::from_percent(0);

	let state_changes = calculate_sell_state_changes(
		&asset_in_state,
		&asset_out_state,
		amount_to_sell,
		asset_fee,
		protocol_fee,
		burn_fee,
		None,
	);

	assert!(state_changes.is_some());

	let state_changes = state_changes.unwrap();

	assert_eq!(
		state_changes.asset_in.delta_reserve,
		BalanceUpdate::Increase(4000000000000u128)
	);
	assert_eq!(
		state_changes.asset_in.total_delta_hub_reserve(),
		BalanceUpdate::Decrease(5714285714285u128)
	);

	assert_eq!(
		state_changes.asset_out.delta_reserve,
		BalanceUpdate::Decrease(2666666666666u128)
	);
	assert_eq!(
		state_changes.asset_out.total_delta_hub_reserve(),
		BalanceUpdate::Increase(5714285714285u128)
	);
	assert_eq!(state_changes.fee, TradeFee::default());
}

#[test]
fn calculate_sell_should_return_correct_when_protocol_fee_is_zero() {
	let asset_in_state = AssetReserveState {
		reserve: 10 * UNIT,
		hub_reserve: 20 * UNIT,
		shares: 10 * UNIT,
		protocol_shares: 0u128,
	};
	let asset_out_state = AssetReserveState {
		reserve: 5 * UNIT,
		hub_reserve: 5 * UNIT,
		shares: 20 * UNIT,
		protocol_shares: 0u128,
	};

	let amount_to_sell = 4 * UNIT;
	let asset_fee = Permill::from_percent(1);
	let protocol_fee = Permill::from_percent(0);
	let burn_fee = Permill::from_percent(0);

	let state_changes = calculate_sell_state_changes(
		&asset_in_state,
		&asset_out_state,
		amount_to_sell,
		asset_fee,
		protocol_fee,
		burn_fee,
		None,
	);

	assert!(state_changes.is_some());

	let state_changes = state_changes.unwrap();
	assert_eq!(
		state_changes.asset_out.delta_reserve,
		BalanceUpdate::Decrease(2666666666666u128 - state_changes.fee.asset_fee)
	);
	assert_eq!(
		state_changes.fee,
		TradeFee {
			asset_fee: 26666666667,
			protocol_fee: 0,
			burned_protocol_fee: 0,
		}
	);
}

#[test]
fn calculate_sell_should_return_correct_when_protocol_fee_is_not_zero() {
	let asset_in_state = AssetReserveState {
		reserve: 10 * UNIT,
		hub_reserve: 20 * UNIT,
		shares: 10 * UNIT,
		protocol_shares: 0u128,
	};
	let asset_out_state = AssetReserveState {
		reserve: 5 * UNIT,
		hub_reserve: 5 * UNIT,
		shares: 20 * UNIT,
		protocol_shares: 0u128,
	};

	let amount_to_sell = 4 * UNIT;
	let asset_fee = Permill::from_percent(1);
	let protocol_fee = Permill::from_percent(1);
	let burn_fee = Permill::from_percent(0);

	let state_changes = calculate_sell_state_changes(
		&asset_in_state,
		&asset_out_state,
		amount_to_sell,
		asset_fee,
		protocol_fee,
		burn_fee,
		None,
	);

	assert!(state_changes.is_some());
	let state_changes = state_changes.unwrap();
	assert_eq!(
		state_changes.fee,
		TradeFee {
			asset_fee: 26541554960,
			protocol_fee: 57142857142,
			burned_protocol_fee: 0,
		}
	);
}

#[test]
fn calculate_sell_with_fees_should_work_when_correct_input_provided() {
	let asset_in_state = AssetReserveState {
		reserve: 10 * UNIT,
		hub_reserve: 20 * UNIT,
		shares: 10 * UNIT,
		protocol_shares: 0u128,
	};
	let asset_out_state = AssetReserveState {
		reserve: 5 * UNIT,
		hub_reserve: 5 * UNIT,
		shares: 20 * UNIT,
		protocol_shares: 0u128,
	};

	let amount_to_sell = 4 * UNIT;
	let asset_fee = Permill::from_percent(1);
	let protocol_fee = Permill::from_percent(1);
	let burn_fee = Permill::from_percent(0);

	let state_changes = calculate_sell_state_changes(
		&asset_in_state,
		&asset_out_state,
		amount_to_sell,
		asset_fee,
		protocol_fee,
		burn_fee,
		None,
	);

	assert!(state_changes.is_some());

	let state_changes = state_changes.unwrap();

	assert_eq!(
		state_changes.asset_in.delta_reserve,
		BalanceUpdate::Increase(4000000000000u128)
	);
	assert_eq!(
		state_changes.asset_in.total_delta_hub_reserve(),
		BalanceUpdate::Decrease(5714285714285u128)
	);

	assert_eq!(
		state_changes.asset_out.delta_reserve,
		BalanceUpdate::Decrease(2627613941018u128)
	);
	assert_eq!(
		state_changes.asset_out.total_delta_hub_reserve(),
		BalanceUpdate::Increase(5777720816326)
	);
	assert_eq!(state_changes.fee.protocol_fee, 57142857142);

	// Verify if fee + delta amount == delta with fee
	let f = 57142857142u128 + 5657142857143u128;
	let no_fees_amount: Balance = *state_changes.asset_in.total_delta_hub_reserve();
	assert_eq!(f, no_fees_amount);
}

#[test]
fn calculate_sell_with_fees_should_burn_halt_of_protocol_fee_amount_when_burn_fee_is_set() {
	let asset_in_state = AssetReserveState {
		reserve: 10 * UNIT,
		hub_reserve: 20 * UNIT,
		shares: 10 * UNIT,
		protocol_shares: 0u128,
	};
	let asset_out_state = AssetReserveState {
		reserve: 5 * UNIT,
		hub_reserve: 5 * UNIT,
		shares: 20 * UNIT,
		protocol_shares: 0u128,
	};

	let amount_to_sell = 4 * UNIT;
	let asset_fee = Permill::from_percent(1);
	let protocol_fee = Permill::from_percent(1);
	let burn_fee = Permill::from_percent(50);

	let state_changes = calculate_sell_state_changes(
		&asset_in_state,
		&asset_out_state,
		amount_to_sell,
		asset_fee,
		protocol_fee,
		burn_fee,
		None,
	);

	assert!(state_changes.is_some());

	let state_changes = state_changes.unwrap();

	assert_eq!(
		state_changes.asset_in.delta_reserve,
		BalanceUpdate::Increase(4000000000000u128)
	);
	assert_eq!(
		state_changes.asset_in.total_delta_hub_reserve(),
		BalanceUpdate::Decrease(5714285714285u128)
	);

	assert_eq!(
		state_changes.asset_out.delta_reserve,
		BalanceUpdate::Decrease(2627613941018u128)
	);
	assert_eq!(
		state_changes.asset_out.total_delta_hub_reserve(),
		BalanceUpdate::Increase(5777720816326)
	);
	let zero_fee_amount = 57142857142u128;
	let burn_amount = burn_fee.mul_floor(zero_fee_amount);
	assert_eq!(state_changes.fee.burned_protocol_fee, burn_amount);

	// Verify if fee + delta amount == delta with fee
	let f = 57142857142u128 + 5657142857143u128;
	let no_fees_amount: Balance = *state_changes.asset_in.total_delta_hub_reserve();
	assert_eq!(f, no_fees_amount);
}

#[test]
fn calculate_sell_hub_asset_should_work_when_correct_input_provided() {
	let asset_state = AssetReserveState {
		reserve: 10 * UNIT,
		hub_reserve: 20 * UNIT,
		shares: 10 * UNIT,
		protocol_shares: 0u128,
	};

	let amount_to_sell = 4 * UNIT;
	let asset_fee = Permill::from_percent(0);
	let state_changes = calculate_sell_hub_state_changes(&asset_state, amount_to_sell, asset_fee, None);

	assert!(state_changes.is_some());

	let state_changes = state_changes.unwrap();

	assert_eq!(
		state_changes.asset.delta_reserve,
		BalanceUpdate::Decrease(1666666666666u128)
	);
	assert_eq!(
		state_changes.asset.total_delta_hub_reserve(),
		BalanceUpdate::Increase(amount_to_sell)
	);

	assert_eq!(state_changes.fee, TradeFee::default());
}

#[test]
fn calculate_sell_hub_asset_with_fee_should_work_when_correct_input_provided() {
	let asset_state = AssetReserveState {
		reserve: 10 * UNIT,
		hub_reserve: 20 * UNIT,
		shares: 10 * UNIT,
		protocol_shares: 0u128,
	};

	let amount_to_sell = 4 * UNIT;
	let asset_fee = Permill::from_percent(1);
	let state_changes = calculate_sell_hub_state_changes(&asset_state, amount_to_sell, asset_fee, None);

	assert!(state_changes.is_some());

	let state_changes = state_changes.unwrap();

	assert_eq!(
		state_changes.asset.delta_reserve,
		BalanceUpdate::Decrease(1649999999999u128)
	);

	let minted_amount = 48000000000u128;

	assert_eq!(
		state_changes.asset.total_delta_hub_reserve(),
		BalanceUpdate::Increase(amount_to_sell + minted_amount)
	);

	assert_eq!(
		state_changes.fee,
		TradeFee {
			asset_fee: 16666666667,
			protocol_fee: 0,
			burned_protocol_fee: 0,
		}
	);
}

#[test]
fn calculate_buy_should_work_when_correct_input_provided() {
	let asset_in_state = AssetReserveState {
		reserve: 10 * UNIT,
		hub_reserve: 20 * UNIT,
		shares: 10 * UNIT,
		protocol_shares: 0u128,
	};
	let asset_out_state = AssetReserveState {
		reserve: 5 * UNIT,
		hub_reserve: 5 * UNIT,
		shares: 20 * UNIT,
		protocol_shares: 0u128,
	};

	let amount_to_buy = UNIT;
	let asset_fee = Permill::from_percent(0);
	let protocol_fee = Permill::from_percent(0);
	let burn_fee = Permill::from_percent(0);

	let state_changes = calculate_buy_state_changes(
		&asset_in_state,
		&asset_out_state,
		amount_to_buy,
		asset_fee,
		protocol_fee,
		burn_fee,
		None,
	);

	assert!(state_changes.is_some());

	let state_changes = state_changes.unwrap();

	assert_eq!(
		state_changes.asset_in.delta_reserve,
		BalanceUpdate::Increase(666666666668u128)
	);
	assert_eq!(
		state_changes.asset_in.total_delta_hub_reserve(),
		BalanceUpdate::Decrease(1250000000001u128)
	);

	assert_eq!(
		state_changes.asset_out.delta_reserve,
		BalanceUpdate::Decrease(amount_to_buy)
	);
	assert_eq!(
		state_changes.asset_out.total_delta_hub_reserve(),
		BalanceUpdate::Increase(1250000000001u128)
	);
	assert_eq!(state_changes.fee, TradeFee::default());
}

#[test]
fn calculate_buy_should_return_correct_fee_when_protocol_fee_is_zero() {
	let asset_in_state = AssetReserveState {
		reserve: 10 * UNIT,
		hub_reserve: 20 * UNIT,
		shares: 10 * UNIT,
		protocol_shares: 0u128,
	};
	let asset_out_state = AssetReserveState {
		reserve: 5 * UNIT,
		hub_reserve: 5 * UNIT,
		shares: 20 * UNIT,
		protocol_shares: 0u128,
	};

	let amount_to_buy = UNIT;
	let asset_fee = Permill::from_percent(1);
	let protocol_fee = Permill::from_percent(0);
	let burn_fee = Permill::from_percent(0);

	let state_changes = calculate_buy_state_changes(
		&asset_in_state,
		&asset_out_state,
		amount_to_buy,
		asset_fee,
		protocol_fee,
		burn_fee,
		None,
	);

	assert!(state_changes.is_some());

	let state_changes = state_changes.unwrap();

	assert_eq!(
		state_changes.asset_in.delta_reserve,
		BalanceUpdate::Increase(675675675677)
	);

	assert_eq!(
		state_changes.fee,
		TradeFee {
			asset_fee: 10101010102,
			protocol_fee: 0,
			burned_protocol_fee: 0,
		}
	)
}

#[test]
fn calculate_buy_should_return_correct_fee_when_protocol_fee_is_non_zero() {
	let asset_in_state = AssetReserveState {
		reserve: 10 * UNIT,
		hub_reserve: 20 * UNIT,
		shares: 10 * UNIT,
		protocol_shares: 0u128,
	};
	let asset_out_state = AssetReserveState {
		reserve: 5 * UNIT,
		hub_reserve: 5 * UNIT,
		shares: 20 * UNIT,
		protocol_shares: 0u128,
	};

	let amount_to_buy = UNIT;
	let asset_fee = Permill::from_percent(1);
	let protocol_fee = Permill::from_percent(1);
	let burn_fee = Permill::from_percent(0);

	let state_changes = calculate_buy_state_changes(
		&asset_in_state,
		&asset_out_state,
		amount_to_buy,
		asset_fee,
		protocol_fee,
		burn_fee,
		None,
	);

	assert!(state_changes.is_some());

	let state_changes = state_changes.unwrap();

	assert_eq!(
		state_changes.asset_in.delta_reserve,
		BalanceUpdate::Increase(682966807814)
	);

	assert_eq!(
		state_changes.fee,
		TradeFee {
			asset_fee: 10101010102,
			protocol_fee: 12786088735,
			burned_protocol_fee: 0,
		}
	)
}

#[test]
fn calculate_buy_with_fees_should_work_when_correct_input_provided() {
	let asset_in_state = AssetReserveState {
		reserve: 10 * UNIT,
		hub_reserve: 20 * UNIT,
		shares: 10 * UNIT,
		protocol_shares: 0u128,
	};
	let asset_out_state = AssetReserveState {
		reserve: 5 * UNIT,
		hub_reserve: 5 * UNIT,
		shares: 20 * UNIT,
		protocol_shares: 0u128,
	};

	let amount_to_buy = UNIT;
	let asset_fee = Permill::from_percent(1);
	let protocol_fee = Permill::from_percent(1);
	let burn_fee = Permill::from_percent(0);

	let state_changes = calculate_buy_state_changes(
		&asset_in_state,
		&asset_out_state,
		amount_to_buy,
		asset_fee,
		protocol_fee,
		burn_fee,
		None,
	);

	assert!(state_changes.is_some());

	let state_changes = state_changes.unwrap();

	assert_eq!(
		state_changes.asset_in.delta_reserve,
		BalanceUpdate::Increase(682966807814u128)
	);
	assert_eq!(
		state_changes.asset_in.total_delta_hub_reserve(),
		BalanceUpdate::Decrease(1278608873546)
	);

	assert_eq!(
		state_changes.asset_out.delta_reserve,
		BalanceUpdate::Decrease(amount_to_buy)
	);
	assert_eq!(
		state_changes.asset_out.total_delta_hub_reserve(),
		BalanceUpdate::Increase(1281685627304)
	);
	assert_eq!(state_changes.fee.protocol_fee, 12786088735);

	// Verify if fee + delta amount == delta with fee
	let f = 1265822784811u128 + 12786088735u128;
	let no_fees_amount: Balance = *state_changes.asset_in.total_delta_hub_reserve();
	assert_eq!(f, no_fees_amount);
}

#[test]
fn calculate_buy_with_fees_should_burn_half_of_protocol_fee_when_burn_fee_set_to_50_percent() {
	let asset_in_state = AssetReserveState {
		reserve: 10 * UNIT,
		hub_reserve: 20 * UNIT,
		shares: 10 * UNIT,
		protocol_shares: 0u128,
	};
	let asset_out_state = AssetReserveState {
		reserve: 5 * UNIT,
		hub_reserve: 5 * UNIT,
		shares: 20 * UNIT,
		protocol_shares: 0u128,
	};

	let amount_to_buy = UNIT;
	let asset_fee = Permill::from_percent(1);
	let protocol_fee = Permill::from_percent(1);
	let burn_fee = Permill::from_percent(50);

	let state_changes = calculate_buy_state_changes(
		&asset_in_state,
		&asset_out_state,
		amount_to_buy,
		asset_fee,
		protocol_fee,
		burn_fee,
		None,
	);

	assert!(state_changes.is_some());

	let state_changes = state_changes.unwrap();

	assert_eq!(
		state_changes.asset_in.delta_reserve,
		BalanceUpdate::Increase(682966807814u128)
	);
	assert_eq!(
		state_changes.asset_in.total_delta_hub_reserve(),
		BalanceUpdate::Decrease(1278608873546)
	);

	assert_eq!(
		state_changes.asset_out.delta_reserve,
		BalanceUpdate::Decrease(amount_to_buy)
	);
	assert_eq!(
		state_changes.asset_out.total_delta_hub_reserve(),
		BalanceUpdate::Increase(1281685627304)
	);
	let zero_burn_fee_amount = 12786088735u128;
	assert_eq!(
		state_changes.fee.burned_protocol_fee,
		burn_fee.mul_floor(zero_burn_fee_amount)
	);

	// Verify if fee + delta amount == delta with fee
	let f = 1265822784811u128 + 12786088735u128;
	let no_fees_amount: Balance = *state_changes.asset_in.total_delta_hub_reserve();
	assert_eq!(f, no_fees_amount);
}

#[test]
fn calculate_buy_for_hub_asset_should_work_when_correct_input_provided() {
	let asset_state = AssetReserveState {
		reserve: 10 * UNIT,
		hub_reserve: 20 * UNIT,
		shares: 10 * UNIT,
		protocol_shares: 0u128,
	};

	let amount_to_buy = 2 * UNIT;
	let asset_fee = Permill::from_percent(0);
	let state_changes = calculate_buy_for_hub_asset_state_changes(&asset_state, amount_to_buy, asset_fee, None);

	assert!(state_changes.is_some());

	let state_changes = state_changes.unwrap();

	assert_eq!(
		state_changes.asset.delta_reserve,
		BalanceUpdate::Decrease(amount_to_buy)
	);
	assert_eq!(
		state_changes.asset.total_delta_hub_reserve(),
		BalanceUpdate::Increase(5000000000001u128)
	);

	assert_eq!(state_changes.fee, TradeFee::default());
}

#[test]
fn calculate_buy_for_hub_asset_with_fee_should_work_when_correct_input_provided() {
	let asset_state = AssetReserveState {
		reserve: 10 * UNIT,
		hub_reserve: 20 * UNIT,
		shares: 10 * UNIT,
		protocol_shares: 0u128,
	};

	let amount_to_buy = 2 * UNIT;
	let asset_fee = Permill::from_percent(1);
	let state_changes = calculate_buy_for_hub_asset_state_changes(&asset_state, amount_to_buy, asset_fee, None);

	assert!(state_changes.is_some());

	let state_changes = state_changes.unwrap();

	assert_eq!(
		state_changes.asset.delta_reserve,
		BalanceUpdate::Decrease(amount_to_buy)
	);
	assert_eq!(
		state_changes.asset.total_delta_hub_reserve(),
		BalanceUpdate::Increase(5126742509213)
	);

	assert_eq!(
		state_changes.fee,
		TradeFee {
			asset_fee: 20_202_020_203,
			protocol_fee: 0,
			burned_protocol_fee: 0,
		}
	);
}

#[test]
fn calculate_add_liquidity_should_work_when_correct_input_provided() {
	let asset_state = AssetReserveState {
		reserve: 10 * UNIT,
		hub_reserve: 20 * UNIT,
		shares: 10 * UNIT,
		protocol_shares: 0u128,
	};
	let amount_to_add = 2 * UNIT;
	let state_changes = calculate_add_liquidity_state_changes(&asset_state, amount_to_add);

	assert!(state_changes.is_some());

	let state_changes = state_changes.unwrap();

	assert_eq!(
		state_changes.asset.delta_reserve,
		BalanceUpdate::Increase(amount_to_add)
	);
	assert_eq!(
		state_changes.asset.total_delta_hub_reserve(),
		BalanceUpdate::Increase(4000000000000u128)
	);
	assert_eq!(state_changes.asset.delta_shares, BalanceUpdate::Increase(amount_to_add));

	assert_eq!(state_changes.delta_position_reserve, BalanceUpdate::Increase(0u128),);

	assert_eq!(state_changes.delta_position_shares, BalanceUpdate::Increase(0u128));

	assert_eq!(state_changes.lp_hub_amount, 0u128);
}

#[test]
fn calculate_remove_liquidity_should_work_when_correct_input_provided() {
	let asset_state = AssetReserveState {
		reserve: 10 * UNIT,
		hub_reserve: 20 * UNIT,
		shares: 10 * UNIT,
		protocol_shares: 0u128,
	};
	let amount_to_remove = 2 * UNIT;
	let position = Position {
		amount: 3 * UNIT,
		shares: 3 * UNIT,
		price: (FixedU128::from_float(0.23).into_inner(), 1_000_000_000_000_000_000),
	};

	let state_changes =
		calculate_remove_liquidity_state_changes(&asset_state, amount_to_remove, &position, FixedU128::zero());

	assert!(state_changes.is_some());

	let state_changes = state_changes.unwrap();

	assert_eq!(
		state_changes.asset.delta_reserve,
		BalanceUpdate::Decrease(amount_to_remove)
	);
	assert_eq!(
		state_changes.asset.total_delta_hub_reserve(),
		BalanceUpdate::Decrease(4000000000000u128)
	);
	assert_eq!(
		state_changes.asset.delta_shares,
		BalanceUpdate::Decrease(amount_to_remove)
	);
	assert_eq!(
		state_changes.asset.delta_protocol_shares,
		BalanceUpdate::Increase(0u128)
	);

	assert_eq!(
		state_changes.delta_position_reserve,
		BalanceUpdate::Decrease(2000000000000u128)
	);

	assert_eq!(
		state_changes.delta_position_shares,
		BalanceUpdate::Decrease(amount_to_remove)
	);

	assert_eq!(state_changes.lp_hub_amount, 3174887892376u128);
}

#[test]
fn calculate_remove_liquidity_should_work_when_current_price_is_smaller_than_position_price() {
	let asset_state = AssetReserveState {
		reserve: 10 * UNIT,
		hub_reserve: 20 * UNIT,
		shares: 10 * UNIT,
		protocol_shares: 0u128,
	};
	let amount_to_remove = 2 * UNIT;
	let position = Position {
		amount: 3 * UNIT,
		shares: 3 * UNIT,
		price: (FixedU128::from_float(2.23).into_inner(), 1_000_000_000_000_000_000),
	};

	let state_changes =
		calculate_remove_liquidity_state_changes(&asset_state, amount_to_remove, &position, FixedU128::zero());

	assert!(state_changes.is_some());

	let state_changes = state_changes.unwrap();

	assert_eq!(
		state_changes.asset.delta_reserve,
		BalanceUpdate::Decrease(1891252955082u128)
	);
	assert_eq!(
		state_changes.asset.total_delta_hub_reserve(),
		BalanceUpdate::Decrease(3782505910164u128)
	);
	assert_eq!(
		state_changes.asset.delta_shares,
		BalanceUpdate::Decrease(1891252955082u128)
	);
	assert_eq!(
		state_changes.asset.delta_protocol_shares,
		BalanceUpdate::Increase(108747044918u128)
	);
	assert_eq!(
		state_changes.delta_position_reserve,
		BalanceUpdate::Decrease(2000000000000u128)
	);
	assert_eq!(
		state_changes.delta_position_shares,
		BalanceUpdate::Decrease(amount_to_remove)
	);
	assert_eq!(state_changes.lp_hub_amount, 0u128);
}

#[test]
fn calculate_cap_diff_should_work_correctly() {
	let asset_state = AssetReserveState {
		hub_reserve: 80,
		reserve: 160,
		shares: 10 * UNIT,
		protocol_shares: 0u128,
	};
	let asset_state_2 = AssetReserveState {
		hub_reserve: 20,
		reserve: 100,
		shares: 10 * UNIT,
		protocol_shares: 0u128,
	};

	let result = calculate_cap_difference(&asset_state, 800_000_000_000_000_000, 100);
	assert_eq!(result, Some(0));
	let result = calculate_cap_difference(&asset_state_2, 300_000_000_000_000_000, 100);
	assert_eq!(result, Some(33));

	let asset_state_2 = AssetReserveState {
		hub_reserve: 2218128255986034,
		reserve: 52301491602723449004308,
		shares: 10 * UNIT,
		protocol_shares: 0u128,
	};

	let result = calculate_cap_difference(&asset_state_2, 1_000_000_000_000_000_000, 5651225591124720);
	assert_eq!(result, Some(31772950583866634024008));

	let asset_state_2 = AssetReserveState {
		hub_reserve: 1584818376248207,
		reserve: 675534123147791411,
		shares: 10 * UNIT,
		protocol_shares: 0u128,
	};

	let result = calculate_cap_difference(&asset_state_2, 100_000_000_000_000_000, 5651225591124720);
	assert_eq!(result, Some(0));
}

#[test]
fn verify_cap_diff_should_work_correctly() {
	let asset_state = AssetReserveState {
		hub_reserve: 80,
		reserve: 20 * UNIT,
		shares: 10 * UNIT,
		protocol_shares: 0u128,
	};

	let result = verify_asset_cap(&asset_state, 800_000_000_000_000_000, 20, 100);
	assert_eq!(result, Some(false));

	let asset_state = AssetReserveState {
		hub_reserve: 60,
		reserve: 20 * UNIT,
		shares: 10 * UNIT,
		protocol_shares: 0u128,
	};

	let result = verify_asset_cap(&asset_state, 800_000_000_000_000_000, 20, 100);
	assert_eq!(result, Some(true));

	let asset_state = AssetReserveState {
		hub_reserve: 100,
		reserve: 20 * UNIT,
		shares: 10 * UNIT,
		protocol_shares: 0u128,
	};

	let result = verify_asset_cap(&asset_state, 1_000_000_000_000_000_000, 20, 100);
	assert_eq!(result, Some(true));
}

#[test]
fn calculate_tvl_cap_diff_should_work_correctly() {
	let asset_state = AssetReserveState {
		hub_reserve: 3306347306384663,
		reserve: 67829448624524361905510,
		..Default::default()
	};

	let stable_asset = AssetReserveState {
		hub_reserve: 3306347306384663,
		reserve: 67829448624524361905510,
		..Default::default()
	};

	let tvl_cap: Balance = 222_222_000_000_000_000_000_000;
	let total_hub_resrerve = 11413797633709387;

	let result = calculate_tvl_cap_difference(&asset_state, &stable_asset, tvl_cap, total_hub_resrerve);
	assert_eq!(result, Some(0));
}

#[test]
fn calculate_remove_liquidity_should_apply_correct_fee() {
	let asset_state = AssetReserveState {
		reserve: 10 * UNIT,
		hub_reserve: 20 * UNIT,
		shares: 10 * UNIT,
		protocol_shares: 0u128,
	};
	let amount_to_remove = 2 * UNIT;
	let position = Position {
		amount: 3 * UNIT,
		shares: 3 * UNIT,
		price: (FixedU128::from_float(2.23).into_inner(), 1_000_000_000_000_000_000),
	};

	let state_changes = calculate_remove_liquidity_state_changes(
		&asset_state,
		amount_to_remove,
		&position,
		FixedU128::from_float(0.01),
	);

	assert!(state_changes.is_some());

	let state_changes = state_changes.unwrap();

	assert_eq!(
		state_changes.asset.delta_reserve,
		BalanceUpdate::Decrease(1872340425531u128)
	);
	assert_eq!(
		state_changes.asset.total_delta_hub_reserve(),
		BalanceUpdate::Decrease(3744680851062)
	);
	assert_eq!(
		state_changes.asset.delta_shares,
		BalanceUpdate::Decrease(1891252955082u128)
	);
	assert_eq!(
		state_changes.asset.delta_protocol_shares,
		BalanceUpdate::Increase(108747044918u128)
	);
	assert_eq!(
		state_changes.delta_position_reserve,
		BalanceUpdate::Decrease(2000000000000u128)
	);
	assert_eq!(
		state_changes.delta_position_shares,
		BalanceUpdate::Decrease(amount_to_remove)
	);
	assert_eq!(state_changes.lp_hub_amount, 0u128);
}

#[test]
fn calculate_remove_liquidity_should_apply_fee_to_hub_amount() {
	let asset_state = AssetReserveState {
		reserve: 10 * UNIT,
		hub_reserve: 20 * UNIT,
		shares: 10 * UNIT,
		protocol_shares: 0u128,
	};
	let amount_to_remove = 2 * UNIT;
	let position = Position {
		amount: 3 * UNIT,
		shares: 3 * UNIT,
		price: (FixedU128::from_float(0.23).into_inner(), 1_000_000_000_000_000_000),
	};

	let state_changes = calculate_remove_liquidity_state_changes(
		&asset_state,
		amount_to_remove,
		&position,
		FixedU128::from_float(0.01),
	);

	assert!(state_changes.is_some());

	let state_changes = state_changes.unwrap();

	assert_eq!(state_changes.lp_hub_amount, 3143139013452u128);
}

#[test]
fn calculate_withdrawal_fee_should_work_correctly() {
	// Test case 1: Oracle price <= spot price, min fee = 0.001%
	let spot_price = FixedU128::from_str("100000000000000000000").unwrap();
	let oracle_price = FixedU128::from_str("95000000000000000000").unwrap();

	let min_withdrawal_fee = Permill::from_float(0.00001);
	let expected_fee = FixedU128::from_inner(52631578947368421);
	assert_eq!(
		calculate_withdrawal_fee(spot_price, oracle_price, min_withdrawal_fee),
		expected_fee
	);

	// Test case 2: Spot price < oracle price, min fee = 0.1%
	let spot_price = FixedU128::from_str("500000000000000000000").unwrap();
	let oracle_price = FixedU128::from_str("600000000000000000000").unwrap();
	let min_withdrawal_fee = Permill::from_float(0.001);
	let expected_fee = FixedU128::from_inner(166666666666666667);
	assert_eq!(
		calculate_withdrawal_fee(spot_price, oracle_price, min_withdrawal_fee),
		expected_fee
	);

	// Test case 3: Spot price < oracle price, min fee = 17% - should return min fee
	let spot_price = FixedU128::from_str("500000000000000000000").unwrap();
	let oracle_price = FixedU128::from_str("600000000000000000000").unwrap();
	let min_withdrawal_fee = Permill::from_float(0.17);
	assert_eq!(
		calculate_withdrawal_fee(spot_price, oracle_price, min_withdrawal_fee),
		min_withdrawal_fee.into()
	);

	// Test case 4: Oracle price == spot price, min fee = 0.05% - should return min fee
	let spot_price = FixedU128::from_str("200000000000000000000").unwrap();
	let oracle_price = FixedU128::from_str("200000000000000000000").unwrap();
	let min_withdrawal_fee = Permill::from_float(0.05);
	assert_eq!(
		calculate_withdrawal_fee(spot_price, oracle_price, min_withdrawal_fee),
		min_withdrawal_fee.into()
	);

	// Test case 5: Oracle price > spot price, min fee = 1%
	let spot_price = FixedU128::from_str("800000000000000000000").unwrap();
	let oracle_price = FixedU128::from_str("900000000000000000000").unwrap();
	let min_withdrawal_fee = Permill::from_percent(1);
	let expected_fee = FixedU128::from_inner(111111111111111111);
	assert_eq!(
		calculate_withdrawal_fee(spot_price, oracle_price, min_withdrawal_fee),
		expected_fee
	);

	// Test case 6: Oracle price is zero, should return None
	let expected_fee: FixedU128 = Permill::from_percent(1).into();
	assert_eq!(
		calculate_withdrawal_fee(FixedU128::from(100), FixedU128::from(0), Permill::from_percent(1)),
		expected_fee
	);

	// Test case 7: Spot price is zero, should return 100%
	assert_eq!(
		calculate_withdrawal_fee(FixedU128::from(0), FixedU128::from(100), Permill::from_percent(0)),
		FixedU128::one()
	);

	// Test case 8: Both prices are zero, should return None
	let expected_fee: FixedU128 = Permill::from_percent(1).into();
	assert_eq!(
		calculate_withdrawal_fee(FixedU128::from(0), FixedU128::from(0), Permill::from_percent(1)),
		expected_fee
	);
}

#[test]
fn test_fee_amount() {
	assert_eq!(calculate_fee_amount_for_buy(Permill::from_float(0.01), 99), 2);
	assert_eq!(
		calculate_fee_amount_for_buy(Permill::from_percent(10), 50_000_000_000_000),
		5555555555556
	);
	assert_eq!(calculate_fee_amount_for_buy(Permill::from_percent(100), 99), 99);
	assert_eq!(calculate_fee_amount_for_buy(Permill::from_percent(0), 99), 0);
}

#[test]
fn calculate_buy_should_charge_less_when_fee_is_zero() {
	let asset_in_state = AssetReserveState {
		reserve: 10 * UNIT,
		hub_reserve: 20 * UNIT,
		shares: 10 * UNIT,
		protocol_shares: 0u128,
	};
	let asset_out_state = AssetReserveState {
		reserve: 5 * UNIT,
		hub_reserve: 5 * UNIT,
		shares: 20 * UNIT,
		protocol_shares: 0u128,
	};

	let amount_to_buy = UNIT;
	let asset_fee = Permill::from_percent(0);
	let protocol_fee = Permill::from_percent(0);
	let burn_fee = Permill::from_percent(0);

	let state_changes = calculate_buy_state_changes(
		&asset_in_state,
		&asset_out_state,
		amount_to_buy,
		asset_fee,
		protocol_fee,
		burn_fee,
		None,
	);

	assert!(state_changes.is_some());

	let state_changes = state_changes.unwrap();

	assert_eq!(
		state_changes.asset_in.delta_reserve,
		BalanceUpdate::Increase(666_666_666_668)
	);
	assert_eq!(
		state_changes.asset_out.delta_reserve,
		BalanceUpdate::Decrease(amount_to_buy)
	);

	assert_eq!(
		state_changes.fee,
		TradeFee {
			asset_fee: 0,
			protocol_fee: 0,
			burned_protocol_fee: 0,
		}
	);
}

#[test]
fn calculate_buy_should_charge_more_when_fee_is_not_zero() {
	let asset_in_state = AssetReserveState {
		reserve: 10 * UNIT,
		hub_reserve: 20 * UNIT,
		shares: 10 * UNIT,
		protocol_shares: 0u128,
	};
	let asset_out_state = AssetReserveState {
		reserve: 5 * UNIT,
		hub_reserve: 5 * UNIT,
		shares: 20 * UNIT,
		protocol_shares: 0u128,
	};

	let amount_to_buy = UNIT;
	let asset_fee = Permill::from_percent(10);
	let protocol_fee = Permill::from_percent(5);
	let burn_fee = Permill::from_percent(0);

	let state_changes = calculate_buy_state_changes(
		&asset_in_state,
		&asset_out_state,
		amount_to_buy,
		asset_fee,
		protocol_fee,
		burn_fee,
		None,
	);

	assert!(state_changes.is_some());

	let state_changes = state_changes.unwrap();

	assert_eq!(
		state_changes.asset_in.delta_reserve,
		BalanceUpdate::Increase(813_008_130_082) // compared to previous testcase (calculate_buy_should_charge_less_when_fee_is_zero)
	);
	assert_eq!(
		state_changes.asset_out.delta_reserve,
		BalanceUpdate::Decrease(amount_to_buy)
	);

	assert_eq!(
		state_changes.fee,
		TradeFee {
			asset_fee: 111_111_111_112,
			protocol_fee: 75_187_969_924,
			burned_protocol_fee: 0,
		}
	);
}

// ============================================================================
// Slip fee unit tests
// ============================================================================

// --- calculate_slip_fee_amount tests ---

#[test]
fn slip_fee_amount_zero_when_q0_is_zero() {
	let result = calculate_slip_fee_amount(
		0,
		SignedBalance::zero(),
		SignedBalance::Negative(1000),
		Permill::from_percent(5),
		1_000_000 * UNIT,
	);
	assert_eq!(result, Some(0));
}

#[test]
fn slip_fee_amount_zero_when_base_is_zero() {
	let result = calculate_slip_fee_amount(
		10_000_000 * UNIT,
		SignedBalance::zero(),
		SignedBalance::Negative(99_000 * UNIT),
		Permill::from_percent(5),
		0,
	);
	assert_eq!(result, Some(0));
}

#[test]
fn slip_fee_amount_basic_negative_delta() {
	// Q0 = 10M, prior_delta = 0, delta_q = -99000 (hub asset leaving)
	// rate = 99000 / (10_000_000 - 99000) = 99000 / 9_901_000 ≈ 0.9998%
	// amount = 99000 * base / 9_901_000 (full precision)
	let base = 1_000_000 * UNIT;
	let result = calculate_slip_fee_amount(
		10_000_000 * UNIT,
		SignedBalance::zero(),
		SignedBalance::Negative(99_000 * UNIT),
		Permill::from_percent(5),
		base,
	);
	assert!(result.is_some());
	let amount = result.unwrap();
	// expected ≈ 0.009998... * base = 9_998_989_999...
	assert!(amount > 0);
	// rate ≈ 0.9998%, so amount should be close to 0.9998% of base
	assert!(amount > Permill::from_parts(9998).mul_floor(base));
	assert!(amount < Permill::from_parts(9999).mul_floor(base));
}

#[test]
fn slip_fee_amount_basic_positive_delta() {
	// Q0 = 5M, prior_delta = 0, delta_q = +97516 (hub asset entering buy pool)
	// rate = 97516 / (5_000_000 + 97516) = 97516 / 5_097_516 ≈ 1.913%
	let base = 1_000_000 * UNIT;
	let result = calculate_slip_fee_amount(
		5_000_000 * UNIT,
		SignedBalance::zero(),
		SignedBalance::Positive(97_516 * UNIT),
		Permill::from_percent(5),
		base,
	);
	assert!(result.is_some());
	let amount = result.unwrap();
	// rate ≈ 1.913%, so amount should be close to 1.913% of base
	assert!(amount > Permill::from_parts(19130).mul_floor(base));
	assert!(amount < Permill::from_parts(19131).mul_floor(base));
}

#[test]
fn slip_fee_amount_capped_at_max() {
	// Q0 = 1000, delta = -900 → rate = 900/100 = 900% → capped at max (5%)
	let base = 1_000_000 * UNIT;
	let max_fee = Permill::from_percent(5);
	let result = calculate_slip_fee_amount(
		1000 * UNIT,
		SignedBalance::zero(),
		SignedBalance::Negative(900 * UNIT),
		max_fee,
		base,
	);
	assert_eq!(result, Some(max_fee.mul_floor(base)));
}

#[test]
fn slip_fee_amount_cumulative_grows() {
	let base = 1_000_000 * UNIT;
	// First call: Q0 = 10M, prior = 0, delta = -100K
	let fee1 = calculate_slip_fee_amount(
		10_000_000 * UNIT,
		SignedBalance::zero(),
		SignedBalance::Negative(100_000 * UNIT),
		Permill::from_percent(10),
		base,
	)
	.unwrap();

	// Second call: Q0 = 10M, prior = -100K (from first trade), delta = -100K
	let fee2 = calculate_slip_fee_amount(
		10_000_000 * UNIT,
		SignedBalance::Negative(100_000 * UNIT),
		SignedBalance::Negative(100_000 * UNIT),
		Permill::from_percent(10),
		base,
	)
	.unwrap();

	assert!(fee2 > fee1, "Second trade should have higher slip fee amount");
}

#[test]
fn slip_fee_amount_infeasible_returns_none() {
	let base = 1_000_000 * UNIT;
	// denom <= 0: Q0 = 1000, cumulative = -1000 → denom = 0
	let result = calculate_slip_fee_amount(
		1000 * UNIT,
		SignedBalance::zero(),
		SignedBalance::Negative(1000 * UNIT),
		Permill::from_percent(5),
		base,
	);
	assert_eq!(result, None);

	// denom < 0: Q0 = 1000, cumulative = -1500 → denom = -500
	let result = calculate_slip_fee_amount(
		1000 * UNIT,
		SignedBalance::zero(),
		SignedBalance::Negative(1500 * UNIT),
		Permill::from_percent(5),
		base,
	);
	assert_eq!(result, None);
}

#[test]
fn slip_fee_amount_zero_delta() {
	let result = calculate_slip_fee_amount(
		10_000_000 * UNIT,
		SignedBalance::zero(),
		SignedBalance::zero(),
		Permill::from_percent(5),
		1_000_000 * UNIT,
	);
	assert_eq!(result, Some(0));
}

// --- sell state changes with slip ---

#[test]
fn sell_with_slip_reduces_output() {
	let asset_in_state = AssetReserveState {
		reserve: 10_000_000 * UNIT,
		hub_reserve: 10_000_000 * UNIT,
		shares: 10_000_000 * UNIT,
		protocol_shares: 0,
	};
	let asset_out_state = AssetReserveState {
		reserve: 500_000 * UNIT,
		hub_reserve: 5_000_000 * UNIT,
		shares: 500_000 * UNIT,
		protocol_shares: 0,
	};

	let amount = 100_000 * UNIT;
	let asset_fee = Permill::from_rational(25u32, 10000u32); // 0.25%
	let protocol_fee = Permill::from_rational(5u32, 10000u32); // 0.05%
	let burn_fee = Permill::zero();

	// Without slip
	let no_slip = calculate_sell_state_changes(
		&asset_in_state,
		&asset_out_state,
		amount,
		asset_fee,
		protocol_fee,
		burn_fee,
		None,
	)
	.unwrap();

	// With slip
	let slip = TradeSlipFees {
		asset_in_hub_reserve: asset_in_state.hub_reserve,
		asset_in_delta: SignedBalance::zero(),
		asset_out_hub_reserve: asset_out_state.hub_reserve,
		asset_out_delta: SignedBalance::zero(),
		asset_in_max_slip_fee: Permill::from_percent(5),
		asset_out_max_slip_fee: Permill::from_percent(5),
	};
	let with_slip = calculate_sell_state_changes(
		&asset_in_state,
		&asset_out_state,
		amount,
		asset_fee,
		protocol_fee,
		burn_fee,
		Some(&slip),
	)
	.unwrap();

	// Slip version should give less output
	assert!(
		*with_slip.asset_out.delta_reserve < *no_slip.asset_out.delta_reserve,
		"Slip should reduce output: {} < {}",
		*with_slip.asset_out.delta_reserve,
		*no_slip.asset_out.delta_reserve
	);

	// Slip version should have higher protocol fee (includes slip amounts)
	assert!(with_slip.fee.protocol_fee > no_slip.fee.protocol_fee);
}

#[test]
fn sell_with_slip_invariant_holds() {
	let asset_in_state = AssetReserveState {
		reserve: 10_000_000 * UNIT,
		hub_reserve: 10_000_000 * UNIT,
		shares: 10_000_000 * UNIT,
		protocol_shares: 0,
	};
	let asset_out_state = AssetReserveState {
		reserve: 500_000 * UNIT,
		hub_reserve: 5_000_000 * UNIT,
		shares: 500_000 * UNIT,
		protocol_shares: 0,
	};

	let slip = TradeSlipFees {
		asset_in_hub_reserve: asset_in_state.hub_reserve,
		asset_in_delta: SignedBalance::zero(),
		asset_out_hub_reserve: asset_out_state.hub_reserve,
		asset_out_delta: SignedBalance::zero(),
		asset_in_max_slip_fee: Permill::from_percent(5),
		asset_out_max_slip_fee: Permill::from_percent(5),
	};

	let result = calculate_sell_state_changes(
		&asset_in_state,
		&asset_out_state,
		100_000 * UNIT,
		Permill::from_rational(25u32, 10000u32),
		Permill::from_rational(5u32, 10000u32),
		Permill::zero(),
		Some(&slip),
	)
	.unwrap();

	// Invariant: delta_hub_in - total_protocol_fee == D_net
	let delta_hub_in = *result.asset_in.delta_hub_reserve;
	let d_net = *result.asset_out.delta_hub_reserve;
	let total_protocol_fee = result.fee.protocol_fee;

	assert_eq!(
		delta_hub_in - total_protocol_fee,
		d_net,
		"Invariant: delta_hub_in({delta_hub_in}) - protocol_fee({total_protocol_fee}) should equal D_net({d_net})",
	);
}

#[test]
fn sell_with_slip_spec_example() {
	// Spec example: Sell 100K HDX→DOT
	// HDX: Q₀ = 10M hub asset, R = 10M HDX
	// DOT: Q₀ = 5M hub asset, R = 500K DOT
	// s = 1, max_slip_fee = 5%
	// protocol_fee = 0.05%, asset_fee = 0.25%
	let asset_in_state = AssetReserveState {
		reserve: 10_000_000 * UNIT,
		hub_reserve: 10_000_000 * UNIT,
		shares: 10_000_000 * UNIT,
		protocol_shares: 0,
	};
	let asset_out_state = AssetReserveState {
		reserve: 500_000 * UNIT,
		hub_reserve: 5_000_000 * UNIT,
		shares: 500_000 * UNIT,
		protocol_shares: 0,
	};

	let slip = TradeSlipFees {
		asset_in_hub_reserve: 10_000_000 * UNIT,
		asset_in_delta: SignedBalance::zero(),
		asset_out_hub_reserve: 5_000_000 * UNIT,
		asset_out_delta: SignedBalance::zero(),
		asset_in_max_slip_fee: Permill::from_percent(5),
		asset_out_max_slip_fee: Permill::from_percent(5),
	};

	let result = calculate_sell_state_changes(
		&asset_in_state,
		&asset_out_state,
		100_000 * UNIT,
		Permill::from_rational(25u32, 10000u32), // 0.25%
		Permill::from_rational(5u32, 10000u32),  // 0.05%
		Permill::zero(),
		Some(&slip),
	)
	.unwrap();

	// SELL SIDE:
	// delta_qi = 10M * 100K / (10M + 100K) = 10^12 / 10.1M ≈ 99009.9009... hub asset
	let delta_hub_in = *result.asset_in.delta_hub_reserve;
	// This is ~99009.9 hub asset (in 12 decimal units)
	assert!(delta_hub_in > 99_009 * UNIT && delta_hub_in < 99_010 * UNIT);

	// Slip sell rate ≈ 0.999% (from spec)
	// Protocol fee = 0.05% of delta_hub_in
	// D_gross ≈ 97,516 hub asset (from spec: 99000 * (1 - 0.05% - 0.999%))
	// Slip buy rate ≈ 1.91%
	// D_net ≈ 95,654 hub asset (from spec: 97516 * (1 - 1.91%))
	let d_net = *result.asset_out.delta_hub_reserve;
	// D_net should be roughly 95,654 * UNIT
	// Allow some tolerance for rounding differences
	assert!(
		d_net > 95_000 * UNIT && d_net < 96_500 * UNIT,
		"D_net should be ~95,654 hub asset, got {}",
		d_net / UNIT
	);

	// Verify the invariant
	assert_eq!(delta_hub_in - result.fee.protocol_fee, d_net);
}

// --- buy state changes with slip ---

#[test]
fn buy_with_slip_increases_cost() {
	let asset_in_state = AssetReserveState {
		reserve: 10_000_000 * UNIT,
		hub_reserve: 10_000_000 * UNIT,
		shares: 10_000_000 * UNIT,
		protocol_shares: 0,
	};
	let asset_out_state = AssetReserveState {
		reserve: 500_000 * UNIT,
		hub_reserve: 5_000_000 * UNIT,
		shares: 500_000 * UNIT,
		protocol_shares: 0,
	};

	let amount_to_buy = 1000 * UNIT;
	let asset_fee = Permill::from_rational(25u32, 10000u32);
	let protocol_fee = Permill::from_rational(5u32, 10000u32);
	let burn_fee = Permill::zero();

	let no_slip = calculate_buy_state_changes(
		&asset_in_state,
		&asset_out_state,
		amount_to_buy,
		asset_fee,
		protocol_fee,
		burn_fee,
		None,
	)
	.unwrap();

	let slip = TradeSlipFees {
		asset_in_hub_reserve: asset_in_state.hub_reserve,
		asset_in_delta: SignedBalance::zero(),
		asset_out_hub_reserve: asset_out_state.hub_reserve,
		asset_out_delta: SignedBalance::zero(),
		asset_in_max_slip_fee: Permill::from_percent(5),
		asset_out_max_slip_fee: Permill::from_percent(5),
	};

	let with_slip = calculate_buy_state_changes(
		&asset_in_state,
		&asset_out_state,
		amount_to_buy,
		asset_fee,
		protocol_fee,
		burn_fee,
		Some(&slip),
	)
	.unwrap();

	// Slip version should cost more input
	assert!(
		*with_slip.asset_in.delta_reserve > *no_slip.asset_in.delta_reserve,
		"Slip should increase cost: {} > {}",
		*with_slip.asset_in.delta_reserve,
		*no_slip.asset_in.delta_reserve
	);
}

#[test]
fn buy_sell_roundtrip_with_slip() {
	let asset_in_state = AssetReserveState {
		reserve: 10_000_000 * UNIT,
		hub_reserve: 10_000_000 * UNIT,
		shares: 10_000_000 * UNIT,
		protocol_shares: 0,
	};
	let asset_out_state = AssetReserveState {
		reserve: 500_000 * UNIT,
		hub_reserve: 5_000_000 * UNIT,
		shares: 500_000 * UNIT,
		protocol_shares: 0,
	};

	let sell_amount = 10_000 * UNIT;
	let asset_fee = Permill::from_percent(0);
	let protocol_fee = Permill::from_percent(0);
	let burn_fee = Permill::zero();

	let slip = TradeSlipFees {
		asset_in_hub_reserve: asset_in_state.hub_reserve,
		asset_in_delta: SignedBalance::zero(),
		asset_out_hub_reserve: asset_out_state.hub_reserve,
		asset_out_delta: SignedBalance::zero(),
		asset_in_max_slip_fee: Permill::from_percent(5),
		asset_out_max_slip_fee: Permill::from_percent(5),
	};

	// Sell X → get Y
	let sell_result = calculate_sell_state_changes(
		&asset_in_state,
		&asset_out_state,
		sell_amount,
		asset_fee,
		protocol_fee,
		burn_fee,
		Some(&slip),
	)
	.unwrap();

	let tokens_received = *sell_result.asset_out.delta_reserve;

	// Now buy Y tokens (with the same initial state, fresh block)
	let buy_result = calculate_buy_state_changes(
		&asset_in_state,
		&asset_out_state,
		tokens_received,
		asset_fee,
		protocol_fee,
		burn_fee,
		Some(&slip),
	)
	.unwrap();

	let cost_to_buy = *buy_result.asset_in.delta_reserve;

	// Round-trip: cost should be approximately equal to original sell_amount
	// With zero fees, the only difference is rounding (a few units at most)
	let diff = cost_to_buy.abs_diff(sell_amount);
	// Allow tolerance for multi-step Permill rounding (quadratic inversion + forward check)
	assert!(
		diff <= UNIT / 10,
		"Round-trip should be approximately equal: sold {sell_amount} got {tokens_received} cost_to_buy_back {cost_to_buy} diff {diff}",
	);
}

#[test]
fn buy_inversion_linear_only() {
	// Protocol fee = 0 and no sell slip should make the linear inversion exact
	// D_gross = D_net * (L + C) / (L - D_net) for buy side
	let asset_in_state = AssetReserveState {
		reserve: 10_000_000 * UNIT,
		hub_reserve: 10_000_000 * UNIT,
		shares: 10_000_000 * UNIT,
		protocol_shares: 0,
	};
	let asset_out_state = AssetReserveState {
		reserve: 500_000 * UNIT,
		hub_reserve: 5_000_000 * UNIT,
		shares: 500_000 * UNIT,
		protocol_shares: 0,
	};

	let amount_to_buy = 1000 * UNIT;

	let slip = TradeSlipFees {
		asset_in_hub_reserve: asset_in_state.hub_reserve,
		asset_in_delta: SignedBalance::zero(),
		asset_out_hub_reserve: asset_out_state.hub_reserve,
		asset_out_delta: SignedBalance::zero(),
		asset_in_max_slip_fee: Permill::from_percent(5),
		asset_out_max_slip_fee: Permill::from_percent(5),
	};

	let result = calculate_buy_state_changes(
		&asset_in_state,
		&asset_out_state,
		amount_to_buy,
		Permill::zero(), // no asset fee
		Permill::zero(), // no protocol fee
		Permill::zero(),
		Some(&slip),
	)
	.unwrap();

	// Verify by running forward: sell the computed input amount
	let forward = calculate_sell_state_changes(
		&asset_in_state,
		&asset_out_state,
		*result.asset_in.delta_reserve,
		Permill::zero(),
		Permill::zero(),
		Permill::zero(),
		Some(&slip),
	)
	.unwrap();

	// Forward sell should give approximately the desired output.
	// Integer truncation across 5+ steps (quadratic, slip fees, AMM) can compound,
	// so the forward result may be off by a few units in either direction.
	let diff = (*forward.asset_out.delta_reserve).abs_diff(amount_to_buy);
	assert!(
		diff <= UNIT / 1000,
		"Forward check: sell {} should give ≈ {} got {} diff {}",
		*result.asset_in.delta_reserve,
		amount_to_buy,
		*forward.asset_out.delta_reserve,
		diff
	);
}

#[test]
fn buy_inversion_quadratic() {
	// Protocol fee > 0 + sell slip → quadratic inversion
	let asset_in_state = AssetReserveState {
		reserve: 10_000_000 * UNIT,
		hub_reserve: 10_000_000 * UNIT,
		shares: 10_000_000 * UNIT,
		protocol_shares: 0,
	};
	let asset_out_state = AssetReserveState {
		reserve: 500_000 * UNIT,
		hub_reserve: 5_000_000 * UNIT,
		shares: 500_000 * UNIT,
		protocol_shares: 0,
	};

	let amount_to_buy = 1000 * UNIT;
	let asset_fee = Permill::from_rational(25u32, 10000u32);
	let protocol_fee = Permill::from_rational(5u32, 10000u32);

	let slip = TradeSlipFees {
		asset_in_hub_reserve: asset_in_state.hub_reserve,
		asset_in_delta: SignedBalance::zero(),
		asset_out_hub_reserve: asset_out_state.hub_reserve,
		asset_out_delta: SignedBalance::zero(),
		asset_in_max_slip_fee: Permill::from_percent(5),
		asset_out_max_slip_fee: Permill::from_percent(5),
	};

	let result = calculate_buy_state_changes(
		&asset_in_state,
		&asset_out_state,
		amount_to_buy,
		asset_fee,
		protocol_fee,
		Permill::zero(),
		Some(&slip),
	)
	.unwrap();

	// Verify by running forward: sell the computed input amount
	let forward = calculate_sell_state_changes(
		&asset_in_state,
		&asset_out_state,
		*result.asset_in.delta_reserve,
		asset_fee,
		protocol_fee,
		Permill::zero(),
		Some(&slip),
	)
	.unwrap();

	// Forward sell should give approximately the desired output.
	let diff = (*forward.asset_out.delta_reserve).abs_diff(amount_to_buy);
	assert!(
		diff <= UNIT / 1000,
		"Forward check: sell {} should give ≈ {} got {} diff {}",
		*result.asset_in.delta_reserve,
		amount_to_buy,
		*forward.asset_out.delta_reserve,
		diff
	);
}

// --- hub asset trade tests with slip ---

#[test]
fn sell_hub_with_slip_reduces_output() {
	let asset_out_state = AssetReserveState {
		reserve: 500_000 * UNIT,
		hub_reserve: 5_000_000 * UNIT,
		shares: 500_000 * UNIT,
		protocol_shares: 0,
	};

	let amount = 100_000 * UNIT;
	let asset_fee = Permill::from_rational(25u32, 10000u32);

	let no_slip = calculate_sell_hub_state_changes(&asset_out_state, amount, asset_fee, None).unwrap();

	let slip = HubTradeSlipFees {
		asset_hub_reserve: asset_out_state.hub_reserve,
		asset_delta: SignedBalance::zero(),
		max_slip_fee: Permill::from_percent(5),
	};

	let with_slip = calculate_sell_hub_state_changes(&asset_out_state, amount, asset_fee, Some(&slip)).unwrap();

	assert!(
		*with_slip.asset.delta_reserve < *no_slip.asset.delta_reserve,
		"Slip should reduce output: {} < {}",
		*with_slip.asset.delta_reserve,
		*no_slip.asset.delta_reserve
	);
}

#[test]
fn buy_for_hub_with_slip_increases_cost() {
	let asset_out_state = AssetReserveState {
		reserve: 500_000 * UNIT,
		hub_reserve: 5_000_000 * UNIT,
		shares: 500_000 * UNIT,
		protocol_shares: 0,
	};

	let amount_to_buy = 1000 * UNIT;
	let asset_fee = Permill::from_rational(25u32, 10000u32);

	let no_slip = calculate_buy_for_hub_asset_state_changes(&asset_out_state, amount_to_buy, asset_fee, None).unwrap();

	let slip = HubTradeSlipFees {
		asset_hub_reserve: asset_out_state.hub_reserve,
		asset_delta: SignedBalance::zero(),
		max_slip_fee: Permill::from_percent(5),
	};

	let with_slip =
		calculate_buy_for_hub_asset_state_changes(&asset_out_state, amount_to_buy, asset_fee, Some(&slip)).unwrap();

	// With slip, delta_hub_reserve includes the slip fee so it should be larger
	assert!(
		*with_slip.asset.delta_hub_reserve > *no_slip.asset.delta_hub_reserve,
		"Slip should increase delta_hub_reserve: {} > {}",
		*with_slip.asset.delta_hub_reserve,
		*no_slip.asset.delta_hub_reserve
	);
}

#[test]
fn sell_hub_buy_hub_roundtrip_with_slip() {
	let asset_out_state = AssetReserveState {
		reserve: 500_000 * UNIT,
		hub_reserve: 5_000_000 * UNIT,
		shares: 500_000 * UNIT,
		protocol_shares: 0,
	};

	let hub_amount = 10_000 * UNIT;
	let asset_fee = Permill::zero();

	let slip = HubTradeSlipFees {
		asset_hub_reserve: asset_out_state.hub_reserve,
		asset_delta: SignedBalance::zero(),
		max_slip_fee: Permill::from_percent(5),
	};

	// Sell X hub asset → get Y tokens
	let sell_result = calculate_sell_hub_state_changes(&asset_out_state, hub_amount, asset_fee, Some(&slip)).unwrap();

	let tokens_received = *sell_result.asset.delta_reserve;

	// Buy Y tokens → costs how much hub asset?
	let buy_result =
		calculate_buy_for_hub_asset_state_changes(&asset_out_state, tokens_received, asset_fee, Some(&slip)).unwrap();

	let total_hub_cost = *buy_result.asset.delta_hub_reserve;

	// Round-trip: cost should be approximately equal to original hub_amount
	let diff = total_hub_cost.abs_diff(hub_amount);

	assert!(
		diff <= UNIT / 1000,
		"Hub round-trip should be approximately equal: sold {hub_amount} got tokens {tokens_received} cost_back {total_hub_cost} diff {diff}",
	);
}

// ========== Cross-validation against Python reference ==========
// Values obtained from HydraDX-simulations OmnipoolState with mpmath (50 decimal places).
// Tolerance: ±1 (integer rounding difference between Python float→floor and Rust integer math).

/// Helper to assert within tolerance of ±1
fn assert_within_one(rust_val: u128, python_val: u128, label: &str) {
	assert_within_tolerance(rust_val, python_val, 1, label);
}

/// Helper to assert within specified tolerance
fn assert_within_tolerance(rust_val: u128, python_val: u128, tolerance: u128, label: &str) {
	let diff = rust_val.abs_diff(python_val);
	assert!(
		diff <= tolerance,
		"Cross-validation mismatch for {label}: rust={rust_val} python={python_val} diff={diff} (tolerance=±{tolerance})",
	);
}

#[test]
fn cross_validate_scenario1_sell_hdx_for_dot() {
	// Python scenario 1: Sell 100K HDX → DOT
	// Pool: HDX(10M liquidity, 10M hub asset), DOT(500K liquidity, 5M hub asset)
	// hub_fee=0.0005, asset_fee=0.0025, slip_factor=1.0
	let asset_in_state = AssetReserveState {
		reserve: 10_000_000 * UNIT,
		hub_reserve: 10_000_000 * UNIT,
		shares: 10_000_000 * UNIT,
		protocol_shares: 0,
	};
	let asset_out_state = AssetReserveState {
		reserve: 500_000 * UNIT,
		hub_reserve: 5_000_000 * UNIT,
		shares: 500_000 * UNIT,
		protocol_shares: 0,
	};

	let slip = TradeSlipFees {
		asset_in_hub_reserve: 10_000_000 * UNIT,
		asset_in_delta: SignedBalance::zero(),
		asset_out_hub_reserve: 5_000_000 * UNIT,
		asset_out_delta: SignedBalance::zero(),
		asset_in_max_slip_fee: Permill::from_percent(100), // no cap for cross-validation
		asset_out_max_slip_fee: Permill::from_percent(100),
	};

	let result = calculate_sell_state_changes(
		&asset_in_state,
		&asset_out_state,
		100_000 * UNIT,
		Permill::from_rational(25u32, 10000u32),
		Permill::from_rational(5u32, 10000u32),
		Permill::zero(),
		Some(&slip),
	)
	.unwrap();

	// Python values (floor of mpf * 10^12):
	let py_delta_hub_in: u128 = 99_009_900_990_099_009;
	let py_d_net: u128 = 96_087_551_830_955_825;
	let py_tokens_out: u128 = 9_404_011_604_641_856;
	let py_asset_fee: u128 = 23_568_951_390_079;

	assert_within_one(*result.asset_in.delta_hub_reserve, py_delta_hub_in, "delta_hub_in");
	assert_within_one(*result.asset_out.delta_hub_reserve, py_d_net, "D_net");
	assert_within_one(*result.asset_out.delta_reserve, py_tokens_out, "tokens_out");
	assert_within_one(result.fee.asset_fee, py_asset_fee, "asset_fee");

	// Verify invariant: delta_hub_in - protocol_fee (bundled) = D_net
	assert_eq!(
		*result.asset_in.delta_hub_reserve - result.fee.protocol_fee,
		*result.asset_out.delta_hub_reserve
	);
}

#[test]
fn cross_validate_scenario2_sell_hub_for_dot() {
	// Python scenario 2: Sell 10K hub asset → DOT (hub trade, buy-side slip only)
	// Pool: DOT(500K liquidity, 5M hub asset), asset_fee=0.0025, slip_factor=1.0
	let asset_out_state = AssetReserveState {
		reserve: 500_000 * UNIT,
		hub_reserve: 5_000_000 * UNIT,
		shares: 500_000 * UNIT,
		protocol_shares: 0,
	};

	let slip = HubTradeSlipFees {
		asset_hub_reserve: 5_000_000 * UNIT,
		asset_delta: SignedBalance::zero(),
		max_slip_fee: Permill::from_percent(100),
	};

	let result = calculate_sell_hub_state_changes(
		&asset_out_state,
		10_000 * UNIT,
		Permill::from_rational(25u32, 10000u32),
		Some(&slip),
	)
	.unwrap();

	// Python values:
	let py_d_net: u128 = 9_980_039_920_159_680;
	let py_tokens_out: u128 = 993_525_896_414_342;
	let py_asset_fee: u128 = 2_490_039_840_637;
	let py_slip_buy: u128 = 19_960_079_840_319;

	// delta_hub_reserve now includes slip fee (full amount)
	assert_within_one(
		*result.asset.delta_hub_reserve,
		py_d_net + py_slip_buy,
		"hub_amount (D_net + slip)",
	);
	assert_within_one(*result.asset.delta_reserve, py_tokens_out, "tokens_out");
	assert_within_one(result.fee.asset_fee, py_asset_fee, "asset_fee");
	assert_within_one(result.fee.protocol_fee, py_slip_buy, "slip_buy_amount");
}

#[test]
fn cross_validate_scenario3_buy_dot_with_hdx() {
	// Python scenario 3: Buy 1000 DOT with HDX (buy-specified, quadratic inversion)
	// Pool: HDX(10M/10M), DOT(500K/5M), hub_fee=0.0005, asset_fee=0.0025, slip_factor=1.0
	let asset_in_state = AssetReserveState {
		reserve: 10_000_000 * UNIT,
		hub_reserve: 10_000_000 * UNIT,
		shares: 10_000_000 * UNIT,
		protocol_shares: 0,
	};
	let asset_out_state = AssetReserveState {
		reserve: 500_000 * UNIT,
		hub_reserve: 5_000_000 * UNIT,
		shares: 500_000 * UNIT,
		protocol_shares: 0,
	};

	let slip = TradeSlipFees {
		asset_in_hub_reserve: 10_000_000 * UNIT,
		asset_in_delta: SignedBalance::zero(),
		asset_out_hub_reserve: 5_000_000 * UNIT,
		asset_out_delta: SignedBalance::zero(),
		asset_in_max_slip_fee: Permill::from_percent(100),
		asset_out_max_slip_fee: Permill::from_percent(100),
	};

	let result = calculate_buy_state_changes(
		&asset_in_state,
		&asset_out_state,
		1000 * UNIT,
		Permill::from_rational(25u32, 10000u32),
		Permill::from_rational(5u32, 10000u32),
		Permill::zero(),
		Some(&slip),
	)
	.unwrap();

	// Python values:
	let py_sell_quantity: u128 = 10_090_809_943_053_344;
	let py_delta_hub_in: u128 = 10_080_637_763_076_148;
	let py_d_net: u128 = 10_045_203_415_369_161;
	let _py_asset_fee: u128 = 2_506_265_664_160;

	// Buy inversion has multi-step rounding → allow wider tolerance (UNIT/1000 = 10^9)
	let tolerance: u128 = UNIT / 1000;

	let diff_sell = (*result.asset_in.delta_reserve).abs_diff(py_sell_quantity);
	assert!(
		diff_sell <= tolerance,
		"sell_quantity: rust={} python={} diff={}",
		*result.asset_in.delta_reserve,
		py_sell_quantity,
		diff_sell
	);

	let diff_hub = (*result.asset_in.delta_hub_reserve).abs_diff(py_delta_hub_in);
	assert!(
		diff_hub <= tolerance,
		"delta_hub_in: rust={} python={} diff={}",
		*result.asset_in.delta_hub_reserve,
		py_delta_hub_in,
		diff_hub
	);

	let diff_dnet = (*result.asset_out.delta_hub_reserve).abs_diff(py_d_net);
	assert!(
		diff_dnet <= tolerance,
		"D_net: rust={} python={} diff={}",
		*result.asset_out.delta_hub_reserve,
		py_d_net,
		diff_dnet
	);

	// Forward check: selling the computed input should yield at least 1000 DOT
	let forward = calculate_sell_state_changes(
		&asset_in_state,
		&asset_out_state,
		*result.asset_in.delta_reserve,
		Permill::from_rational(25u32, 10000u32),
		Permill::from_rational(5u32, 10000u32),
		Permill::zero(),
		Some(&slip),
	)
	.unwrap();

	// Forward check: allow small rounding tolerance (multi-step integer truncation)
	let fwd_diff = (*forward.asset_out.delta_reserve).abs_diff(1000 * UNIT);
	assert!(
		fwd_diff <= UNIT / 1000,
		"Forward check: sell {} should give ≈ 1000 DOT, got {} diff {}",
		*result.asset_in.delta_reserve,
		*forward.asset_out.delta_reserve,
		fwd_diff
	);
}

#[test]
fn cross_validate_scenario4_consecutive_sells() {
	// Two consecutive sells HDX→DOT in the same block.
	// Trade 1: Sell 50K HDX → DOT (establishes deltas on both pools)
	// Trade 2: Sell 50K HDX → DOT (with accumulated deltas)
	//
	// For cross-validation, we use Python-computed intermediate pool state and
	// deltas after trade 1 to ensure trade 2 starts from the exact same state
	// as the Python model. This isolates trade 2 math from trade 1 rounding.

	// Python-computed pool state after trade 1
	let asset_in_state2 = AssetReserveState {
		reserve: 10_050_000_000_000_000_000,    // HDX reserve
		hub_reserve: 9_950_248_756_218_905_472, // HDX hub_reserve
		shares: 10_000_000 * UNIT,
		protocol_shares: 0,
	};
	let asset_out_state2 = AssetReserveState {
		reserve: 495_160_389_163_715_130,       // DOT reserve
		hub_reserve: 5_049_115_249_061_335_511, // DOT hub_reserve
		shares: 500_000 * UNIT,
		protocol_shares: 0,
	};

	// Python-computed deltas after trade 1
	let hdx_delta = SignedBalance::Negative(49_751_243_781_094_527); // hub asset left HDX pool
	let dot_delta = SignedBalance::Positive(49_115_249_061_335_511); // hub asset entered DOT pool

	// Trade 2 with accumulated deltas
	let slip2 = TradeSlipFees {
		asset_in_hub_reserve: 10_000_000 * UNIT, // Q0 at block start (unchanged)
		asset_in_delta: hdx_delta,
		asset_out_hub_reserve: 5_000_000 * UNIT,
		asset_out_delta: dot_delta,
		asset_in_max_slip_fee: Permill::from_percent(100),
		asset_out_max_slip_fee: Permill::from_percent(100),
	};

	let r2 = calculate_sell_state_changes(
		&asset_in_state2,
		&asset_out_state2,
		50_000 * UNIT,
		Permill::from_rational(25u32, 10000u32),
		Permill::from_rational(5u32, 10000u32),
		Permill::zero(),
		Some(&slip2),
	)
	.unwrap();

	// Python values for trade 2:
	let py_delta_hub_in: u128 = 49_258_657_209_004_482;
	let py_d_net: u128 = 47_805_817_492_268_201;
	let py_tokens_out: u128 = 4_632_672_944_598_431;
	let py_asset_fee: u128 = 11_610_709_134_331;

	// ±2 tolerance: two sequential slip fee computations (sell-side + buy-side), each rounds independently
	assert_within_tolerance(*r2.asset_in.delta_hub_reserve, py_delta_hub_in, 2, "S4 delta_hub_in");
	assert_within_tolerance(*r2.asset_out.delta_hub_reserve, py_d_net, 2, "S4 D_net");
	assert_within_tolerance(*r2.asset_out.delta_reserve, py_tokens_out, 2, "S4 tokens_out");
	assert_within_tolerance(r2.fee.asset_fee, py_asset_fee, 2, "S4 asset_fee");

	// Also verify behavioral property: run a fresh-delta trade with the same pool state
	// to confirm cumulative slip makes trade 2 worse
	let slip_fresh = TradeSlipFees {
		asset_in_hub_reserve: 10_000_000 * UNIT,
		asset_in_delta: SignedBalance::zero(),
		asset_out_hub_reserve: 5_000_000 * UNIT,
		asset_out_delta: SignedBalance::zero(),
		asset_in_max_slip_fee: Permill::from_percent(100),
		asset_out_max_slip_fee: Permill::from_percent(100),
	};
	let r_fresh = calculate_sell_state_changes(
		&asset_in_state2,
		&asset_out_state2,
		50_000 * UNIT,
		Permill::from_rational(25u32, 10000u32),
		Permill::from_rational(5u32, 10000u32),
		Permill::zero(),
		Some(&slip_fresh),
	)
	.unwrap();

	assert!(
		*r2.asset_out.delta_reserve < *r_fresh.asset_out.delta_reserve,
		"Cumulative slip should give less output than fresh trade"
	);
}

#[test]
fn cross_validate_scenario5_opposing_flow() {
	// Trade 1: Sell 50K HDX → DOT (HDX loses hub asset, DOT gains hub asset)
	// Trade 2: Sell 5K DOT → HDX (opposing direction: reverses the deltas partially)
	//
	// For trade 2, DOT is sell pool with positive prior delta (hub asset entered before),
	// HDX is buy pool with negative prior delta (hub asset left before).
	// Opposing flow should produce LOWER slip fees.
	//
	// Using Python-computed intermediate state to isolate trade 2 cross-validation.

	// Python-computed pool state after trade 1 (50K HDX→DOT)
	let dot_state2 = AssetReserveState {
		reserve: 495_160_389_163_715_130,       // DOT reserve
		hub_reserve: 5_049_115_249_061_335_511, // DOT hub_reserve
		shares: 500_000 * UNIT,
		protocol_shares: 0,
	};
	let hdx_state2 = AssetReserveState {
		reserve: 10_050_000_000_000_000_000,    // HDX reserve
		hub_reserve: 9_950_248_756_218_905_472, // HDX hub_reserve
		shares: 10_000_000 * UNIT,
		protocol_shares: 0,
	};

	// Python-computed deltas after trade 1
	let hdx_delta = SignedBalance::Negative(49_751_243_781_094_527); // hub asset left HDX pool (negative)
	let dot_delta = SignedBalance::Positive(49_115_249_061_335_511); // hub asset entered DOT pool (positive)

	// Trade 2: DOT → HDX (opposing flow)
	// Now DOT is sell pool (prior_delta > 0), HDX is buy pool (prior_delta < 0)
	let slip2 = TradeSlipFees {
		asset_in_hub_reserve: 5_000_000 * UNIT,   // DOT Q0
		asset_in_delta: dot_delta,                // positive (hub asset entered)
		asset_out_hub_reserve: 10_000_000 * UNIT, // HDX Q0
		asset_out_delta: hdx_delta,               // negative (hub asset left)
		asset_in_max_slip_fee: Permill::from_percent(100),
		asset_out_max_slip_fee: Permill::from_percent(100),
	};

	let r2 = calculate_sell_state_changes(
		&dot_state2, // DOT is now sell (asset_in)
		&hdx_state2, // HDX is now buy (asset_out)
		5_000 * UNIT,
		Permill::from_rational(25u32, 10000u32),
		Permill::from_rational(5u32, 10000u32),
		Permill::zero(),
		Some(&slip2),
	)
	.unwrap();

	// Python values:
	let py_delta_hub_in: u128 = 50_474_961_216_977_065;
	let py_d_net: u128 = 50_432_540_351_042_778;
	let py_tokens_out: u128 = 50_554_547_031_217_231;
	let py_asset_fee: u128 = 126_703_125_391_521;

	assert_within_one(*r2.asset_in.delta_hub_reserve, py_delta_hub_in, "S5 delta_hub_in");
	assert_within_one(*r2.asset_out.delta_hub_reserve, py_d_net, "S5 D_net");
	assert_within_one(*r2.asset_out.delta_reserve, py_tokens_out, "S5 tokens_out");
	assert_within_one(r2.fee.asset_fee, py_asset_fee, "S5 asset_fee");

	// Verify behavioral property: opposing flow should have lower slip than same-direction
	// Use the slip fee breakdown from protocol_fee to check
	let protocol_fee_portion = Permill::from_rational(5u32, 10000u32).mul_floor(*r2.asset_in.delta_hub_reserve);
	let trade2_total_slip = r2.fee.protocol_fee.saturating_sub(protocol_fee_portion);
	// With opposing flow, slip fees should be very small (partial cancellation)
	// Python shows slip_sell=0.027%, slip_buy=0.007% — total slip is small fraction of D_hub_in
	assert!(
		trade2_total_slip < *r2.asset_in.delta_hub_reserve / 100,
		"Opposing flow slip should be <1% of delta_hub_in: {} < {}",
		trade2_total_slip,
		*r2.asset_in.delta_hub_reserve / 100
	);
}

#[test]
fn cross_validate_scenario6_buy_hub_with_prior_delta() {
	// Trade 1: Sell 20K HDX → DOT (establishes positive delta on DOT)
	// Trade 2: Buy 100 DOT for hub asset (hub trade, with prior delta on buy pool)
	//
	// Using Python-computed intermediate state to isolate trade 2 cross-validation.

	// Python-computed DOT delta and pool state after trade 1 (20K HDX→DOT, hub_fee=0)
	let dot_delta = SignedBalance::Positive(19_890_712_487_233_615); // positive (hub asset entered DOT pool)

	let dot_state2 = AssetReserveState {
		reserve: 498_028_671_741_334_516,       // DOT reserve after trade 1
		hub_reserve: 5_019_890_712_487_233_615, // DOT hub_reserve after trade 1
		shares: 500_000 * UNIT,
		protocol_shares: 0,
	};

	// Trade 2: Buy 100 DOT for hub asset (hub trade with prior positive delta)
	let hub_slip = HubTradeSlipFees {
		asset_hub_reserve: 5_000_000 * UNIT, // Q0 at block start
		asset_delta: dot_delta,              // positive from trade 1
		max_slip_fee: Permill::from_percent(100),
	};

	let r2 = calculate_buy_for_hub_asset_state_changes(
		&dot_state2,
		100 * UNIT,
		Permill::from_rational(25u32, 10000u32),
		Some(&hub_slip),
	)
	.unwrap();

	// Python values:
	let py_d_net: u128 = 1_010_681_792_565_891;
	let py_slip_buy: u128 = 4_225_785_912_543;
	let py_asset_fee: u128 = 250_626_566_416;

	// delta_hub_reserve now includes slip fee (D_gross = D_net + slip)
	// Tolerance ±2 because D_gross sums two independently-rounded Python values
	assert_within_tolerance(*r2.asset.delta_hub_reserve, py_d_net + py_slip_buy, 2, "S6 D_gross");
	assert_within_one(r2.fee.protocol_fee, py_slip_buy, "S6 slip_buy");
	assert_within_one(r2.fee.asset_fee, py_asset_fee, "S6 asset_fee");

	// Buy with prior positive delta should cost MORE hub asset than fresh block
	let r2_fresh = calculate_buy_for_hub_asset_state_changes(
		&dot_state2,
		100 * UNIT,
		Permill::from_rational(25u32, 10000u32),
		Some(&HubTradeSlipFees {
			asset_hub_reserve: 5_000_000 * UNIT,
			asset_delta: SignedBalance::zero(), // fresh block
			max_slip_fee: Permill::from_percent(100),
		}),
	)
	.unwrap();

	let cost_with_delta = *r2.asset.delta_hub_reserve;
	let cost_fresh = *r2_fresh.asset.delta_hub_reserve;
	assert!(
		cost_with_delta > cost_fresh,
		"Prior positive delta should increase hub buy cost: {cost_with_delta} > {cost_fresh}",
	);
}

#[test]
fn cross_validate_scenario7_large_trade_high_slip() {
	// Large trade on small pool: sell 200K HDX into 1M/1M pools
	// Slip sell rate should be ~20%, slip buy rate ~11.8%

	let asset_in_state = AssetReserveState {
		reserve: 1_000_000 * UNIT,
		hub_reserve: 1_000_000 * UNIT,
		shares: 1_000_000 * UNIT,
		protocol_shares: 0,
	};
	let asset_out_state = AssetReserveState {
		reserve: 100_000 * UNIT,
		hub_reserve: 1_000_000 * UNIT,
		shares: 100_000 * UNIT,
		protocol_shares: 0,
	};

	let slip = TradeSlipFees {
		asset_in_hub_reserve: 1_000_000 * UNIT,
		asset_in_delta: SignedBalance::zero(),
		asset_out_hub_reserve: 1_000_000 * UNIT,
		asset_out_delta: SignedBalance::zero(),
		asset_in_max_slip_fee: Permill::from_percent(100),
		asset_out_max_slip_fee: Permill::from_percent(100),
	};

	let result = calculate_sell_state_changes(
		&asset_in_state,
		&asset_out_state,
		200_000 * UNIT,
		Permill::from_rational(25u32, 10000u32),
		Permill::from_rational(5u32, 10000u32),
		Permill::zero(),
		Some(&slip),
	)
	.unwrap();

	// Python values:
	let py_delta_hub_in: u128 = 166_666_666_666_666_666;
	let py_d_net: u128 = 117_582_175_159_938_230;
	let py_tokens_out: u128 = 10_494_818_397_157_520;
	let py_asset_fee: u128 = 26_302_803_000_394;

	assert_within_one(*result.asset_in.delta_hub_reserve, py_delta_hub_in, "S7 delta_hub_in");
	assert_within_one(*result.asset_out.delta_hub_reserve, py_d_net, "S7 D_net");
	assert_within_one(*result.asset_out.delta_reserve, py_tokens_out, "S7 tokens_out");
	assert_within_one(result.fee.asset_fee, py_asset_fee, "S7 asset_fee");

	// Verify invariant still holds
	assert_eq!(
		*result.asset_in.delta_hub_reserve - result.fee.protocol_fee,
		*result.asset_out.delta_hub_reserve,
		"Invariant: delta_hub_in - protocol_fee == D_net"
	);
}

#[test]
fn cross_validate_scenario8_buy_after_prior_sell() {
	// Buy-specified DOT with HDX after a prior sell HDX→DOT.
	// Trade 1: Sell 50K HDX → DOT (establishes cumulative deltas)
	// Trade 2: Buy 500 DOT with HDX (quadratic inversion with non-zero deltas)
	//
	// Using Python-computed intermediate state to isolate trade 2.

	// Python-computed pool state after trade 1 (50K HDX→DOT)
	let asset_in_state = AssetReserveState {
		reserve: 10_050_000_000_000_000_000,    // HDX reserve
		hub_reserve: 9_950_248_756_218_905_472, // HDX hub_reserve
		shares: 10_000_000 * UNIT,
		protocol_shares: 0,
	};
	let asset_out_state = AssetReserveState {
		reserve: 495_160_389_163_715_130,       // DOT reserve
		hub_reserve: 5_049_115_249_061_335_511, // DOT hub_reserve
		shares: 500_000 * UNIT,
		protocol_shares: 0,
	};

	// Python-computed deltas after trade 1
	let hdx_delta = SignedBalance::Negative(49_751_243_781_094_527);
	let dot_delta = SignedBalance::Positive(49_115_249_061_335_511);

	let slip = TradeSlipFees {
		asset_in_hub_reserve: 10_000_000 * UNIT,
		asset_in_delta: hdx_delta,
		asset_out_hub_reserve: 5_000_000 * UNIT,
		asset_out_delta: dot_delta,
		asset_in_max_slip_fee: Permill::from_percent(100),
		asset_out_max_slip_fee: Permill::from_percent(100),
	};

	let result = calculate_buy_state_changes(
		&asset_in_state,
		&asset_out_state,
		500 * UNIT,
		Permill::from_rational(25u32, 10000u32),
		Permill::from_rational(5u32, 10000u32),
		Permill::zero(),
		Some(&slip),
	)
	.unwrap();

	// Python values for trade 2:
	let py_sell_quantity: u128 = 5_258_240_575_748_856;
	let py_delta_hub_in: u128 = 5_203_327_502_581_279;
	let py_d_net: u128 = 5_116_421_899_997_441;

	// Buy inversion with non-zero deltas: multi-step rounding → UNIT/1000 tolerance
	let tolerance: u128 = UNIT / 1000;

	assert_within_tolerance(
		*result.asset_in.delta_reserve,
		py_sell_quantity,
		tolerance,
		"S8 sell_quantity",
	);
	assert_within_tolerance(
		*result.asset_in.delta_hub_reserve,
		py_delta_hub_in,
		tolerance,
		"S8 delta_hub_in",
	);
	assert_within_tolerance(*result.asset_out.delta_hub_reserve, py_d_net, tolerance, "S8 D_net");

	// Forward check: selling the computed input should yield ≈500 DOT
	let forward = calculate_sell_state_changes(
		&asset_in_state,
		&asset_out_state,
		*result.asset_in.delta_reserve,
		Permill::from_rational(25u32, 10000u32),
		Permill::from_rational(5u32, 10000u32),
		Permill::zero(),
		Some(&slip),
	)
	.unwrap();

	let fwd_diff = (*forward.asset_out.delta_reserve).abs_diff(500 * UNIT);
	assert!(
		fwd_diff <= UNIT / 1000,
		"Forward check: sell {} should give ≈500 DOT, got {} diff {}",
		*result.asset_in.delta_reserve,
		*forward.asset_out.delta_reserve,
		fwd_diff
	);

	// Behavioral: buying with accumulated deltas should cost more than fresh block
	let slip_fresh = TradeSlipFees {
		asset_in_hub_reserve: 10_000_000 * UNIT,
		asset_in_delta: SignedBalance::zero(),
		asset_out_hub_reserve: 5_000_000 * UNIT,
		asset_out_delta: SignedBalance::zero(),
		asset_in_max_slip_fee: Permill::from_percent(100),
		asset_out_max_slip_fee: Permill::from_percent(100),
	};
	let fresh = calculate_buy_state_changes(
		&asset_in_state,
		&asset_out_state,
		500 * UNIT,
		Permill::from_rational(25u32, 10000u32),
		Permill::from_rational(5u32, 10000u32),
		Permill::zero(),
		Some(&slip_fresh),
	)
	.unwrap();

	assert!(
		*result.asset_in.delta_reserve > *fresh.asset_in.delta_reserve,
		"Cumulative deltas should make buy cost more: {} > {}",
		*result.asset_in.delta_reserve,
		*fresh.asset_in.delta_reserve
	);
}

#[test]
fn cross_validate_scenario9_buy_opposing_flow() {
	// Buy-specified HDX with DOT after a prior sell HDX→DOT (opposing direction).
	// Trade 1: Sell 50K HDX → DOT (HDX loses hub asset, DOT gains hub asset)
	// Trade 2: Buy 5000 HDX with DOT (opposing: DOT sells hub asset out, HDX receives hub asset)
	//
	// Using Python-computed intermediate state to isolate trade 2.

	// Python-computed pool state after trade 1 (50K HDX→DOT)
	// For trade 2: DOT is sell (asset_in), HDX is buy (asset_out)
	let asset_in_state = AssetReserveState {
		reserve: 495_160_389_163_715_130,       // DOT reserve
		hub_reserve: 5_049_115_249_061_335_511, // DOT hub_reserve
		shares: 500_000 * UNIT,
		protocol_shares: 0,
	};
	let asset_out_state = AssetReserveState {
		reserve: 10_050_000_000_000_000_000,    // HDX reserve
		hub_reserve: 9_950_248_756_218_905_472, // HDX hub_reserve
		shares: 10_000_000 * UNIT,
		protocol_shares: 0,
	};

	// Python-computed deltas after trade 1
	// DOT (now sell pool) had positive delta (hub asset entered)
	// HDX (now buy pool) had negative delta (hub asset left)
	let dot_delta = SignedBalance::Positive(49_115_249_061_335_511); // positive
	let hdx_delta = SignedBalance::Negative(49_751_243_781_094_527); // negative

	let slip = TradeSlipFees {
		asset_in_hub_reserve: 5_000_000 * UNIT, // DOT Q0
		asset_in_delta: dot_delta,
		asset_out_hub_reserve: 10_000_000 * UNIT, // HDX Q0
		asset_out_delta: hdx_delta,
		asset_in_max_slip_fee: Permill::from_percent(100),
		asset_out_max_slip_fee: Permill::from_percent(100),
	};

	let result = calculate_buy_state_changes(
		&asset_in_state,
		&asset_out_state,
		5_000 * UNIT,
		Permill::from_rational(25u32, 10000u32),
		Permill::from_rational(5u32, 10000u32),
		Permill::zero(),
		Some(&slip),
	)
	.unwrap();

	// Python values for trade 2:
	let py_sell_quantity: u128 = 494_189_881_306_675;
	let py_delta_hub_in: u128 = 5_034_194_721_745_323;
	let py_d_net: u128 = 4_965_255_931_944_712;

	// Buy inversion with opposing deltas: multi-step rounding → UNIT/1000 tolerance
	let tolerance: u128 = UNIT / 1000;

	assert_within_tolerance(
		*result.asset_in.delta_reserve,
		py_sell_quantity,
		tolerance,
		"S9 sell_quantity",
	);
	assert_within_tolerance(
		*result.asset_in.delta_hub_reserve,
		py_delta_hub_in,
		tolerance,
		"S9 delta_hub_in",
	);
	assert_within_tolerance(*result.asset_out.delta_hub_reserve, py_d_net, tolerance, "S9 D_net");

	// Forward check: selling the computed DOT should yield ≈5000 HDX
	let forward = calculate_sell_state_changes(
		&asset_in_state,
		&asset_out_state,
		*result.asset_in.delta_reserve,
		Permill::from_rational(25u32, 10000u32),
		Permill::from_rational(5u32, 10000u32),
		Permill::zero(),
		Some(&slip),
	)
	.unwrap();

	let fwd_diff = (*forward.asset_out.delta_reserve).abs_diff(5_000 * UNIT);
	assert!(
		fwd_diff <= UNIT / 1000,
		"Forward check: sell {} DOT should give ≈5000 HDX, got {} diff {}",
		*result.asset_in.delta_reserve,
		*forward.asset_out.delta_reserve,
		fwd_diff
	);

	// Behavioral: opposing flow should cost LESS than same-direction cumulative
	// Compare against buying 5000 HDX with same-direction deltas
	let slip_same_dir = TradeSlipFees {
		asset_in_hub_reserve: 5_000_000 * UNIT,
		asset_in_delta: dot_delta.negate(), // flip to same direction (negative = hub asset left)
		asset_out_hub_reserve: 10_000_000 * UNIT,
		asset_out_delta: hdx_delta.negate(), // flip to same direction (positive = hub asset entered)
		asset_in_max_slip_fee: Permill::from_percent(100),
		asset_out_max_slip_fee: Permill::from_percent(100),
	};
	let same_dir = calculate_buy_state_changes(
		&asset_in_state,
		&asset_out_state,
		5_000 * UNIT,
		Permill::from_rational(25u32, 10000u32),
		Permill::from_rational(5u32, 10000u32),
		Permill::zero(),
		Some(&slip_same_dir),
	)
	.unwrap();

	assert!(
		*result.asset_in.delta_reserve < *same_dir.asset_in.delta_reserve,
		"Opposing flow should cost less than same-direction: {} < {}",
		*result.asset_in.delta_reserve,
		*same_dir.asset_in.delta_reserve
	);
}

// ========== Multi-trade sequence tests ==========
// A 3-asset omnipool (HDX, DOT, ETH) with 12 mixed trades executed in two different
// orders, verifying path dependence and invariant preservation.

/// Pool state for one asset, tracking reserve, hub_reserve, Q0, and cumulative delta.
#[derive(Clone, Debug)]
struct PoolAsset {
	reserve: Balance,
	hub_reserve: Balance,
	q0: Balance,          // hub asset at block start (fixed for the block)
	delta: SignedBalance, // cumulative intra-block hub asset delta
	shares: Balance,
}

impl PoolAsset {
	fn state(&self) -> AssetReserveState<Balance> {
		AssetReserveState {
			reserve: self.reserve,
			hub_reserve: self.hub_reserve,
			shares: self.shares,
			protocol_shares: 0,
		}
	}
}

/// Execute a sell trade between two assets and update pool states + deltas.
/// Returns (tokens_out, protocol_fee_bundled).
fn exec_sell(
	sell_asset: &mut PoolAsset,
	buy_asset: &mut PoolAsset,
	amount: Balance,
	asset_fee: Permill,
	protocol_fee: Permill,
) -> (Balance, Balance) {
	let slip = TradeSlipFees {
		asset_in_hub_reserve: sell_asset.q0,
		asset_in_delta: sell_asset.delta,
		asset_out_hub_reserve: buy_asset.q0,
		asset_out_delta: buy_asset.delta,
		asset_in_max_slip_fee: Permill::from_percent(100),
		asset_out_max_slip_fee: Permill::from_percent(100),
	};

	let r = calculate_sell_state_changes(
		&sell_asset.state(),
		&buy_asset.state(),
		amount,
		asset_fee,
		protocol_fee,
		Permill::zero(),
		Some(&slip),
	)
	.expect("sell failed");

	// Update sell pool
	sell_asset.reserve += *r.asset_in.delta_reserve;
	sell_asset.hub_reserve -= *r.asset_in.delta_hub_reserve;
	sell_asset.delta = sell_asset
		.delta
		.checked_add(SignedBalance::Negative(*r.asset_in.delta_hub_reserve))
		.unwrap(); // hub asset left

	// Update buy pool
	buy_asset.reserve -= *r.asset_out.delta_reserve;
	buy_asset.hub_reserve += *r.asset_out.delta_hub_reserve;
	buy_asset.delta = buy_asset
		.delta
		.checked_add(SignedBalance::Positive(*r.asset_out.delta_hub_reserve))
		.unwrap(); // D_net entered

	(*r.asset_out.delta_reserve, r.fee.protocol_fee)
}

/// Execute a buy trade between two assets and update pool states + deltas.
/// Returns (tokens_in_cost, protocol_fee_bundled).
fn exec_buy(
	sell_asset: &mut PoolAsset,
	buy_asset: &mut PoolAsset,
	amount: Balance,
	asset_fee: Permill,
	protocol_fee: Permill,
) -> (Balance, Balance) {
	let slip = TradeSlipFees {
		asset_in_hub_reserve: sell_asset.q0,
		asset_in_delta: sell_asset.delta,
		asset_out_hub_reserve: buy_asset.q0,
		asset_out_delta: buy_asset.delta,
		asset_in_max_slip_fee: Permill::from_percent(100),
		asset_out_max_slip_fee: Permill::from_percent(100),
	};

	let r = calculate_buy_state_changes(
		&sell_asset.state(),
		&buy_asset.state(),
		amount,
		asset_fee,
		protocol_fee,
		Permill::zero(),
		Some(&slip),
	)
	.expect("buy failed");

	// Update sell pool: use forward-computed values from the result
	sell_asset.reserve += *r.asset_in.delta_reserve;
	sell_asset.hub_reserve -= *r.asset_in.delta_hub_reserve;
	sell_asset.delta = sell_asset
		.delta
		.checked_add(SignedBalance::Negative(*r.asset_in.delta_hub_reserve))
		.unwrap();

	// Update buy pool
	buy_asset.reserve -= *r.asset_out.delta_reserve;
	buy_asset.hub_reserve += *r.asset_out.delta_hub_reserve;
	buy_asset.delta = buy_asset
		.delta
		.checked_add(SignedBalance::Positive(*r.asset_out.delta_hub_reserve))
		.unwrap();

	(*r.asset_in.delta_reserve, r.fee.protocol_fee)
}

/// Execute a sell-hub-asset-for-token trade and update pool state + delta.
/// Returns (tokens_out, slip_fee).
fn exec_sell_hub(buy_asset: &mut PoolAsset, hub_amount: Balance, asset_fee: Permill) -> (Balance, Balance) {
	let slip = HubTradeSlipFees {
		asset_hub_reserve: buy_asset.q0,
		asset_delta: buy_asset.delta,
		max_slip_fee: Permill::from_percent(100),
	};

	let r = calculate_sell_hub_state_changes(&buy_asset.state(), hub_amount, asset_fee, Some(&slip))
		.expect("sell_hub failed");

	// Only D_net (effective hub) enters the pool; slip fee goes to treasury
	let d_net = *r.asset.delta_hub_reserve - r.fee.protocol_fee;
	buy_asset.reserve -= *r.asset.delta_reserve;
	buy_asset.hub_reserve += d_net;
	buy_asset.delta = buy_asset.delta.checked_add(SignedBalance::Positive(d_net)).unwrap(); // D_net entered

	(*r.asset.delta_reserve, r.fee.protocol_fee)
}

fn make_pools() -> (PoolAsset, PoolAsset, PoolAsset) {
	let hdx = PoolAsset {
		reserve: 10_000_000 * UNIT,
		hub_reserve: 10_000_000 * UNIT,
		q0: 10_000_000 * UNIT,
		delta: SignedBalance::zero(),
		shares: 10_000_000 * UNIT,
	};
	let dot = PoolAsset {
		reserve: 500_000 * UNIT,
		hub_reserve: 5_000_000 * UNIT,
		q0: 5_000_000 * UNIT,
		delta: SignedBalance::zero(),
		shares: 500_000 * UNIT,
	};
	let eth = PoolAsset {
		reserve: 200_000 * UNIT,
		hub_reserve: 8_000_000 * UNIT,
		q0: 8_000_000 * UNIT,
		delta: SignedBalance::zero(),
		shares: 200_000 * UNIT,
	};
	(hdx, dot, eth)
}

const AF: Permill = Permill::from_parts(2500); // 0.25%
const PF: Permill = Permill::from_parts(500); // 0.05%

/// Snapshot of final state after a trade sequence, for comparison.
#[derive(Debug)]
struct SequenceResult {
	hdx_reserve: Balance,
	hdx_hub: Balance,
	hdx_delta: SignedBalance,
	dot_reserve: Balance,
	dot_hub: Balance,
	dot_delta: SignedBalance,
	eth_reserve: Balance,
	eth_hub: Balance,
	eth_delta: SignedBalance,
	total_protocol_fees: Balance,
	trade_outputs: Vec<Balance>, // output of each trade (tokens_out or tokens_in_cost)
	trade_fees: Vec<Balance>,    // per-trade protocol fees (for cross-validation)
}

fn snapshot(
	hdx: &PoolAsset,
	dot: &PoolAsset,
	eth: &PoolAsset,
	fees: Vec<Balance>,
	outputs: Vec<Balance>,
) -> SequenceResult {
	SequenceResult {
		hdx_reserve: hdx.reserve,
		hdx_hub: hdx.hub_reserve,
		hdx_delta: hdx.delta,
		dot_reserve: dot.reserve,
		dot_hub: dot.hub_reserve,
		dot_delta: dot.delta,
		eth_reserve: eth.reserve,
		eth_hub: eth.hub_reserve,
		eth_delta: eth.delta,
		total_protocol_fees: fees.iter().sum(),
		trade_outputs: outputs,
		trade_fees: fees,
	}
}

/// Run the "Order A" trade sequence and return the snapshot.
fn run_order_a() -> SequenceResult {
	let (mut hdx, mut dot, mut eth) = make_pools();
	let mut fees = Vec::new();
	let mut outputs = Vec::new();

	// Trade 1: Sell 50K HDX → DOT (establishes deltas)
	let (out, fee) = exec_sell(&mut hdx, &mut dot, 50_000 * UNIT, AF, PF);
	fees.push(fee);
	outputs.push(out);

	// Trade 2: Sell 30K HDX → ETH (same direction on HDX, fresh on ETH)
	let (out, fee) = exec_sell(&mut hdx, &mut eth, 30_000 * UNIT, AF, PF);
	fees.push(fee);
	outputs.push(out);

	// Trade 3: Sell 2K DOT → HDX (opposing on both DOT and HDX)
	let (out, fee) = exec_sell(&mut dot, &mut hdx, 2_000 * UNIT, AF, PF);
	fees.push(fee);
	outputs.push(out);

	// Trade 4: Buy 500 DOT with HDX (buy-specified, same direction as trade 1)
	let (cost, fee) = exec_buy(&mut hdx, &mut dot, 500 * UNIT, AF, PF);
	fees.push(fee);
	outputs.push(cost);

	// Trade 5: Sell 1K ETH → DOT (unrelated pair, new direction)
	let (out, fee) = exec_sell(&mut eth, &mut dot, 1_000 * UNIT, AF, PF);
	fees.push(fee);
	outputs.push(out);

	// Trade 6: Sell 5K hub asset → ETH (hub trade, buy-side only)
	let (out, fee) = exec_sell_hub(&mut eth, 5_000 * UNIT, AF);
	fees.push(fee);
	outputs.push(out);

	// Trade 7: Sell 100K HDX → DOT (large trade, high cumulative)
	let (out, fee) = exec_sell(&mut hdx, &mut dot, 100_000 * UNIT, AF, PF);
	fees.push(fee);
	outputs.push(out);

	// Trade 8: Buy 1000 ETH with HDX (buy-specified on fresh-ish pair)
	let (cost, fee) = exec_buy(&mut hdx, &mut eth, 1_000 * UNIT, AF, PF);
	fees.push(fee);
	outputs.push(cost);

	// Trade 9: Sell 10K DOT → ETH (DOT→ETH, both have existing deltas)
	let (out, fee) = exec_sell(&mut dot, &mut eth, 10_000 * UNIT, AF, PF);
	fees.push(fee);
	outputs.push(out);

	// Trade 10: Sell 5K DOT → HDX (opposing on HDX which lost a lot of hub asset)
	let (out, fee) = exec_sell(&mut dot, &mut hdx, 5_000 * UNIT, AF, PF);
	fees.push(fee);
	outputs.push(out);

	// Trade 11: Buy 200 DOT with ETH (buy-specified, cross pair)
	let (cost, fee) = exec_buy(&mut eth, &mut dot, 200 * UNIT, AF, PF);
	fees.push(fee);
	outputs.push(cost);

	// Trade 12: Sell 20K HDX → ETH (final trade, heavy cumulative on HDX)
	let (out, fee) = exec_sell(&mut hdx, &mut eth, 20_000 * UNIT, AF, PF);
	fees.push(fee);
	outputs.push(out);

	snapshot(&hdx, &dot, &eth, fees, outputs)
}

/// Run "Order B" — same trades but reordered to test path dependence.
/// We interleave opposing trades earlier and delay large same-direction trades.
fn run_order_b() -> SequenceResult {
	let (mut hdx, mut dot, mut eth) = make_pools();
	let mut fees = Vec::new();
	let mut outputs = Vec::new();

	// Trade 1: Sell 2K DOT → HDX (was trade 3 in A — now first, fresh deltas)
	let (out, fee) = exec_sell(&mut dot, &mut hdx, 2_000 * UNIT, AF, PF);
	fees.push(fee);
	outputs.push(out);

	// Trade 2: Sell 1K ETH → DOT (was trade 5 — now early, builds ETH delta)
	let (out, fee) = exec_sell(&mut eth, &mut dot, 1_000 * UNIT, AF, PF);
	fees.push(fee);
	outputs.push(out);

	// Trade 3: Sell 50K HDX → DOT (was trade 1 — now HDX has positive buy delta from trade 1)
	let (out, fee) = exec_sell(&mut hdx, &mut dot, 50_000 * UNIT, AF, PF);
	fees.push(fee);
	outputs.push(out);

	// Trade 4: Sell 5K hub asset → ETH (was trade 6)
	let (out, fee) = exec_sell_hub(&mut eth, 5_000 * UNIT, AF);
	fees.push(fee);
	outputs.push(out);

	// Trade 5: Buy 500 DOT with HDX (was trade 4)
	let (cost, fee) = exec_buy(&mut hdx, &mut dot, 500 * UNIT, AF, PF);
	fees.push(fee);
	outputs.push(cost);

	// Trade 6: Sell 30K HDX → ETH (was trade 2)
	let (out, fee) = exec_sell(&mut hdx, &mut eth, 30_000 * UNIT, AF, PF);
	fees.push(fee);
	outputs.push(out);

	// Trade 7: Sell 5K DOT → HDX (was trade 10 — opposing earlier)
	let (out, fee) = exec_sell(&mut dot, &mut hdx, 5_000 * UNIT, AF, PF);
	fees.push(fee);
	outputs.push(out);

	// Trade 8: Sell 10K DOT → ETH (was trade 9)
	let (out, fee) = exec_sell(&mut dot, &mut eth, 10_000 * UNIT, AF, PF);
	fees.push(fee);
	outputs.push(out);

	// Trade 9: Sell 100K HDX → DOT (was trade 7 — large trade now later)
	let (out, fee) = exec_sell(&mut hdx, &mut dot, 100_000 * UNIT, AF, PF);
	fees.push(fee);
	outputs.push(out);

	// Trade 10: Buy 1000 ETH with HDX (was trade 8)
	let (cost, fee) = exec_buy(&mut hdx, &mut eth, 1_000 * UNIT, AF, PF);
	fees.push(fee);
	outputs.push(cost);

	// Trade 11: Buy 200 DOT with ETH (was trade 11)
	let (cost, fee) = exec_buy(&mut eth, &mut dot, 200 * UNIT, AF, PF);
	fees.push(fee);
	outputs.push(cost);

	// Trade 12: Sell 20K HDX → ETH (was trade 12)
	let (out, fee) = exec_sell(&mut hdx, &mut eth, 20_000 * UNIT, AF, PF);
	fees.push(fee);
	outputs.push(out);

	snapshot(&hdx, &dot, &eth, fees, outputs)
}

#[test]
fn multi_trade_sequence_order_a() {
	let result = run_order_a();

	// All 12 trades should produce non-zero output
	assert_eq!(result.trade_outputs.len(), 12);
	for (i, &out) in result.trade_outputs.iter().enumerate() {
		assert!(out > 0, "Trade {} produced zero output", i + 1);
	}

	// Total protocol fees should be substantial (slip fees + protocol fees from 12 trades)
	assert!(result.total_protocol_fees > 0, "Total protocol fees should be positive");

	// Invariant: for each asset, hub_reserve should equal Q0 + delta
	// (hub_reserve = starting_hub_reserve + net hub asset movement, and delta tracks that net movement)
	let check_hub_delta = |name: &str, hub: Balance, q0: Balance, delta: SignedBalance| {
		let expected = delta.add_to_unsigned(q0).expect("delta + q0 should not underflow");
		// The hub_reserve tracks actual pool state; delta tracks hub asset movement at the pool level.
		// Protocol fees are burned (removed from system) so hub_reserve = Q0 + delta is only
		// approximate — the delta reflects D_net (what actually entered the pool), not the full
		// delta_hub_reserve_in. The relationship is exact per construction.
		assert_eq!(hub, expected, "{name} hub_reserve vs Q0+delta mismatch");
	};
	check_hub_delta("HDX", result.hdx_hub, 10_000_000 * UNIT, result.hdx_delta);
	check_hub_delta("DOT", result.dot_hub, 5_000_000 * UNIT, result.dot_delta);
	check_hub_delta("ETH", result.eth_hub, 8_000_000 * UNIT, result.eth_delta);
}

#[test]
fn multi_trade_sequence_order_b() {
	let result = run_order_b();

	// Same basic checks
	assert_eq!(result.trade_outputs.len(), 12);
	for (i, &out) in result.trade_outputs.iter().enumerate() {
		assert!(out > 0, "Trade {} produced zero output", i + 1);
	}
	assert!(result.total_protocol_fees > 0);

	// Hub-delta invariants
	let check_hub_delta = |name: &str, hub: Balance, q0: Balance, delta: SignedBalance| {
		let expected = delta.add_to_unsigned(q0).expect("delta + q0 should not underflow");
		assert_eq!(hub, expected, "{name} hub_reserve vs Q0+delta mismatch");
	};
	check_hub_delta("HDX", result.hdx_hub, 10_000_000 * UNIT, result.hdx_delta);
	check_hub_delta("DOT", result.dot_hub, 5_000_000 * UNIT, result.dot_delta);
	check_hub_delta("ETH", result.eth_hub, 8_000_000 * UNIT, result.eth_delta);
}

#[test]
fn multi_trade_sequence_path_dependence() {
	let a = run_order_a();
	let b = run_order_b();

	// Path dependence: same trades in different order should produce different results
	// because slip fees depend on cumulative intra-block deltas.
	assert_ne!(
		a.hdx_reserve, b.hdx_reserve,
		"HDX reserve should differ between orders (path dependence)"
	);
	assert_ne!(
		a.dot_reserve, b.dot_reserve,
		"DOT reserve should differ between orders (path dependence)"
	);
	assert_ne!(
		a.eth_reserve, b.eth_reserve,
		"ETH reserve should differ between orders (path dependence)"
	);

	// Deltas should also differ (different cumulative paths → different slip deductions)
	assert_ne!(a.hdx_delta, b.hdx_delta, "HDX delta should differ between orders");

	// Both sequences should collect substantial protocol fees
	assert!(
		a.total_protocol_fees > 100 * UNIT,
		"Order A should collect meaningful fees"
	);
	assert!(
		b.total_protocol_fees > 100 * UNIT,
		"Order B should collect meaningful fees"
	);

	// The total fees should differ (slip amounts are path-dependent)
	assert_ne!(
		a.total_protocol_fees, b.total_protocol_fees,
		"Total fees should differ between orders (path dependence)"
	);
}

// Cross-validation against Python reference implementation.
// Python values from test_slip_fee_cross_validation.py (hub_mint_pct=0, slip_factor=1.0).
// Each trade accumulates deltas sequentially, so small rounding differences compound.
// We use a tolerance of ±10 per trade (generous for 12-step sequences).

const MULTI_TRADE_TOLERANCE: u128 = 10;

#[test]
fn multi_trade_cross_validation_order_a() {
	let result = run_order_a();

	// Python-computed per-trade outputs (tokens_out or input_cost)
	let py_outputs: [u128; 12] = [
		4_839_610_836_284_869,  // trade 1: sell 50K HDX→DOT
		726_882_117_540_707,    // trade 2: sell 30K HDX→ETH
		20_295_462_425_632_054, // trade 3: sell 2K DOT→HDX
		5_209_737_707_659_164,  // trade 4: buy 500 DOT w/ HDX
		3_851_018_736_816_717,  // trade 5: sell 1K ETH→DOT
		124_857_762_387_519,    // trade 6: sell 5K hub asset→ETH
		8_843_311_999_565_970,  // trade 7: sell 100K HDX→DOT
		42_848_093_783_104_215, // trade 8: buy 1K ETH w/ HDX
		2_478_611_431_987_756,  // trade 9: sell 10K DOT→ETH
		51_498_977_618_451_029, // trade 10: sell 5K DOT→HDX
		49_672_050_544_432,     // trade 11: buy 200 DOT w/ ETH
		448_773_917_335_286,    // trade 12: sell 20K HDX→ETH
	];

	// Python-computed per-trade protocol fees
	let py_fees: [u128; 12] = [
		758_441_215_438_260,   // trade 1
		359_090_262_918_433,   // trade 2
		246_170_277_207_342,   // trade 3
		70_246_965_116_778,    // trade 4
		656_284_599_610_825,   // trade 5
		3_650_650_907_736,     // trade 6
		4_806_685_157_194_824, // trade 7
		1_052_324_498_562_266, // trade 8
		3_070_795_510_967_910, // trade 9
		920_374_676_524_221,   // trade 10
		40_010_274_806_956,    // trade 11
		706_686_327_115_182,   // trade 12
	];

	for i in 0..12 {
		assert_within_tolerance(
			result.trade_outputs[i],
			py_outputs[i],
			MULTI_TRADE_TOLERANCE,
			&format!("Order A trade {} output", i + 1),
		);
		assert_within_tolerance(
			result.trade_fees[i],
			py_fees[i],
			MULTI_TRADE_TOLERANCE,
			&format!("Order A trade {} protocol_fee", i + 1),
		);
	}
}

#[test]
fn multi_trade_cross_validation_order_b() {
	let result = run_order_b();

	// Python-computed per-trade outputs
	let py_outputs: [u128; 12] = [
		19_702_956_005_166_758, // trade 1: sell 2K DOT→HDX
		3_933_234_564_918_534,  // trade 2: sell 1K ETH→DOT
		4_811_914_373_078_129,  // trade 3: sell 50K HDX→DOT
		125_308_889_078_455,    // trade 4: sell 5K hub asset→ETH
		5_288_097_354_767_135,  // trade 5: buy 500 DOT w/ HDX
		738_612_284_018_721,    // trade 6: sell 30K HDX→ETH
		50_914_925_986_396_112, // trade 7: sell 5K DOT→HDX
		2_374_540_494_899_033,  // trade 8: sell 10K DOT→ETH
		9_797_612_054_639_846,  // trade 9: sell 100K HDX→DOT
		43_774_201_146_126_089, // trade 10: buy 1K ETH w/ HDX
		49_998_386_591_137,     // trade 11: buy 200 DOT w/ ETH
		449_113_715_269_515,    // trade 12: sell 20K HDX→ETH
	];

	// Python-computed per-trade protocol fees
	let py_fees: [u128; 12] = [
		128_889_179_507_245,   // trade 1
		373_946_590_777_168,   // trade 2
		856_246_099_313_038,   // trade 3
		21_845_653_199_084,    // trade 4
		97_429_312_723_568,    // trade 5
		229_155_617_738_488,   // trade 6
		329_833_183_704_199,   // trade 7
		2_685_590_984_124_158, // trade 8
		1_595_553_139_046_860, // trade 9
		1_379_836_815_405_026, // trade 10
		43_391_099_640_944,    // trade 11
		701_758_922_337_940,   // trade 12
	];

	for i in 0..12 {
		assert_within_tolerance(
			result.trade_outputs[i],
			py_outputs[i],
			MULTI_TRADE_TOLERANCE,
			&format!("Order B trade {} output", i + 1),
		);
		assert_within_tolerance(
			result.trade_fees[i],
			py_fees[i],
			MULTI_TRADE_TOLERANCE,
			&format!("Order B trade {} protocol_fee", i + 1),
		);
	}
}

// ── Cross-validation: sell/buy LRNA (hub asset) ────────────────────────

#[test]
fn cross_validate_sell_lrna_for_dot_fresh_block() {
	// Sell 10K LRNA → DOT, fresh block (no prior delta).
	// Hub trades have no sell-side slip and no protocol (LRNA) fee — only buy-side slip + asset fee.
	let asset_out_state = AssetReserveState {
		reserve: 500_000 * UNIT,
		hub_reserve: 5_000_000 * UNIT,
		shares: 500_000 * UNIT,
		protocol_shares: 0,
	};

	let slip = HubTradeSlipFees {
		asset_hub_reserve: 5_000_000 * UNIT,
		asset_delta: SignedBalance::zero(),
		max_slip_fee: Permill::from_percent(100),
	};

	let r = calculate_sell_hub_state_changes(
		&asset_out_state,
		10_000 * UNIT,
		Permill::from_rational(25u32, 10000u32), // 0.25%
		Some(&slip),
	)
	.unwrap();

	// Python reference values (lrna_mint_pct=0, slip_factor=1.0):
	let py_tokens_out: u128 = 993_525_896_414_342;
	let py_slip_buy: u128 = 19_960_079_840_319;
	let py_asset_fee: u128 = 2_490_039_840_637;
	let py_d_net: u128 = 9_980_039_920_159_680;

	assert_within_one(*r.asset.delta_reserve, py_tokens_out, "sell_lrna fresh: tokens_out");
	assert_within_one(r.fee.protocol_fee, py_slip_buy, "sell_lrna fresh: slip_buy");
	assert_within_one(r.fee.asset_fee, py_asset_fee, "sell_lrna fresh: asset_fee");
	assert_within_tolerance(
		*r.asset.delta_hub_reserve,
		py_d_net + py_slip_buy,
		2,
		"sell_lrna fresh: D_gross",
	);
}

#[test]
fn cross_validate_buy_dot_with_lrna_fresh_block() {
	// Buy 1000 DOT with LRNA, fresh block (no prior delta).
	let asset_out_state = AssetReserveState {
		reserve: 500_000 * UNIT,
		hub_reserve: 5_000_000 * UNIT,
		shares: 500_000 * UNIT,
		protocol_shares: 0,
	};

	let slip = HubTradeSlipFees {
		asset_hub_reserve: 5_000_000 * UNIT,
		asset_delta: SignedBalance::zero(),
		max_slip_fee: Permill::from_percent(100),
	};

	let r = calculate_buy_for_hub_asset_state_changes(
		&asset_out_state,
		1000 * UNIT,
		Permill::from_rational(25u32, 10000u32),
		Some(&slip),
	)
	.unwrap();

	// Python reference values:
	let py_lrna_cost: u128 = 10_065_425_264_217_413;
	let py_slip_buy: u128 = 20_221_848_848_251;
	let py_d_net: u128 = 10_045_203_415_369_161;
	let py_asset_fee: u128 = 2_506_265_664_160;

	let d_net = *r.asset.delta_hub_reserve - r.fee.protocol_fee;

	assert_within_tolerance(
		*r.asset.delta_hub_reserve,
		py_lrna_cost,
		2,
		"buy_dot_lrna fresh: D_gross (lrna_cost)",
	);
	assert_within_one(r.fee.protocol_fee, py_slip_buy, "buy_dot_lrna fresh: slip_buy");
	assert_within_one(r.fee.asset_fee, py_asset_fee, "buy_dot_lrna fresh: asset_fee");
	assert_within_tolerance(d_net, py_d_net, 2, "buy_dot_lrna fresh: D_net");
}

#[test]
fn cross_validate_sell_lrna_for_dot_with_prior_delta() {
	// Trade 1: Sell 50K HDX → DOT (builds positive delta on DOT).
	// Trade 2: Sell 10K LRNA → DOT (hub trade with prior positive delta → higher slip).
	//
	// Using Python-computed intermediate DOT state after trade 1.
	let dot_delta = SignedBalance::Positive(48_992_802_565_656_267);

	let dot_state = AssetReserveState {
		reserve: 495_160_389_163_715_130,
		hub_reserve: 5_048_992_802_565_656_267,
		shares: 500_000 * UNIT,
		protocol_shares: 0,
	};

	let slip = HubTradeSlipFees {
		asset_hub_reserve: 5_000_000 * UNIT, // Q0 at block start
		asset_delta: dot_delta,
		max_slip_fee: Permill::from_percent(100),
	};

	let r = calculate_sell_hub_state_changes(
		&dot_state,
		10_000 * UNIT,
		Permill::from_rational(25u32, 10000u32),
		Some(&slip),
	)
	.unwrap();

	// Python reference values:
	let py_tokens_out: u128 = 964_963_067_758_208;
	let py_slip_buy: u128 = 116_609_777_613_714;
	let py_d_net: u128 = 9_883_390_222_386_285;

	assert_within_one(*r.asset.delta_reserve, py_tokens_out, "sell_lrna delta: tokens_out");
	assert_within_one(r.fee.protocol_fee, py_slip_buy, "sell_lrna delta: slip_buy");
	assert_within_tolerance(
		*r.asset.delta_hub_reserve,
		py_d_net + py_slip_buy,
		2,
		"sell_lrna delta: D_gross",
	);

	// Slip with prior positive delta should be higher than fresh block
	let fresh_slip = HubTradeSlipFees {
		asset_hub_reserve: 5_000_000 * UNIT,
		asset_delta: SignedBalance::zero(),
		max_slip_fee: Permill::from_percent(100),
	};
	let r_fresh = calculate_sell_hub_state_changes(
		&dot_state,
		10_000 * UNIT,
		Permill::from_rational(25u32, 10000u32),
		Some(&fresh_slip),
	)
	.unwrap();

	assert!(
		r.fee.protocol_fee > r_fresh.fee.protocol_fee,
		"Prior positive delta should increase sell_hub slip: {} > {}",
		r.fee.protocol_fee,
		r_fresh.fee.protocol_fee
	);
}

#[test]
fn cross_validate_buy_dot_with_lrna_with_prior_delta() {
	// Trade 1: Sell 50K HDX → DOT (builds positive delta on DOT).
	// Trade 2: Buy 1000 DOT with LRNA (hub trade with prior positive delta → higher cost).
	//
	// Using Python-computed intermediate DOT state after trade 1.
	let dot_delta = SignedBalance::Positive(48_992_802_565_656_267);

	let dot_state = AssetReserveState {
		reserve: 495_160_389_163_715_130,
		hub_reserve: 5_048_992_802_565_656_267,
		shares: 500_000 * UNIT,
		protocol_shares: 0,
	};

	let slip = HubTradeSlipFees {
		asset_hub_reserve: 5_000_000 * UNIT,
		asset_delta: dot_delta,
		max_slip_fee: Permill::from_percent(100),
	};

	let r = calculate_buy_for_hub_asset_state_changes(
		&dot_state,
		1000 * UNIT,
		Permill::from_rational(25u32, 10000u32),
		Some(&slip),
	)
	.unwrap();

	// Python reference values:
	let py_lrna_cost: u128 = 10_364_574_387_995_192;
	let py_slip_buy: u128 = 121_599_227_545_144;
	let py_d_net: u128 = 10_242_975_160_450_047;

	let d_net = *r.asset.delta_hub_reserve - r.fee.protocol_fee;

	assert_within_tolerance(
		*r.asset.delta_hub_reserve,
		py_lrna_cost,
		2,
		"buy_dot_lrna delta: D_gross (lrna_cost)",
	);
	assert_within_one(r.fee.protocol_fee, py_slip_buy, "buy_dot_lrna delta: slip_buy");
	assert_within_tolerance(d_net, py_d_net, 2, "buy_dot_lrna delta: D_net");

	// With prior positive delta, cost should be higher than fresh block
	let r_fresh = calculate_buy_for_hub_asset_state_changes(
		&dot_state,
		1000 * UNIT,
		Permill::from_rational(25u32, 10000u32),
		Some(&HubTradeSlipFees {
			asset_hub_reserve: 5_000_000 * UNIT,
			asset_delta: SignedBalance::zero(),
			max_slip_fee: Permill::from_percent(100),
		}),
	)
	.unwrap();

	assert!(
		*r.asset.delta_hub_reserve > *r_fresh.asset.delta_hub_reserve,
		"Prior positive delta should increase buy_hub cost: {} > {}",
		*r.asset.delta_hub_reserve,
		*r_fresh.asset.delta_hub_reserve
	);
}

// Slip-fee cap inversion round-trip tests (#1412).
// Invariant: in `calculate_buy_state_changes`, `forward(invert(d_net)) >= d_net`
// (pool never under-funded) across all cap-fire regimes, with bounded overshoot.

// Empirical worst case observed in the sweep is +3; +5 leaves margin without
// hiding real regressions. Pool safety (`d_net_actual >= d_net_target`) is strict.
const MAX_OVERSHOOT: Balance = 5;

fn buy_d_net(out_state: &AssetReserveState<Balance>, amount: Balance, asset_fee: Permill) -> Balance {
	let reserve_no_fee = (Permill::from_percent(100) - asset_fee).mul_floor(out_state.reserve);
	out_state.hub_reserve * amount / (reserve_no_fee - amount) + 1
}

fn assert_buy_round_trip(
	in_state: &AssetReserveState<Balance>,
	out_state: &AssetReserveState<Balance>,
	amount: Balance,
	asset_fee: Permill,
	protocol_fee: Permill,
	burn_fee: Permill,
	slip: Option<&TradeSlipFees>,
) {
	let state_changes =
		calculate_buy_state_changes(in_state, out_state, amount, asset_fee, protocol_fee, burn_fee, slip)
			.expect("calculate_buy_state_changes should succeed");

	let delta_hub_in = match state_changes.asset_in.delta_hub_reserve {
		BalanceUpdate::Decrease(v) => v,
		_ => panic!("expected Decrease for asset_in hub reserve"),
	};
	let total_pf = state_changes.fee.protocol_fee;

	let d_net_expected = buy_d_net(out_state, amount, asset_fee);
	let d_net_actual = delta_hub_in
		.checked_sub(total_pf)
		.expect("delta_hub_in must be >= total_pf");

	assert!(
		d_net_actual >= d_net_expected,
		"pool UNDERFUNDED: hub_in={delta_hub_in} total_pf={total_pf} d_net_actual={d_net_actual} < d_net_target={d_net_expected}",
	);
	let overshoot = d_net_actual - d_net_expected;
	assert!(
		overshoot <= MAX_OVERSHOOT,
		"over-charged by {overshoot} (limit {MAX_OVERSHOOT}): hub_in={delta_hub_in} total_pf={total_pf} d_net_actual={d_net_actual} d_net_target={d_net_expected}",
	);
}

#[test]
fn calculate_buy_should_round_trip_when_no_slip_cap_fires() {
	let asset_in_state = AssetReserveState {
		reserve: 100_000_000 * UNIT,
		hub_reserve: 100_000_000 * UNIT,
		shares: 100_000_000 * UNIT,
		protocol_shares: 0u128,
	};
	let asset_out_state = AssetReserveState {
		reserve: 100_000_000 * UNIT,
		hub_reserve: 100_000_000 * UNIT,
		shares: 100_000_000 * UNIT,
		protocol_shares: 0u128,
	};
	let slip = TradeSlipFees {
		asset_in_hub_reserve: asset_in_state.hub_reserve,
		asset_in_delta: SignedBalance::zero(),
		asset_out_hub_reserve: asset_out_state.hub_reserve,
		asset_out_delta: SignedBalance::zero(),
		asset_in_max_slip_fee: Permill::from_percent(1),
		asset_out_max_slip_fee: Permill::from_percent(1),
	};
	assert_buy_round_trip(
		&asset_in_state,
		&asset_out_state,
		20_000 * UNIT,
		Permill::zero(),
		Permill::zero(),
		Permill::zero(),
		Some(&slip),
	);
}

#[test]
fn calculate_buy_should_round_trip_when_cap_fires_on_buy_side_only() {
	let asset_in_state = AssetReserveState {
		reserve: 100_000_000 * UNIT,
		hub_reserve: 100_000_000 * UNIT,
		shares: 100_000_000 * UNIT,
		protocol_shares: 0u128,
	};
	let asset_out_state = AssetReserveState {
		reserve: 1_000_000 * UNIT,
		hub_reserve: 1_000_000 * UNIT,
		shares: 1_000_000 * UNIT,
		protocol_shares: 0u128,
	};
	let slip = TradeSlipFees {
		asset_in_hub_reserve: asset_in_state.hub_reserve,
		asset_in_delta: SignedBalance::zero(),
		asset_out_hub_reserve: asset_out_state.hub_reserve,
		asset_out_delta: SignedBalance::zero(),
		asset_in_max_slip_fee: Permill::from_percent(1),
		asset_out_max_slip_fee: Permill::from_percent(1),
	};
	assert_buy_round_trip(
		&asset_in_state,
		&asset_out_state,
		20_000 * UNIT,
		Permill::zero(),
		Permill::zero(),
		Permill::zero(),
		Some(&slip),
	);
}

#[test]
fn calculate_buy_should_round_trip_when_cap_fires_on_sell_side_only() {
	let asset_in_state = AssetReserveState {
		reserve: 1_000_000 * UNIT,
		hub_reserve: 1_000_000 * UNIT,
		shares: 1_000_000 * UNIT,
		protocol_shares: 0u128,
	};
	let asset_out_state = AssetReserveState {
		reserve: 100_000_000 * UNIT,
		hub_reserve: 100_000_000 * UNIT,
		shares: 100_000_000 * UNIT,
		protocol_shares: 0u128,
	};
	let slip = TradeSlipFees {
		asset_in_hub_reserve: asset_in_state.hub_reserve,
		asset_in_delta: SignedBalance::zero(),
		asset_out_hub_reserve: asset_out_state.hub_reserve,
		asset_out_delta: SignedBalance::zero(),
		asset_in_max_slip_fee: Permill::from_percent(1),
		asset_out_max_slip_fee: Permill::from_percent(1),
	};
	assert_buy_round_trip(
		&asset_in_state,
		&asset_out_state,
		20_000 * UNIT,
		Permill::zero(),
		Permill::zero(),
		Permill::zero(),
		Some(&slip),
	);
}

#[test]
fn calculate_buy_should_round_trip_tightly_when_caps_fire_on_both_sides() {
	let asset_in_state = AssetReserveState {
		reserve: 1_000_000 * UNIT,
		hub_reserve: 1_000_000 * UNIT,
		shares: 1_000_000 * UNIT,
		protocol_shares: 0u128,
	};
	let asset_out_state = AssetReserveState {
		reserve: 1_000_000 * UNIT,
		hub_reserve: 1_000_000 * UNIT,
		shares: 1_000_000 * UNIT,
		protocol_shares: 0u128,
	};
	let slip = TradeSlipFees {
		asset_in_hub_reserve: asset_in_state.hub_reserve,
		asset_in_delta: SignedBalance::zero(),
		asset_out_hub_reserve: asset_out_state.hub_reserve,
		asset_out_delta: SignedBalance::zero(),
		asset_in_max_slip_fee: Permill::from_percent(1),
		asset_out_max_slip_fee: Permill::from_percent(1),
	};
	let amount = 20_000 * UNIT;
	assert_buy_round_trip(
		&asset_in_state,
		&asset_out_state,
		amount,
		Permill::zero(),
		Permill::zero(),
		Permill::zero(),
		Some(&slip),
	);

	// And specifically check the cap-cap regime is exactly tight (zero overshoot)
	// because both capped formulas are closed-form inverses.
	let state_changes = calculate_buy_state_changes(
		&asset_in_state,
		&asset_out_state,
		amount,
		Permill::zero(),
		Permill::zero(),
		Permill::zero(),
		Some(&slip),
	)
	.unwrap();
	let delta_hub_in = match state_changes.asset_in.delta_hub_reserve {
		BalanceUpdate::Decrease(v) => v,
		_ => unreachable!(),
	};
	let total_pf = state_changes.fee.protocol_fee;
	let d_net_actual = delta_hub_in - total_pf;
	let d_net_expected = buy_d_net(&asset_out_state, amount, Permill::zero());
	assert_eq!(
		d_net_actual, d_net_expected,
		"cap-cap regime should be tight (closed-form inverse on both sides)",
	);
}

#[test]
fn calculate_buy_should_round_trip_when_cap_fires_on_buy_side_with_protocol_fee() {
	let asset_in_state = AssetReserveState {
		reserve: 100_000_000 * UNIT,
		hub_reserve: 100_000_000 * UNIT,
		shares: 100_000_000 * UNIT,
		protocol_shares: 0u128,
	};
	let asset_out_state = AssetReserveState {
		reserve: 1_000_000 * UNIT,
		hub_reserve: 1_000_000 * UNIT,
		shares: 1_000_000 * UNIT,
		protocol_shares: 0u128,
	};
	let slip = TradeSlipFees {
		asset_in_hub_reserve: asset_in_state.hub_reserve,
		asset_in_delta: SignedBalance::zero(),
		asset_out_hub_reserve: asset_out_state.hub_reserve,
		asset_out_delta: SignedBalance::zero(),
		asset_in_max_slip_fee: Permill::from_percent(1),
		asset_out_max_slip_fee: Permill::from_percent(1),
	};
	assert_buy_round_trip(
		&asset_in_state,
		&asset_out_state,
		20_000 * UNIT,
		Permill::zero(),
		Permill::from_rational(1u32, 1000u32), // 0.1% protocol fee
		Permill::zero(),
		Some(&slip),
	);
}

#[test]
fn calculate_buy_should_round_trip_when_cap_fires_on_sell_side_with_protocol_fee() {
	let asset_in_state = AssetReserveState {
		reserve: 1_000_000 * UNIT,
		hub_reserve: 1_000_000 * UNIT,
		shares: 1_000_000 * UNIT,
		protocol_shares: 0u128,
	};
	let asset_out_state = AssetReserveState {
		reserve: 100_000_000 * UNIT,
		hub_reserve: 100_000_000 * UNIT,
		shares: 100_000_000 * UNIT,
		protocol_shares: 0u128,
	};
	let slip = TradeSlipFees {
		asset_in_hub_reserve: asset_in_state.hub_reserve,
		asset_in_delta: SignedBalance::zero(),
		asset_out_hub_reserve: asset_out_state.hub_reserve,
		asset_out_delta: SignedBalance::zero(),
		asset_in_max_slip_fee: Permill::from_percent(1),
		asset_out_max_slip_fee: Permill::from_percent(1),
	};
	assert_buy_round_trip(
		&asset_in_state,
		&asset_out_state,
		20_000 * UNIT,
		Permill::zero(),
		Permill::from_rational(1u32, 1000u32),
		Permill::zero(),
		Some(&slip),
	);
}

#[test]
fn calculate_buy_should_round_trip_when_both_caps_fire_with_all_fees() {
	let asset_in_state = AssetReserveState {
		reserve: 1_000_000 * UNIT,
		hub_reserve: 1_000_000 * UNIT,
		shares: 1_000_000 * UNIT,
		protocol_shares: 0u128,
	};
	let asset_out_state = AssetReserveState {
		reserve: 1_000_000 * UNIT,
		hub_reserve: 1_000_000 * UNIT,
		shares: 1_000_000 * UNIT,
		protocol_shares: 0u128,
	};
	let slip = TradeSlipFees {
		asset_in_hub_reserve: asset_in_state.hub_reserve,
		asset_in_delta: SignedBalance::zero(),
		asset_out_hub_reserve: asset_out_state.hub_reserve,
		asset_out_delta: SignedBalance::zero(),
		asset_in_max_slip_fee: Permill::from_percent(1),
		asset_out_max_slip_fee: Permill::from_percent(1),
	};
	assert_buy_round_trip(
		&asset_in_state,
		&asset_out_state,
		20_000 * UNIT,
		Permill::from_rational(25u32, 10_000u32), // 0.25% asset fee
		Permill::from_rational(1u32, 1000u32),    // 0.1% protocol fee
		Permill::from_percent(20),                // 20% burn fee
		Some(&slip),
	);
}

#[test]
fn calculate_buy_should_round_trip_when_caps_fire_with_positive_input_delta() {
	let asset_in_state = AssetReserveState {
		reserve: 1_000_000 * UNIT,
		hub_reserve: 1_000_000 * UNIT,
		shares: 1_000_000 * UNIT,
		protocol_shares: 0u128,
	};
	let asset_out_state = AssetReserveState {
		reserve: 1_000_000 * UNIT,
		hub_reserve: 1_000_000 * UNIT,
		shares: 1_000_000 * UNIT,
		protocol_shares: 0u128,
	};
	let slip = TradeSlipFees {
		asset_in_hub_reserve: asset_in_state.hub_reserve,
		asset_in_delta: SignedBalance::Positive(5_000 * UNIT),
		asset_out_hub_reserve: asset_out_state.hub_reserve,
		asset_out_delta: SignedBalance::zero(),
		asset_in_max_slip_fee: Permill::from_percent(1),
		asset_out_max_slip_fee: Permill::from_percent(1),
	};
	assert_buy_round_trip(
		&asset_in_state,
		&asset_out_state,
		20_000 * UNIT,
		Permill::zero(),
		Permill::zero(),
		Permill::zero(),
		Some(&slip),
	);
}

#[test]
fn calculate_buy_should_round_trip_when_caps_fire_with_negative_input_delta() {
	let asset_in_state = AssetReserveState {
		reserve: 1_000_000 * UNIT,
		hub_reserve: 1_000_000 * UNIT,
		shares: 1_000_000 * UNIT,
		protocol_shares: 0u128,
	};
	let asset_out_state = AssetReserveState {
		reserve: 1_000_000 * UNIT,
		hub_reserve: 1_000_000 * UNIT,
		shares: 1_000_000 * UNIT,
		protocol_shares: 0u128,
	};
	let slip = TradeSlipFees {
		asset_in_hub_reserve: asset_in_state.hub_reserve,
		asset_in_delta: SignedBalance::Negative(5_000 * UNIT),
		asset_out_hub_reserve: asset_out_state.hub_reserve,
		asset_out_delta: SignedBalance::zero(),
		asset_in_max_slip_fee: Permill::from_percent(1),
		asset_out_max_slip_fee: Permill::from_percent(1),
	};
	assert_buy_round_trip(
		&asset_in_state,
		&asset_out_state,
		20_000 * UNIT,
		Permill::zero(),
		Permill::zero(),
		Permill::zero(),
		Some(&slip),
	);
}

#[test]
fn calculate_buy_should_round_trip_when_caps_fire_with_positive_output_delta() {
	let asset_in_state = AssetReserveState {
		reserve: 1_000_000 * UNIT,
		hub_reserve: 1_000_000 * UNIT,
		shares: 1_000_000 * UNIT,
		protocol_shares: 0u128,
	};
	let asset_out_state = AssetReserveState {
		reserve: 1_000_000 * UNIT,
		hub_reserve: 1_000_000 * UNIT,
		shares: 1_000_000 * UNIT,
		protocol_shares: 0u128,
	};
	let slip = TradeSlipFees {
		asset_in_hub_reserve: asset_in_state.hub_reserve,
		asset_in_delta: SignedBalance::zero(),
		asset_out_hub_reserve: asset_out_state.hub_reserve,
		asset_out_delta: SignedBalance::Positive(5_000 * UNIT),
		asset_in_max_slip_fee: Permill::from_percent(1),
		asset_out_max_slip_fee: Permill::from_percent(1),
	};
	assert_buy_round_trip(
		&asset_in_state,
		&asset_out_state,
		20_000 * UNIT,
		Permill::zero(),
		Permill::zero(),
		Permill::zero(),
		Some(&slip),
	);
}

#[test]
fn calculate_buy_should_round_trip_when_rate_is_just_below_cap_threshold() {
	let asset_in_state = AssetReserveState {
		reserve: 100_000_000 * UNIT,
		hub_reserve: 100_000_000 * UNIT,
		shares: 100_000_000 * UNIT,
		protocol_shares: 0u128,
	};
	let asset_out_state = AssetReserveState {
		reserve: 100_000_000 * UNIT,
		hub_reserve: 100_000_000 * UNIT,
		shares: 100_000_000 * UNIT,
		protocol_shares: 0u128,
	};
	let slip = TradeSlipFees {
		asset_in_hub_reserve: asset_in_state.hub_reserve,
		asset_in_delta: SignedBalance::zero(),
		asset_out_hub_reserve: asset_out_state.hub_reserve,
		asset_out_delta: SignedBalance::zero(),
		asset_in_max_slip_fee: Permill::from_percent(1),
		asset_out_max_slip_fee: Permill::from_percent(1),
	};
	assert_buy_round_trip(
		&asset_in_state,
		&asset_out_state,
		500_000 * UNIT, // ~0.5% hub flow, under 1% cap
		Permill::zero(),
		Permill::zero(),
		Permill::zero(),
		Some(&slip),
	);
}

#[test]
fn calculate_buy_for_hub_asset_should_round_trip_when_slip_cap_fires() {
	let asset_out_state = AssetReserveState {
		reserve: 1_000_000 * UNIT,
		hub_reserve: 1_000_000 * UNIT,
		shares: 1_000_000 * UNIT,
		protocol_shares: 0u128,
	};
	let amount = 20_000 * UNIT;
	let slip = HubTradeSlipFees {
		asset_hub_reserve: asset_out_state.hub_reserve,
		asset_delta: SignedBalance::zero(),
		max_slip_fee: Permill::from_percent(1),
	};

	let r = calculate_buy_for_hub_asset_state_changes(&asset_out_state, amount, Permill::zero(), Some(&slip))
		.expect("hub-asset buy should succeed");

	let d_gross = match r.asset.delta_hub_reserve {
		BalanceUpdate::Increase(v) => v,
		_ => panic!("expected Increase for hub reserve"),
	};
	let slip_fee = r.fee.protocol_fee;
	let d_net = d_gross.checked_sub(slip_fee).expect("d_gross must be >= slip fee");
	let d_net_target = buy_d_net(&asset_out_state, amount, Permill::zero());

	assert!(d_net >= d_net_target, "pool underfunded: {d_net} < {d_net_target}");
	let overshoot = d_net - d_net_target;
	assert!(overshoot <= MAX_OVERSHOOT, "overshoot {overshoot} > {MAX_OVERSHOOT}");
}

#[test]
fn calculate_buy_should_round_trip_when_trade_is_close_to_pool_limit() {
	let asset_in_state = AssetReserveState {
		reserve: 1_000_000 * UNIT,
		hub_reserve: 1_000_000 * UNIT,
		shares: 1_000_000 * UNIT,
		protocol_shares: 0u128,
	};
	let asset_out_state = AssetReserveState {
		reserve: 1_000_000 * UNIT,
		hub_reserve: 1_000_000 * UNIT,
		shares: 1_000_000 * UNIT,
		protocol_shares: 0u128,
	};
	let slip = TradeSlipFees {
		asset_in_hub_reserve: asset_in_state.hub_reserve,
		asset_in_delta: SignedBalance::zero(),
		asset_out_hub_reserve: asset_out_state.hub_reserve,
		asset_out_delta: SignedBalance::zero(),
		asset_in_max_slip_fee: Permill::from_percent(1),
		asset_out_max_slip_fee: Permill::from_percent(1),
	};
	assert_buy_round_trip(
		&asset_in_state,
		&asset_out_state,
		100_000 * UNIT, // 10% of pool — deeply in capped regime
		Permill::zero(),
		Permill::zero(),
		Permill::zero(),
		Some(&slip),
	);
}

#[test]
fn calculate_buy_should_round_trip_across_parameter_sweep() {
	let pool_sizes = [1_000_000u128, 10_000_000, 100_000_000];
	let amount_ratios = [1u128, 5, 10, 50]; // amount = ratio * 1000 * UNIT
	let max_slips = [
		Permill::from_percent(1),
		Permill::from_percent(5),
		Permill::from_rational(1u32, 1000u32), // 0.1%
	];
	let pfs = [Permill::zero(), Permill::from_rational(1u32, 1000u32)];
	let asset_fees = [Permill::zero(), Permill::from_rational(25u32, 10_000u32)];
	let prior_deltas = [
		SignedBalance::zero(),
		SignedBalance::Positive(2_000 * UNIT),
		SignedBalance::Negative(2_000 * UNIT),
	];

	for &in_sz in &pool_sizes {
		for &out_sz in &pool_sizes {
			for &amt_ratio in &amount_ratios {
				let amount = amt_ratio * 1_000 * UNIT;
				if amount * 4 >= out_sz * UNIT {
					continue;
				}
				for &max_slip in &max_slips {
					for &pf in &pfs {
						for &asset_fee in &asset_fees {
							for &in_delta in &prior_deltas {
								for &out_delta in &prior_deltas {
									let in_state = AssetReserveState {
										reserve: in_sz * UNIT,
										hub_reserve: in_sz * UNIT,
										shares: in_sz * UNIT,
										protocol_shares: 0u128,
									};
									let out_state = AssetReserveState {
										reserve: out_sz * UNIT,
										hub_reserve: out_sz * UNIT,
										shares: out_sz * UNIT,
										protocol_shares: 0u128,
									};
									let slip = TradeSlipFees {
										asset_in_hub_reserve: in_state.hub_reserve,
										asset_in_delta: in_delta,
										asset_out_hub_reserve: out_state.hub_reserve,
										asset_out_delta: out_delta,
										asset_in_max_slip_fee: max_slip,
										asset_out_max_slip_fee: max_slip,
									};
									assert_buy_round_trip(
										&in_state,
										&out_state,
										amount,
										asset_fee,
										pf,
										Permill::zero(),
										Some(&slip),
									);
								}
							}
						}
					}
				}
			}
		}
	}
}

// "Cap actually binds" tests — verify the capped regime is exercised.

fn cap_fired(slip_fee: Balance, base: Balance, max_slip_fee: Permill) -> bool {
	slip_fee == max_slip_fee.mul_floor(base)
}

#[test]
fn calculate_slip_fee_amount_should_return_max_when_rate_exceeds_cap() {
	// cum / denom = 5_000_000 / (10_000_000 + 5_000_000) = 1/3 ≈ 33% > 1% cap.
	let hub_reserve = 10_000_000 * UNIT;
	let cum = SignedBalance::Positive(5_000_000 * UNIT);
	let base = 1_000_000 * UNIT;
	let max = Permill::from_percent(1);

	let slip = calculate_slip_fee_amount(hub_reserve, SignedBalance::zero(), cum, max, base).unwrap();
	let expected = max.mul_floor(base);
	assert_eq!(slip, expected, "cap must bind exactly: slip={slip} expected={expected}");
}

#[test]
fn calculate_slip_fee_amount_should_return_proportional_when_rate_below_cap() {
	// cum / denom = 1 / (10_000_000 + 1) ≈ 0 (well below 1% cap).
	let hub_reserve = 10_000_000 * UNIT;
	let cum = SignedBalance::Positive(UNIT);
	let base = 1_000_000 * UNIT;
	let max = Permill::from_percent(1);

	let slip = calculate_slip_fee_amount(hub_reserve, SignedBalance::zero(), cum, max, base).unwrap();
	let capped_value = max.mul_floor(base);
	assert!(
		slip < capped_value,
		"cap must NOT bind here: slip={slip} cap_value={capped_value}",
	);
}

#[test]
fn calculate_slip_fee_amount_should_bind_exactly_at_boundary_predicate() {
	// Predicate is strict `>`: at |cum|*10^6 == max_parts*denom the cap does NOT fire.
	// Here max=1%, denom=1_000_000, cum=10_000 → equality is exact.
	let hub_reserve = 990_000;
	let cum = SignedBalance::Positive(10_000);
	let base = 1_000_000 * UNIT;
	let max = Permill::from_percent(1);

	let slip = calculate_slip_fee_amount(hub_reserve, SignedBalance::zero(), cum, max, base).unwrap();
	let capped = max.mul_floor(base);
	let proportional = (10_000u128 * base) / 1_000_000u128;
	assert_eq!(slip, proportional);
	assert_eq!(slip, capped, "at exact boundary, both formulas coincide");
}

#[test]
fn invert_buy_side_slip_should_round_trip_exactly_in_capped_regime() {
	use crate::omnipool::slip_fee::invert_buy_side_slip;

	let l = 1_000_000 * UNIT;
	let c = SignedBalance::zero();
	let max = Permill::from_percent(1);
	let d_net = 200_000 * UNIT;

	let d_gross = invert_buy_side_slip(d_net, l, c, max).unwrap();

	let slip = calculate_slip_fee_amount(l, c, SignedBalance::Positive(d_gross), max, d_gross).unwrap();
	assert!(cap_fired(slip, d_gross, max));
	assert_eq!(d_gross - slip, d_net);
}

#[test]
fn invert_buy_side_slip_should_use_uncapped_path_when_below_cap() {
	use crate::omnipool::slip_fee::invert_buy_side_slip;

	let l = 100_000_000 * UNIT;
	let c = SignedBalance::zero();
	let max = Permill::from_percent(1);
	let d_net = 100 * UNIT;

	let d_gross = invert_buy_side_slip(d_net, l, c, max).unwrap();

	let slip = calculate_slip_fee_amount(l, c, SignedBalance::Positive(d_gross), max, d_gross).unwrap();
	assert!(!cap_fired(slip, d_gross, max));
}

#[test]
fn invert_sell_side_fees_should_round_trip_in_capped_regime() {
	use crate::omnipool::slip_fee::invert_sell_side_fees;

	let l = 1_000_000 * UNIT;
	let c = SignedBalance::zero();
	let max = Permill::from_percent(1);
	let pf = Permill::zero();
	let d_gross = 200_000 * UNIT;

	let u = invert_sell_side_fees(d_gross, pf, l, c, max).unwrap();

	let slip = calculate_slip_fee_amount(l, c, SignedBalance::Negative(u), max, u).unwrap();
	assert!(cap_fired(slip, u, max));

	let d_gross_forward = u - pf.mul_floor(u) - slip;
	assert!(d_gross_forward >= d_gross, "underfunded: {d_gross_forward} < {d_gross}");
	assert!(d_gross_forward - d_gross <= 1);
}

#[test]
fn calculate_buy_state_changes_should_charge_capped_slip_on_both_sides_when_both_caps_bind() {
	let in_state = AssetReserveState {
		reserve: 1_000_000 * UNIT,
		hub_reserve: 1_000_000 * UNIT,
		shares: 1_000_000 * UNIT,
		protocol_shares: 0u128,
	};
	let out_state = AssetReserveState {
		reserve: 1_000_000 * UNIT,
		hub_reserve: 1_000_000 * UNIT,
		shares: 1_000_000 * UNIT,
		protocol_shares: 0u128,
	};
	let max = Permill::from_percent(1);
	let slip = TradeSlipFees {
		asset_in_hub_reserve: in_state.hub_reserve,
		asset_in_delta: SignedBalance::zero(),
		asset_out_hub_reserve: out_state.hub_reserve,
		asset_out_delta: SignedBalance::zero(),
		asset_in_max_slip_fee: max,
		asset_out_max_slip_fee: max,
	};
	let amount = 20_000 * UNIT;

	let r = calculate_buy_state_changes(
		&in_state,
		&out_state,
		amount,
		Permill::zero(),
		Permill::zero(),
		Permill::zero(),
		Some(&slip),
	)
	.unwrap();

	let u = match r.asset_in.delta_hub_reserve {
		BalanceUpdate::Decrease(v) => v,
		_ => panic!("expected Decrease"),
	};
	let total_pf = r.fee.protocol_fee;
	// pf=0, so total_pf = slip_sell + slip_buy. slip_sell = max·u, slip_buy = max·d_gross_forward.
	let slip_sell_expected = max.mul_floor(u);
	assert!(total_pf > slip_sell_expected);
	let slip_buy_actual = total_pf - slip_sell_expected;
	let d_gross_forward = u - slip_sell_expected;
	assert_eq!(slip_buy_actual, max.mul_floor(d_gross_forward));
}

#[test]
fn calculate_buy_state_changes_should_not_charge_capped_slip_when_caps_do_not_bind() {
	let in_state = AssetReserveState {
		reserve: 1_000_000_000 * UNIT,
		hub_reserve: 1_000_000_000 * UNIT,
		shares: 1_000_000_000 * UNIT,
		protocol_shares: 0u128,
	};
	let out_state = in_state.clone();
	let max = Permill::from_percent(1);
	let slip = TradeSlipFees {
		asset_in_hub_reserve: in_state.hub_reserve,
		asset_in_delta: SignedBalance::zero(),
		asset_out_hub_reserve: out_state.hub_reserve,
		asset_out_delta: SignedBalance::zero(),
		asset_in_max_slip_fee: max,
		asset_out_max_slip_fee: max,
	};
	let amount = UNIT;

	let r = calculate_buy_state_changes(
		&in_state,
		&out_state,
		amount,
		Permill::zero(),
		Permill::zero(),
		Permill::zero(),
		Some(&slip),
	)
	.unwrap();
	let u = match r.asset_in.delta_hub_reserve {
		BalanceUpdate::Decrease(v) => v,
		_ => unreachable!(),
	};
	let total_pf = r.fee.protocol_fee;

	let cap_binding_total = max.mul_floor(u) + max.mul_floor(u);
	assert!(total_pf < cap_binding_total / 100);
}

// Guards that `calculate_buy_for_hub_asset_state_changes` actually feeds
// `slip.max_slip_fee` into the buy-side inversion. Substituting a fixed
// `Permill::one()`/200% there stops the cap binding, so the slip fee jumps from
// the capped value to the (≈2x larger) uncapped one — caught below.
#[test]
fn calculate_buy_for_hub_asset_should_charge_exactly_capped_slip_when_cap_binds() {
	let asset_out_state = AssetReserveState {
		reserve: 1_000_000 * UNIT,
		hub_reserve: 1_000_000 * UNIT,
		shares: 1_000_000 * UNIT,
		protocol_shares: 0u128,
	};
	let amount = 20_000 * UNIT;
	let max = Permill::from_percent(1);
	let slip = HubTradeSlipFees {
		asset_hub_reserve: asset_out_state.hub_reserve,
		asset_delta: SignedBalance::zero(),
		max_slip_fee: max,
	};

	let r = calculate_buy_for_hub_asset_state_changes(&asset_out_state, amount, Permill::zero(), Some(&slip))
		.expect("hub-asset buy should succeed");

	let d_gross = match r.asset.delta_hub_reserve {
		BalanceUpdate::Increase(v) => v,
		_ => panic!("expected Increase for hub reserve"),
	};
	let slip_fee = r.fee.protocol_fee;
	assert!(slip_fee > 0, "cap regime must charge a non-zero slip fee");

	// Recomputing the forward slip from the returned D_gross confirms the trade
	// is genuinely in the capped regime (uncapped rate exceeds the 1% cap).
	let forward_slip = calculate_slip_fee_amount(
		slip.asset_hub_reserve,
		slip.asset_delta,
		SignedBalance::Positive(d_gross),
		max,
		d_gross,
	)
	.unwrap();
	assert!(
		cap_fired(forward_slip, d_gross, max),
		"trade must be in the capped regime"
	);

	// The charged slip equals the capped value (modulo the inversion's
	// double-flooring). The uncapped value would be ~2x this — far outside MAX_OVERSHOOT.
	let capped = max.mul_floor(d_gross);
	assert!(
		slip_fee.abs_diff(capped) <= MAX_OVERSHOOT,
		"charged slip {slip_fee} must match capped value {capped}",
	);
}

#[test]
fn calculate_buy_for_hub_asset_slip_fee_should_scale_with_max_slip_fee() {
	let asset_out_state = AssetReserveState {
		reserve: 1_000_000 * UNIT,
		hub_reserve: 1_000_000 * UNIT,
		shares: 1_000_000 * UNIT,
		protocol_shares: 0u128,
	};
	let amount = 20_000 * UNIT;

	let fee_at = |max: Permill| {
		let slip = HubTradeSlipFees {
			asset_hub_reserve: asset_out_state.hub_reserve,
			asset_delta: SignedBalance::zero(),
			max_slip_fee: max,
		};
		calculate_buy_for_hub_asset_state_changes(&asset_out_state, amount, Permill::zero(), Some(&slip))
			.unwrap()
			.fee
			.protocol_fee
	};

	// Both caps bind (uncapped rate ≈ 2%). If `max_slip_fee` were ignored, both
	// calls would return the same uncapped fee and this strict ordering would break.
	let half_pct = fee_at(Permill::from_rational(5u32, 1000u32));
	let one_pct = fee_at(Permill::from_percent(1));
	assert!(
		half_pct < one_pct,
		"lower cap must charge less slip: {half_pct} !< {one_pct}"
	);
}

#[test]
fn calculate_buy_should_round_trip_when_max_slip_fee_is_zero() {
	let asset_in_state = AssetReserveState {
		reserve: 1_000_000 * UNIT,
		hub_reserve: 1_000_000 * UNIT,
		shares: 1_000_000 * UNIT,
		protocol_shares: 0u128,
	};
	let asset_out_state = asset_in_state.clone();
	let slip = TradeSlipFees {
		asset_in_hub_reserve: asset_in_state.hub_reserve,
		asset_in_delta: SignedBalance::zero(),
		asset_out_hub_reserve: asset_out_state.hub_reserve,
		asset_out_delta: SignedBalance::zero(),
		asset_in_max_slip_fee: Permill::zero(),
		asset_out_max_slip_fee: Permill::zero(),
	};

	assert_buy_round_trip(
		&asset_in_state,
		&asset_out_state,
		20_000 * UNIT,
		Permill::zero(),
		Permill::zero(),
		Permill::zero(),
		Some(&slip),
	);

	// max_slip_fee == 0 caps slip to zero on both legs; with no protocol/burn fee
	// the trade incurs no protocol fee at all.
	let r = calculate_buy_state_changes(
		&asset_in_state,
		&asset_out_state,
		20_000 * UNIT,
		Permill::zero(),
		Permill::zero(),
		Permill::zero(),
		Some(&slip),
	)
	.unwrap();
	assert_eq!(r.fee.protocol_fee, 0, "zero slip cap must charge zero slip");
}

#[test]
fn calculate_buy_should_round_trip_when_max_slip_fee_is_99_percent() {
	// A 99% cap is effectively unreachable for sane trades — this exercises the
	// uncapped path with a near-maximal cap to confirm no boundary surprises.
	let asset_in_state = AssetReserveState {
		reserve: 1_000_000 * UNIT,
		hub_reserve: 1_000_000 * UNIT,
		shares: 1_000_000 * UNIT,
		protocol_shares: 0u128,
	};
	let asset_out_state = asset_in_state.clone();
	let slip = TradeSlipFees {
		asset_in_hub_reserve: asset_in_state.hub_reserve,
		asset_in_delta: SignedBalance::zero(),
		asset_out_hub_reserve: asset_out_state.hub_reserve,
		asset_out_delta: SignedBalance::zero(),
		asset_in_max_slip_fee: Permill::from_percent(99),
		asset_out_max_slip_fee: Permill::from_percent(99),
	};

	for amount in [UNIT, 1_000 * UNIT, 50_000 * UNIT, 100_000 * UNIT] {
		assert_buy_round_trip(
			&asset_in_state,
			&asset_out_state,
			amount,
			Permill::zero(),
			Permill::zero(),
			Permill::zero(),
			Some(&slip),
		);
	}
}

mod slip_fee_level {
	use super::*;
	use crate::omnipool::apply_slip_fee_level;

	const Q0: Balance = 1_000_000 * UNIT;
	const FLOW: Balance = 30_000 * UNIT;
	const CAP: Permill = Permill::from_percent(25);

	/// (level, reserve passed to math, sell-side fee, buy-side fee) for `Q0`, no prior flow, flow
	/// and base `FLOW`, cap `CAP`. Computed from the formula in integer arithmetic, not from the code.
	const LEVELS: [(u8, Balance, Balance, Balance); 7] = [
		(100, 1_000_000_000_000_000_000, 927_835_051_546_391, 873_786_407_766_990),
		(99, 1_010_101_010_101_010_101, 918_272_699_165_206, 865_300_572_982_422),
		(50, 2_000_000_000_000_000_000, 456_852_791_878_172, 443_349_753_694_581),
		(33, 3_030_303_030_303_030_303, 299_969_700_030_299, 294_088_523_616_199),
		(10, 10_000_000_000_000_000_000, 90_270_812_437_311, 89_730_807_577_268),
		(1, 100_000_000_000_000_000_000, 9_002_700_810_243, 8_997_300_809_757),
		(0, 1_000_000_000_000_000_000, 0, 0),
	];

	fn pool(hub_reserve: Balance) -> AssetReserveState<Balance> {
		AssetReserveState {
			reserve: hub_reserve,
			hub_reserve,
			shares: hub_reserve,
			protocol_shares: 0,
		}
	}

	fn trade_slip(
		in_state: &AssetReserveState<Balance>,
		level_in: u8,
		out_state: &AssetReserveState<Balance>,
		level_out: u8,
		cap: Permill,
	) -> TradeSlipFees {
		let (asset_in_hub_reserve, asset_in_max_slip_fee) = apply_slip_fee_level(in_state.hub_reserve, cap, level_in);
		let (asset_out_hub_reserve, asset_out_max_slip_fee) =
			apply_slip_fee_level(out_state.hub_reserve, cap, level_out);
		TradeSlipFees {
			asset_in_hub_reserve,
			asset_in_delta: SignedBalance::zero(),
			asset_out_hub_reserve,
			asset_out_delta: SignedBalance::zero(),
			asset_in_max_slip_fee,
			asset_out_max_slip_fee,
		}
	}

	fn sell_amount_out(level_in: u8, level_out: u8) -> Balance {
		let (in_state, out_state) = (pool(Q0), pool(Q0));
		let slip = trade_slip(&in_state, level_in, &out_state, level_out, CAP);
		let changes = calculate_sell_state_changes(
			&in_state,
			&out_state,
			FLOW,
			Permill::zero(),
			Permill::zero(),
			Permill::zero(),
			Some(&slip),
		)
		.unwrap();
		*changes.asset_out.delta_reserve
	}

	#[test]
	fn apply_slip_fee_level_should_scale_reserve_when_level_is_lowered() {
		for (level, reserve, _, _) in LEVELS {
			let expected_cap = if level == 0 { Permill::zero() } else { CAP };
			assert_eq!(
				apply_slip_fee_level(Q0, CAP, level),
				(reserve, expected_cap),
				"level {level}"
			);
		}
	}

	#[test]
	fn sell_side_slip_fee_should_reflect_level_when_flow_is_fixed() {
		for (level, _, sell_fee, _) in LEVELS {
			let (q0, cap) = apply_slip_fee_level(Q0, CAP, level);
			let fee = calculate_slip_fee_amount(q0, SignedBalance::zero(), SignedBalance::Negative(FLOW), cap, FLOW);
			assert_eq!(fee, Some(sell_fee), "level {level}");
		}
	}

	#[test]
	fn buy_side_slip_fee_should_reflect_level_when_flow_is_fixed() {
		for (level, _, _, buy_fee) in LEVELS {
			let (q0, cap) = apply_slip_fee_level(Q0, CAP, level);
			let fee = calculate_slip_fee_amount(q0, SignedBalance::zero(), SignedBalance::Positive(FLOW), cap, FLOW);
			assert_eq!(fee, Some(buy_fee), "level {level}");
		}
	}

	#[test]
	fn apply_slip_fee_level_should_return_zero_cap_when_level_is_zero() {
		assert_eq!(apply_slip_fee_level(Q0, CAP, 0), (Q0, Permill::zero()));
	}

	#[test]
	fn apply_slip_fee_level_should_return_inputs_unchanged_when_level_is_full() {
		assert_eq!(apply_slip_fee_level(Q0 + 7, CAP, 100), (Q0 + 7, CAP));
	}

	#[test]
	fn apply_slip_fee_level_should_round_down_when_reserve_is_not_divisible_by_level() {
		assert_eq!(apply_slip_fee_level(1_000, CAP, 33), (3_030, CAP));
		assert_eq!(apply_slip_fee_level(1, CAP, 99), (1, CAP));
		assert_eq!(apply_slip_fee_level(0, CAP, 50), (0, CAP));
	}

	#[test]
	fn apply_slip_fee_level_should_saturate_when_reserve_is_near_max() {
		assert_eq!(apply_slip_fee_level(u128::MAX, CAP, 1), (u128::MAX, CAP));
		assert_eq!(apply_slip_fee_level(u128::MAX, CAP, 99), (u128::MAX, CAP));
	}

	#[test]
	fn calculate_slip_fee_amount_should_return_zero_when_scaled_reserve_is_zero() {
		let (q0, cap) = apply_slip_fee_level(0, CAP, 50);
		let fee = calculate_slip_fee_amount(q0, SignedBalance::zero(), SignedBalance::Negative(FLOW), cap, FLOW);
		assert_eq!(fee, Some(0));
	}

	#[test]
	fn calculate_sell_state_changes_should_return_none_when_scaled_reserve_overflows() {
		let (in_state, out_state) = (pool(Q0), pool(Q0));
		let mut slip = trade_slip(&in_state, 100, &out_state, 100, CAP);
		// Buy side gets a positive flow on top of a reserve saturated by the level.
		slip.asset_out_hub_reserve = apply_slip_fee_level(u128::MAX, CAP, 1).0;
		let changes = calculate_sell_state_changes(
			&in_state,
			&out_state,
			FLOW,
			Permill::zero(),
			Permill::zero(),
			Permill::zero(),
			Some(&slip),
		);
		assert_eq!(changes, None);
	}

	#[test]
	fn calculate_slip_fee_amount_should_not_cap_at_half_level_when_capped_at_full_level() {
		let cap = Permill::from_percent(3);
		let fee_at = |level| {
			let (q0, cap) = apply_slip_fee_level(Q0, cap, level);
			calculate_slip_fee_amount(q0, SignedBalance::zero(), SignedBalance::Negative(FLOW), cap, FLOW).unwrap()
		};
		assert_eq!(fee_at(100), cap.mul_floor(FLOW));
		assert_eq!(fee_at(50), 456_852_791_878_172);
	}

	#[test]
	fn calculate_slip_fee_amount_should_bind_exactly_at_boundary_predicate_when_level_is_half() {
		// Same construction as the full-level boundary test: the scaled reserve 990_000 plus a
		// flow of 10_000 gives denom 1_000_000, exactly on the 1% cap.
		let (q0, cap) = apply_slip_fee_level(495_000, Permill::from_percent(1), 50);
		assert_eq!(q0, 990_000);
		let base = 1_000_000 * UNIT;
		let fee = calculate_slip_fee_amount(q0, SignedBalance::zero(), SignedBalance::Positive(10_000), cap, base);
		assert_eq!(fee, Some(cap.mul_floor(base)));
		assert_eq!(fee, Some(10_000 * base / 1_000_000));
	}

	#[test]
	fn calculate_slip_fee_amount_should_return_zero_when_global_cap_is_zero_and_level_is_half() {
		let (q0, cap) = apply_slip_fee_level(Q0, Permill::zero(), 50);
		let fee = calculate_slip_fee_amount(q0, SignedBalance::zero(), SignedBalance::Negative(FLOW), cap, FLOW);
		assert_eq!(fee, Some(0));
	}

	#[test]
	fn calculate_slip_fee_amount_should_return_zero_when_net_flow_is_zero_and_level_is_half() {
		let (q0, cap) = apply_slip_fee_level(Q0, CAP, 50);
		let fee = calculate_slip_fee_amount(
			q0,
			SignedBalance::Positive(FLOW),
			SignedBalance::Negative(FLOW),
			cap,
			FLOW,
		);
		assert_eq!(fee, Some(0));
	}

	#[test]
	fn calculate_slip_fee_amount_should_charge_remaining_flow_when_trade_crosses_opposing_flow_at_half_level() {
		let (q0, cap) = apply_slip_fee_level(Q0, CAP, 50);
		let fee = calculate_slip_fee_amount(
			q0,
			SignedBalance::Positive(10_000 * UNIT),
			SignedBalance::Negative(FLOW),
			cap,
			FLOW,
		);
		assert_eq!(fee, Some(303_030_303_030_303));
	}

	#[test]
	fn calculate_slip_fee_amount_should_charge_accumulated_flow_when_prior_flow_has_same_direction_at_half_level() {
		let (q0, cap) = apply_slip_fee_level(Q0, CAP, 50);
		let fee = calculate_slip_fee_amount(
			q0,
			SignedBalance::Negative(10_000 * UNIT),
			SignedBalance::Negative(FLOW),
			cap,
			FLOW,
		);
		assert_eq!(fee, Some(612_244_897_959_183));
	}

	#[test]
	fn calculate_sell_state_changes_should_increase_amount_out_when_asset_in_level_decreases() {
		let outs: Vec<Balance> = [100, 99, 50, 1, 0].iter().map(|l| sell_amount_out(*l, 100)).collect();
		assert!(outs.windows(2).all(|w| w[0] < w[1]), "{outs:?}");
	}

	#[test]
	fn calculate_sell_state_changes_should_increase_amount_out_when_asset_out_level_decreases() {
		let outs: Vec<Balance> = [100, 99, 50, 1, 0].iter().map(|l| sell_amount_out(100, *l)).collect();
		assert!(outs.windows(2).all(|w| w[0] < w[1]), "{outs:?}");
	}

	#[test]
	fn calculate_sell_state_changes_should_increase_amount_out_when_both_levels_decrease() {
		let outs: Vec<Balance> = [100, 99, 50, 1, 0].iter().map(|l| sell_amount_out(*l, *l)).collect();
		assert!(outs.windows(2).all(|w| w[0] < w[1]), "{outs:?}");
		let no_slip = calculate_sell_state_changes(
			&pool(Q0),
			&pool(Q0),
			FLOW,
			Permill::zero(),
			Permill::zero(),
			Permill::zero(),
			None,
		)
		.unwrap();
		assert_eq!(outs[4], *no_slip.asset_out.delta_reserve);
	}

	#[test]
	fn calculate_sell_state_changes_should_charge_only_buy_side_when_asset_in_cap_is_zero() {
		let (in_state, out_state) = (pool(Q0), pool(2 * Q0));
		let slip = trade_slip(&in_state, 0, &out_state, 100, CAP);
		let changes = calculate_sell_state_changes(
			&in_state,
			&out_state,
			FLOW,
			Permill::zero(),
			Permill::zero(),
			Permill::zero(),
			Some(&slip),
		)
		.unwrap();
		let hub_in = *changes.asset_in.delta_hub_reserve;
		let buy_fee = calculate_slip_fee_amount(
			2 * Q0,
			SignedBalance::zero(),
			SignedBalance::Positive(hub_in),
			CAP,
			hub_in,
		)
		.unwrap();
		assert!(buy_fee > 0);
		assert_eq!(changes.fee.protocol_fee, buy_fee);
		assert_eq!(*changes.asset_out.delta_hub_reserve, hub_in - buy_fee);
	}

	#[test]
	fn calculate_sell_state_changes_should_charge_only_sell_side_when_asset_out_cap_is_zero() {
		let (in_state, out_state) = (pool(Q0), pool(2 * Q0));
		let slip = trade_slip(&in_state, 100, &out_state, 0, CAP);
		let changes = calculate_sell_state_changes(
			&in_state,
			&out_state,
			FLOW,
			Permill::zero(),
			Permill::zero(),
			Permill::zero(),
			Some(&slip),
		)
		.unwrap();
		let hub_in = *changes.asset_in.delta_hub_reserve;
		let sell_fee =
			calculate_slip_fee_amount(Q0, SignedBalance::zero(), SignedBalance::Negative(hub_in), CAP, hub_in).unwrap();
		assert!(sell_fee > 0);
		assert_eq!(changes.fee.protocol_fee, sell_fee);
		assert_eq!(*changes.asset_out.delta_hub_reserve, hub_in - sell_fee);
	}

	#[test]
	fn calculate_buy_state_changes_should_charge_only_buy_side_when_asset_in_cap_is_zero() {
		let (in_state, out_state) = (pool(Q0), pool(2 * Q0));
		let slip = trade_slip(&in_state, 0, &out_state, 100, CAP);
		assert_buy_round_trip(
			&in_state,
			&out_state,
			FLOW,
			Permill::zero(),
			Permill::zero(),
			Permill::zero(),
			Some(&slip),
		);
		let changes = calculate_buy_state_changes(
			&in_state,
			&out_state,
			FLOW,
			Permill::zero(),
			Permill::zero(),
			Permill::zero(),
			Some(&slip),
		)
		.unwrap();
		let hub_in = *changes.asset_in.delta_hub_reserve;
		let buy_fee = calculate_slip_fee_amount(
			2 * Q0,
			SignedBalance::zero(),
			SignedBalance::Positive(hub_in),
			CAP,
			hub_in,
		)
		.unwrap();
		assert!(buy_fee > 0);
		assert_eq!(changes.fee.protocol_fee, buy_fee);
	}

	#[test]
	fn calculate_buy_state_changes_should_charge_only_sell_side_when_asset_out_cap_is_zero() {
		let (in_state, out_state) = (pool(Q0), pool(2 * Q0));
		let slip = trade_slip(&in_state, 100, &out_state, 0, CAP);
		assert_buy_round_trip(
			&in_state,
			&out_state,
			FLOW,
			Permill::zero(),
			Permill::zero(),
			Permill::zero(),
			Some(&slip),
		);
		let changes = calculate_buy_state_changes(
			&in_state,
			&out_state,
			FLOW,
			Permill::zero(),
			Permill::zero(),
			Permill::zero(),
			Some(&slip),
		)
		.unwrap();
		let hub_in = *changes.asset_in.delta_hub_reserve;
		let sell_fee =
			calculate_slip_fee_amount(Q0, SignedBalance::zero(), SignedBalance::Negative(hub_in), CAP, hub_in).unwrap();
		assert!(sell_fee > 0);
		assert_eq!(changes.fee.protocol_fee, sell_fee);
	}

	fn assert_buy_round_trip_at(level_in: u8, level_out: u8) {
		let (in_state, out_state) = (pool(Q0), pool(Q0));
		let slip = trade_slip(&in_state, level_in, &out_state, level_out, CAP);
		assert_buy_round_trip(
			&in_state,
			&out_state,
			FLOW,
			Permill::from_rational(25u32, 10_000u32),
			Permill::from_rational(5u32, 10_000u32),
			Permill::from_percent(50),
			Some(&slip),
		);
	}

	#[test]
	fn calculate_buy_should_round_trip_when_asset_in_level_is_zero_and_asset_out_level_is_half() {
		assert_buy_round_trip_at(0, 50);
	}

	#[test]
	fn calculate_buy_should_round_trip_when_asset_in_level_is_half_and_asset_out_level_is_zero() {
		assert_buy_round_trip_at(50, 0);
	}

	#[test]
	fn calculate_buy_should_round_trip_when_both_levels_are_one_percent() {
		assert_buy_round_trip_at(1, 1);
	}

	#[test]
	fn calculate_buy_should_round_trip_when_both_levels_are_ninety_nine_percent() {
		assert_buy_round_trip_at(99, 99);
	}

	/// Same columns and inputs as `LEVELS`, for levels above the full fee. Computed from the
	/// formula in integer arithmetic, not from the code.
	const LEVELS_ABOVE_FULL: [(u8, Balance, Balance, Balance); 4] = [
		(101, 990_099_009_900_990_099, 937_403_320_614_623, 882_267_300_786_178),
		(
			150,
			666_666_666_666_666_666,
			1_413_612_565_445_026,
			1_291_866_028_708_133,
		),
		(
			200,
			500_000_000_000_000_000,
			1_914_893_617_021_276,
			1_698_113_207_547_169,
		),
		(
			255,
			392_156_862_745_098_039,
			2_485_110_990_795_885,
			2_131_908_964_235_949,
		),
	];

	#[test]
	fn apply_slip_fee_level_should_shrink_reserve_when_level_is_above_full() {
		for (level, reserve, _, _) in LEVELS_ABOVE_FULL {
			assert_eq!(apply_slip_fee_level(Q0, CAP, level), (reserve, CAP), "level {level}");
		}
	}

	#[test]
	fn sell_side_slip_fee_should_reflect_level_when_level_is_above_full() {
		for (level, _, sell_fee, _) in LEVELS_ABOVE_FULL {
			let (q0, cap) = apply_slip_fee_level(Q0, CAP, level);
			let fee = calculate_slip_fee_amount(q0, SignedBalance::zero(), SignedBalance::Negative(FLOW), cap, FLOW);
			assert_eq!(fee, Some(sell_fee), "level {level}");
		}
	}

	#[test]
	fn buy_side_slip_fee_should_reflect_level_when_level_is_above_full() {
		for (level, _, _, buy_fee) in LEVELS_ABOVE_FULL {
			let (q0, cap) = apply_slip_fee_level(Q0, CAP, level);
			let fee = calculate_slip_fee_amount(q0, SignedBalance::zero(), SignedBalance::Positive(FLOW), cap, FLOW);
			assert_eq!(fee, Some(buy_fee), "level {level}");
		}
	}

	#[test]
	fn apply_slip_fee_level_should_round_down_when_level_is_above_full() {
		assert_eq!(apply_slip_fee_level(1_000, CAP, 255), (392, CAP));
		assert_eq!(apply_slip_fee_level(2, CAP, 255), (0, CAP));
		assert_eq!(apply_slip_fee_level(u128::MAX, CAP, 255), (u128::MAX / 255 * 100, CAP));
	}

	#[test]
	fn calculate_sell_state_changes_should_decrease_amount_out_when_asset_in_level_rises() {
		let outs: Vec<Balance> = [100, 101, 150, 200, 255]
			.iter()
			.map(|l| sell_amount_out(*l, 100))
			.collect();
		assert!(outs.windows(2).all(|w| w[0] > w[1]), "{outs:?}");
	}

	#[test]
	fn calculate_sell_state_changes_should_decrease_amount_out_when_asset_out_level_rises() {
		let outs: Vec<Balance> = [100, 101, 150, 200, 255]
			.iter()
			.map(|l| sell_amount_out(100, *l))
			.collect();
		assert!(outs.windows(2).all(|w| w[0] > w[1]), "{outs:?}");
	}

	#[test]
	fn calculate_slip_fee_amount_should_charge_cap_when_raised_level_pushes_rate_over_cap() {
		// 300k out of a reserve the level shrinks to 392k is a rate of 3.25, over the 90% cap.
		// At the full level the same flow is at 0.43 and pays 12_857_142_857_142_857.
		let (q0, cap) = apply_slip_fee_level(Q0, Permill::from_percent(90), 255);
		let fee = calculate_slip_fee_amount(
			q0,
			SignedBalance::Negative(270_000 * UNIT),
			SignedBalance::Negative(FLOW),
			cap,
			FLOW,
		);
		assert_eq!(fee, Some(27_000_000_000_000_000));
	}

	#[test]
	fn calculate_slip_fee_amount_should_return_none_when_outflow_reaches_shrunk_reserve() {
		let (q0, cap) = apply_slip_fee_level(Q0, CAP, 255);
		let exactly = calculate_slip_fee_amount(q0, SignedBalance::zero(), SignedBalance::Negative(q0), cap, q0);
		let beyond = calculate_slip_fee_amount(
			q0,
			SignedBalance::Negative(380_000 * UNIT),
			SignedBalance::Negative(FLOW),
			cap,
			FLOW,
		);
		assert_eq!((q0, exactly, beyond), (392_156_862_745_098_039, None, None));
	}

	#[test]
	fn calculate_sell_state_changes_should_return_none_when_outflow_reaches_shrunk_reserve() {
		// The sale takes 400k out of the pool; the level leaves 392k of the reserve.
		let (in_state, out_state) = (pool(Q0), pool(Q0));
		let sell = |level| {
			let slip = trade_slip(&in_state, level, &out_state, 100, CAP);
			calculate_sell_state_changes(
				&in_state,
				&out_state,
				Q0 * 2 / 3,
				Permill::zero(),
				Permill::zero(),
				Permill::zero(),
				Some(&slip),
			)
		};
		assert!(sell(100).is_some());
		assert_eq!(sell(255), None);
	}

	#[test]
	fn calculate_buy_state_changes_should_return_none_when_prior_outflow_reaches_shrunk_reserve() {
		let (in_state, out_state) = (pool(Q0), pool(Q0));
		let buy = |level| {
			let mut slip = trade_slip(&in_state, level, &out_state, 100, CAP);
			slip.asset_in_delta = SignedBalance::Negative(392_157 * UNIT);
			calculate_buy_state_changes(
				&in_state,
				&out_state,
				FLOW,
				Permill::zero(),
				Permill::zero(),
				Permill::zero(),
				Some(&slip),
			)
		};
		assert!(buy(100).is_some());
		assert_eq!(buy(255), None);
	}

	#[test]
	fn calculate_buy_should_round_trip_when_asset_in_level_is_above_full() {
		assert_buy_round_trip_at(255, 100);
	}

	#[test]
	fn calculate_buy_should_round_trip_when_asset_out_level_is_above_full() {
		assert_buy_round_trip_at(100, 255);
	}

	#[test]
	fn calculate_buy_should_round_trip_when_both_levels_are_above_full() {
		assert_buy_round_trip_at(255, 255);
	}

	/// `credited * (R * (1 - fee) - amount) > Q * amount`: the hub credited to the out subpool covers
	/// what `amount` out requires.
	fn is_funded(
		out_state: &AssetReserveState<Balance>,
		amount: Balance,
		asset_fee: Permill,
		credited: Balance,
	) -> bool {
		use primitive_types::U256;
		let reserve_no_fee = (Permill::from_percent(100) - asset_fee).mul_floor(out_state.reserve);
		U256::from(credited) * U256::from(reserve_no_fee - amount)
			> U256::from(out_state.hub_reserve) * U256::from(amount)
	}

	// With a prior in-side inflow at or above (1 - protocol fee) of the level-scaled reserve, the
	// uncapped fee curve peaks where the trade cancels the inflow. More output than that is only
	// reachable at the capped price.
	#[test]
	fn calculate_buy_state_changes_should_charge_capped_price_when_output_exceeds_uncapped_peak() {
		let (in_state, out_state) = (pool(Q0), pool(2 * Q0));
		let protocol_fee = Permill::from_parts(2_500);
		let mut slip = trade_slip(&in_state, 255, &out_state, 0, CAP);
		slip.asset_in_delta = SignedBalance::Positive(500_000 * UNIT);
		let amount = 400_000 * UNIT;

		let changes = calculate_buy_state_changes(
			&in_state,
			&out_state,
			amount,
			Permill::zero(),
			protocol_fee,
			Permill::zero(),
			Some(&slip),
		)
		.unwrap();

		// Required hub: 2 * Q0 * amount / (2 * Q0 - amount) + 1 = 500_000_000_000_000_001.
		// Capped inverse: floor(required * 10^6 / (10^6 - 2_500 - 250_000)).
		assert_eq!(*changes.asset_in.delta_hub_reserve, 668_896_321_070_234_115);
		assert!(is_funded(
			&out_state,
			amount,
			Permill::zero(),
			*changes.asset_out.delta_hub_reserve
		));
	}

	// Inputs found by random search against the Lean model of this function.
	#[test]
	fn calculate_buy_state_changes_should_not_underfund_asset_out_when_prior_inflow_nears_reserve() {
		let in_state = AssetReserveState {
			reserve: 660_400_281_066_358_509,
			hub_reserve: 427_508_491_980_858,
			shares: 0,
			protocol_shares: 0,
		};
		let out_state = AssetReserveState {
			reserve: 193_874_745_322_869_048_811_769_363_937,
			hub_reserve: 127_949_235_551_687_548,
			shares: 0,
			protocol_shares: 0,
		};
		let amount = 417_833_502_851_010_881_059_847_767;
		let asset_fee = Permill::from_parts(10_000);
		let slip = TradeSlipFees {
			asset_in_hub_reserve: 427_508_491_980_858,
			asset_in_delta: SignedBalance::Positive(427_508_491_980_857),
			asset_out_hub_reserve: 9_023_183_798_064_148,
			asset_out_delta: SignedBalance::zero(),
			asset_in_max_slip_fee: Permill::from_parts(300_000),
			asset_out_max_slip_fee: Permill::from_parts(700_000),
		};

		let changes = calculate_buy_state_changes(
			&in_state,
			&out_state,
			amount,
			asset_fee,
			Permill::from_parts(327_522),
			Permill::zero(),
			Some(&slip),
		);

		assert!(changes.map_or(true, |c| is_funded(
			&out_state,
			amount,
			asset_fee,
			*c.asset_out.delta_hub_reserve
		)));
	}

	// At an in-side cap of 100 % the capped fee can take the whole trade.
	#[test]
	fn calculate_buy_state_changes_should_not_underfund_asset_out_when_asset_in_cap_is_full() {
		let in_state = AssetReserveState {
			reserve: 1_000,
			hub_reserve: 10,
			shares: 0,
			protocol_shares: 0,
		};
		let out_state = AssetReserveState {
			reserve: 1_000,
			hub_reserve: 1,
			shares: 0,
			protocol_shares: 0,
		};
		let slip = TradeSlipFees {
			asset_in_hub_reserve: 2,
			asset_in_delta: SignedBalance::Positive(1),
			asset_out_hub_reserve: 0,
			asset_out_delta: SignedBalance::zero(),
			asset_in_max_slip_fee: Permill::from_percent(100),
			asset_out_max_slip_fee: Permill::zero(),
		};

		let changes = calculate_buy_state_changes(
			&in_state,
			&out_state,
			1,
			Permill::zero(),
			Permill::zero(),
			Permill::zero(),
			Some(&slip),
		);

		assert!(changes.map_or(true, |c| is_funded(
			&out_state,
			1,
			Permill::zero(),
			*c.asset_out.delta_hub_reserve
		)));
	}
}
