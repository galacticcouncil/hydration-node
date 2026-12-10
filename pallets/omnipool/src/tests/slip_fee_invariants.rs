use super::*;
use crate::types::{SlipFeeConfig, SlipFeeLevels};
use crate::FixedU128;
use hydradx_traits::router::{PoolType, TradeExecution};
use proptest::prelude::*;
use sp_runtime::DispatchError;

use super::slip_fee_level::last_protocol_fee;

pub const ONE: Balance = 1_000_000_000_000;

// Starting from 1m units as tiny pools push the slip-fee inversion past its discriminant threshold and the math returns Overflow.
const BALANCE_RANGE: (Balance, Balance) = (500_000 * ONE, 10_000_000 * ONE);

fn asset_reserve() -> impl Strategy<Value = Balance> {
	BALANCE_RANGE.0..BALANCE_RANGE.1
}

fn trade_amount() -> impl Strategy<Value = Balance> {
	1000..5000 * ONE
}

fn price() -> impl Strategy<Value = FixedU128> {
	(0.1f64..2f64).prop_map(FixedU128::from_float)
}

fn fee() -> impl Strategy<Value = Permill> {
	(
		0u32..=30u32,
		prop_oneof![Just(1000u32), Just(10000u32), Just(100_000u32)],
	)
		.prop_map(|(n, d)| Permill::from_rational(n, d))
}

fn withdrawal_fee() -> impl Strategy<Value = Permill> {
	(0u32..100u32).prop_map(Permill::from_percent)
}

fn max_slip_fee() -> impl Strategy<Value = Permill> {
	(1u32..=50u32).prop_map(Permill::from_percent)
}

/// Independent (in, out) levels per pool asset: HDX, DAI and the four tokens. Half the cases keep
/// every asset at the default, which independent draws would practically never produce; the rest
/// is split between lowered, raised and arbitrary levels.
fn slip_fee_levels() -> impl Strategy<Value = [(u8, u8); 6]> {
	prop_oneof![
		3 => Just([(100u8, 100u8); 6]),
		1 => prop::array::uniform6((0..=100u8, 0..=100u8)),
		1 => prop::array::uniform6((100..=u8::MAX, 100..=u8::MAX)),
		1 => prop::array::uniform6((any::<u8>(), any::<u8>())),
	]
}

fn set_slip_fee_levels(levels: [(u8, u8); 6]) {
	for (asset_id, (level_in, level_out)) in [HDX, DAI, 100, 200, 300, 400].into_iter().zip(levels) {
		SlipFeeLevel::<Test>::insert(asset_id, SlipFeeLevels { level_in, level_out });
	}
}

fn sum_asset_hub_liquidity() -> Balance {
	<Assets<Test>>::iter().fold(0, |acc, v| acc + v.1.hub_reserve)
}

#[derive(Clone, Debug)]
struct PoolToken {
	asset_id: AssetId,
	amount: Balance,
	price: FixedU128,
}

fn pool_token(asset_id: AssetId) -> impl Strategy<Value = PoolToken> {
	(asset_reserve(), price()).prop_map(move |(reserve, price)| PoolToken {
		asset_id,
		amount: reserve,
		price,
	})
}

// ---------------------------------------------------------------------------
// Sell invariants with slip fees
// ---------------------------------------------------------------------------

proptest! {
	#![proptest_config(ProptestConfig::with_cases(100))]
	#[test]
	fn sell_invariants_with_slip_fees(amount in trade_amount(),
		stable_price in price(),
		stable_reserve in asset_reserve(),
		native_reserve in asset_reserve(),
		token_1 in pool_token(100),
		token_2 in pool_token(200),
		token_3 in pool_token(300),
		token_4 in pool_token(400),
		asset_fee in fee(),
		protocol_fee in fee(),
		slip_max in max_slip_fee(),
		levels in slip_fee_levels(),
	) {
		let lp1: u64 = 100;
		let lp2: u64 = 200;
		let lp3: u64 = 300;
		let lp4: u64 = 400;
		let seller: u64 = 500;

		ExtBuilder::default()
			.with_endowed_accounts(vec![
				(Omnipool::protocol_account(), DAI, stable_reserve),
				(Omnipool::protocol_account(), HDX, native_reserve),
				(lp1, 100, token_1.amount + 2 * ONE),
				(lp2, 200, token_2.amount + 2 * ONE),
				(lp3, 300, token_3.amount + 2 * ONE),
				(lp4, 400, token_4.amount + 2 * ONE),
				(seller, 200, amount + 200 * ONE),
			])
			.with_registered_asset(100)
			.with_registered_asset(200)
			.with_registered_asset(300)
			.with_registered_asset(400)
			.with_asset_fee(asset_fee)
			.with_protocol_fee(protocol_fee)
			.with_initial_pool(
				stable_price,
				FixedU128::from(1),
			)
			.with_token(token_1.asset_id, token_1.price, lp1, token_1.amount)
			.with_token(token_2.asset_id, token_2.price, lp2, token_2.amount)
			.with_token(token_3.asset_id, token_3.price, lp3, token_3.amount)
			.with_token(token_4.asset_id, token_4.price, lp4, token_4.amount)
			.build()
			.execute_with(|| {
				SlipFee::<Test>::put(SlipFeeConfig { max_slip_fee: slip_max });
				set_slip_fee_levels(levels);

				let old_state_200 = Omnipool::load_asset_state(200).unwrap();
				let old_state_300 = Omnipool::load_asset_state(300).unwrap();
				let old_hub_liquidity = Tokens::free_balance(LRNA, &Omnipool::protocol_account());
				let old_asset_hub_liquidity = sum_asset_hub_liquidity();

				assert_eq!(old_hub_liquidity, old_asset_hub_liquidity);

				assert_ok!(Omnipool::sell(RuntimeOrigin::signed(seller), 200, 300, amount, Balance::zero()));

				let new_state_200 = Omnipool::load_asset_state(200).unwrap();
				let new_state_300 = Omnipool::load_asset_state(300).unwrap();

				assert_ne!(new_state_200.reserve, old_state_200.reserve);
				assert_ne!(new_state_300.reserve, old_state_300.reserve);

				// Asset invariant (R * Q) does not decrease
				assert_asset_invariant_not_decreased!(&old_state_200, &new_state_200, "Invariant 200");
				assert_asset_invariant_not_decreased!(&old_state_300, &new_state_300, "Invariant 300");

				// Hub liquidity equals sum of asset hub_reserves
				let new_hub_liquidity = Tokens::free_balance(LRNA, &Omnipool::protocol_account());
				let new_asset_hub_liquidity = sum_asset_hub_liquidity();
				assert_eq!(new_hub_liquidity, new_asset_hub_liquidity, "Assets hub liquidity");
			});
	}
}

proptest! {
	#![proptest_config(ProptestConfig::with_cases(100))]
	#[test]
	fn sell_invariants_with_slip_fees_and_on_trade_withdrawal(amount in trade_amount(),
		stable_price in price(),
		stable_reserve in asset_reserve(),
		native_reserve in asset_reserve(),
		token_1 in pool_token(100),
		token_2 in pool_token(200),
		token_3 in pool_token(300),
		token_4 in pool_token(400),
		asset_fee in fee(),
		protocol_fee in fee(),
		slip_max in max_slip_fee(),
		levels in slip_fee_levels(),
	) {
		let lp1: u64 = 100;
		let lp2: u64 = 200;
		let lp3: u64 = 300;
		let lp4: u64 = 400;
		let seller: u64 = 500;

		ExtBuilder::default()
			.with_endowed_accounts(vec![
				(Omnipool::protocol_account(), DAI, stable_reserve),
				(Omnipool::protocol_account(), HDX, native_reserve),
				(lp1, 100, token_1.amount + 2 * ONE),
				(lp2, 200, token_2.amount + 2 * ONE),
				(lp3, 300, token_3.amount + 2 * ONE),
				(lp4, 400, token_4.amount + 2 * ONE),
				(seller, 200, amount + 200 * ONE),
			])
			.with_registered_asset(100)
			.with_registered_asset(200)
			.with_registered_asset(300)
			.with_registered_asset(400)
			.with_asset_fee(asset_fee)
			.with_protocol_fee(protocol_fee)
			.with_on_trade_withdrawal(Permill::from_percent(100))
			.with_initial_pool(
				stable_price,
				FixedU128::from(1),
			)
			.with_token(token_1.asset_id, token_1.price, lp1, token_1.amount)
			.with_token(token_2.asset_id, token_2.price, lp2, token_2.amount)
			.with_token(token_3.asset_id, token_3.price, lp3, token_3.amount)
			.with_token(token_4.asset_id, token_4.price, lp4, token_4.amount)
			.build()
			.execute_with(|| {
				SlipFee::<Test>::put(SlipFeeConfig { max_slip_fee: slip_max });
				set_slip_fee_levels(levels);

				let old_state_200 = Omnipool::load_asset_state(200).unwrap();
				let old_state_300 = Omnipool::load_asset_state(300).unwrap();
				let old_hub_liquidity = Tokens::free_balance(LRNA, &Omnipool::protocol_account());
				let old_asset_hub_liquidity = sum_asset_hub_liquidity();

				assert_eq!(old_hub_liquidity, old_asset_hub_liquidity);

				assert_ok!(Omnipool::sell(RuntimeOrigin::signed(seller), 200, 300, amount, Balance::zero()));

				let new_state_200 = Omnipool::load_asset_state(200).unwrap();
				let new_state_300 = Omnipool::load_asset_state(300).unwrap();

				assert_ne!(new_state_200.reserve, old_state_200.reserve);
				assert_ne!(new_state_300.reserve, old_state_300.reserve);

				assert_asset_invariant_not_decreased!(&old_state_200, &new_state_200, "Invariant 200");
				assert_asset_invariant_not_decreased!(&old_state_300, &new_state_300, "Invariant 300");

				let new_hub_liquidity = Tokens::free_balance(LRNA, &Omnipool::protocol_account());
				let new_asset_hub_liquidity = sum_asset_hub_liquidity();
				assert_eq!(new_hub_liquidity, new_asset_hub_liquidity, "Assets hub liquidity");
			});
	}
}

// ---------------------------------------------------------------------------
// Buy invariants with slip fees
// ---------------------------------------------------------------------------

proptest! {
	#![proptest_config(ProptestConfig::with_cases(100))]
	#[test]
	fn buy_invariants_with_slip_fees(amount in trade_amount(),
		stable_price in price(),
		stable_reserve in asset_reserve(),
		native_reserve in asset_reserve(),
		token_1 in pool_token(100),
		token_2 in pool_token(200),
		token_3 in pool_token(300),
		token_4 in pool_token(400),
		asset_fee in fee(),
		protocol_fee in fee(),
		slip_max in max_slip_fee(),
		levels in slip_fee_levels(),
	) {
		let lp1: u64 = 100;
		let lp2: u64 = 200;
		let lp3: u64 = 300;
		let lp4: u64 = 400;
		let buyer: u64 = 500;

		ExtBuilder::default()
			.with_endowed_accounts(vec![
				(Omnipool::protocol_account(), DAI, stable_reserve),
				(Omnipool::protocol_account(), HDX, native_reserve),
				(lp1, 100, token_1.amount + 2 * ONE),
				(lp2, 200, token_2.amount + 2 * ONE),
				(lp3, 300, token_3.amount + 2 * ONE),
				(lp4, 400, token_4.amount + 2 * ONE),
				(buyer, 200, amount * 1000 + 200 * ONE),
			])
			.with_registered_asset(100)
			.with_registered_asset(200)
			.with_registered_asset(300)
			.with_registered_asset(400)
			.with_asset_fee(asset_fee)
			.with_protocol_fee(protocol_fee)
			.with_initial_pool(
				stable_price,
				FixedU128::from(1),
			)
			.with_token(token_1.asset_id, token_1.price, lp1, token_1.amount)
			.with_token(token_2.asset_id, token_2.price, lp2, token_2.amount)
			.with_token(token_3.asset_id, token_3.price, lp3, token_3.amount)
			.with_token(token_4.asset_id, token_4.price, lp4, token_4.amount)
			.build()
			.execute_with(|| {
				SlipFee::<Test>::put(SlipFeeConfig { max_slip_fee: slip_max });
				set_slip_fee_levels(levels);

				let old_state_200 = Omnipool::load_asset_state(200).unwrap();
				let old_state_300 = Omnipool::load_asset_state(300).unwrap();
				let old_hub_liquidity = Tokens::free_balance(LRNA, &Omnipool::protocol_account());
				let old_asset_hub_liquidity = sum_asset_hub_liquidity();

				assert_eq!(old_hub_liquidity, old_asset_hub_liquidity);

				assert_ok!(Omnipool::buy(RuntimeOrigin::signed(buyer), 300, 200, amount, Balance::MAX));

				let new_state_200 = Omnipool::load_asset_state(200).unwrap();
				let new_state_300 = Omnipool::load_asset_state(300).unwrap();

				assert_ne!(new_state_200.reserve, old_state_200.reserve);
				assert_ne!(new_state_300.reserve, old_state_300.reserve);

				assert_asset_invariant_not_decreased!(&old_state_200, &new_state_200, "Invariant 200");
				assert_asset_invariant_not_decreased!(&old_state_300, &new_state_300, "Invariant 300");

				let new_hub_liquidity = Tokens::free_balance(LRNA, &Omnipool::protocol_account());
				let new_asset_hub_liquidity = sum_asset_hub_liquidity();
				assert_eq!(new_hub_liquidity, new_asset_hub_liquidity, "Assets hub liquidity");
			});
	}
}

proptest! {
	#![proptest_config(ProptestConfig::with_cases(100))]
	#[test]
	fn buy_invariants_with_slip_fees_and_on_trade_withdrawal(amount in trade_amount(),
		stable_price in price(),
		stable_reserve in asset_reserve(),
		native_reserve in asset_reserve(),
		token_1 in pool_token(100),
		token_2 in pool_token(200),
		token_3 in pool_token(300),
		token_4 in pool_token(400),
		asset_fee in fee(),
		protocol_fee in fee(),
		slip_max in max_slip_fee(),
		levels in slip_fee_levels(),
	) {
		let lp1: u64 = 100;
		let lp2: u64 = 200;
		let lp3: u64 = 300;
		let lp4: u64 = 400;
		let buyer: u64 = 500;

		ExtBuilder::default()
			.with_endowed_accounts(vec![
				(Omnipool::protocol_account(), DAI, stable_reserve),
				(Omnipool::protocol_account(), HDX, native_reserve),
				(lp1, 100, token_1.amount + 2 * ONE),
				(lp2, 200, token_2.amount + 2 * ONE),
				(lp3, 300, token_3.amount + 2 * ONE),
				(lp4, 400, token_4.amount + 2 * ONE),
				(buyer, 200, amount * 1000 + 200 * ONE),
			])
			.with_registered_asset(100)
			.with_registered_asset(200)
			.with_registered_asset(300)
			.with_registered_asset(400)
			.with_asset_fee(asset_fee)
			.with_protocol_fee(protocol_fee)
			.with_on_trade_withdrawal(Permill::from_percent(100))
			.with_initial_pool(
				stable_price,
				FixedU128::from(1),
			)
			.with_token(token_1.asset_id, token_1.price, lp1, token_1.amount)
			.with_token(token_2.asset_id, token_2.price, lp2, token_2.amount)
			.with_token(token_3.asset_id, token_3.price, lp3, token_3.amount)
			.with_token(token_4.asset_id, token_4.price, lp4, token_4.amount)
			.build()
			.execute_with(|| {
				SlipFee::<Test>::put(SlipFeeConfig { max_slip_fee: slip_max });
				set_slip_fee_levels(levels);

				let old_state_200 = Omnipool::load_asset_state(200).unwrap();
				let old_state_300 = Omnipool::load_asset_state(300).unwrap();
				let old_hub_liquidity = Tokens::free_balance(LRNA, &Omnipool::protocol_account());
				let old_asset_hub_liquidity = sum_asset_hub_liquidity();

				assert_eq!(old_hub_liquidity, old_asset_hub_liquidity);

				assert_ok!(Omnipool::buy(RuntimeOrigin::signed(buyer), 300, 200, amount, Balance::MAX));

				let new_state_200 = Omnipool::load_asset_state(200).unwrap();
				let new_state_300 = Omnipool::load_asset_state(300).unwrap();

				assert_ne!(new_state_200.reserve, old_state_200.reserve);
				assert_ne!(new_state_300.reserve, old_state_300.reserve);

				assert_asset_invariant_not_decreased!(&old_state_200, &new_state_200, "Invariant 200");
				assert_asset_invariant_not_decreased!(&old_state_300, &new_state_300, "Invariant 300");

				let new_hub_liquidity = Tokens::free_balance(LRNA, &Omnipool::protocol_account());
				let new_asset_hub_liquidity = sum_asset_hub_liquidity();
				assert_eq!(new_hub_liquidity, new_asset_hub_liquidity, "Assets hub liquidity");
			});
	}
}

// ---------------------------------------------------------------------------
// Sell hub asset (LRNA) invariants with slip fees
// ---------------------------------------------------------------------------

proptest! {
	#![proptest_config(ProptestConfig::with_cases(100))]
	#[test]
	fn sell_hub_invariants_with_slip_fees(amount in trade_amount(),
		stable_price in price(),
		stable_reserve in asset_reserve(),
		native_reserve in asset_reserve(),
		token_1 in pool_token(100),
		token_2 in pool_token(200),
		token_3 in pool_token(300),
		token_4 in pool_token(400),
		asset_fee in fee(),
		protocol_fee in fee(),
		slip_max in max_slip_fee(),
		levels in slip_fee_levels(),
	) {
		let lp1: u64 = 100;
		let lp2: u64 = 200;
		let lp3: u64 = 300;
		let lp4: u64 = 400;
		let seller: u64 = 500;

		ExtBuilder::default()
			.with_endowed_accounts(vec![
				(Omnipool::protocol_account(), DAI, stable_reserve),
				(Omnipool::protocol_account(), HDX, native_reserve),
				(lp1, 100, token_1.amount + 2 * ONE),
				(lp2, 200, token_2.amount + 2 * ONE),
				(lp3, 300, token_3.amount + 2 * ONE),
				(lp4, 400, token_4.amount + 2 * ONE),
				(seller, LRNA, amount + 200 * ONE),
			])
			.with_registered_asset(100)
			.with_registered_asset(200)
			.with_registered_asset(300)
			.with_registered_asset(400)
			.with_asset_fee(asset_fee)
			.with_asset_fee(protocol_fee)
			.with_initial_pool(
				stable_price,
				FixedU128::from(1),
			)
			.with_token(token_1.asset_id, token_1.price, lp1, token_1.amount)
			.with_token(token_2.asset_id, token_2.price, lp2, token_2.amount)
			.with_token(token_3.asset_id, token_3.price, lp3, token_3.amount)
			.with_token(token_4.asset_id, token_4.price, lp4, token_4.amount)
			.build()
			.execute_with(|| {
				SlipFee::<Test>::put(SlipFeeConfig { max_slip_fee: slip_max });
				set_slip_fee_levels(levels);

				let old_state_300 = Omnipool::load_asset_state(300).unwrap();
				let old_hub_liquidity = Tokens::free_balance(LRNA, &Omnipool::protocol_account());
				let old_asset_hub_liquidity = sum_asset_hub_liquidity();

				assert_eq!(old_hub_liquidity, old_asset_hub_liquidity);

				assert_ok!(Omnipool::sell(RuntimeOrigin::signed(seller), LRNA, 300, amount, Balance::zero()));

				let new_state_300 = Omnipool::load_asset_state(300).unwrap();

				assert_ne!(new_state_300.reserve, old_state_300.reserve);
				assert_asset_invariant_not_decreased!(&old_state_300, &new_state_300, "Invariant 300");

				let new_hub_liquidity = Tokens::free_balance(LRNA, &Omnipool::protocol_account());
				let new_asset_hub_liquidity = sum_asset_hub_liquidity();
				assert_eq!(new_hub_liquidity, new_asset_hub_liquidity, "Assets hub liquidity");
			});
	}
}

proptest! {
	#![proptest_config(ProptestConfig::with_cases(100))]
	#[test]
	fn sell_hub_invariants_with_slip_fees_and_on_trade_fee_withdrawal(amount in trade_amount(),
		stable_price in price(),
		stable_reserve in asset_reserve(),
		native_reserve in asset_reserve(),
		token_1 in pool_token(100),
		token_2 in pool_token(200),
		token_3 in pool_token(300),
		token_4 in pool_token(400),
		asset_fee in fee(),
		protocol_fee in fee(),
		slip_max in max_slip_fee(),
		levels in slip_fee_levels(),
	) {
		let lp1: u64 = 100;
		let lp2: u64 = 200;
		let lp3: u64 = 300;
		let lp4: u64 = 400;
		let seller: u64 = 500;

		ExtBuilder::default()
			.with_endowed_accounts(vec![
				(Omnipool::protocol_account(), DAI, stable_reserve),
				(Omnipool::protocol_account(), HDX, native_reserve),
				(lp1, 100, token_1.amount + 2 * ONE),
				(lp2, 200, token_2.amount + 2 * ONE),
				(lp3, 300, token_3.amount + 2 * ONE),
				(lp4, 400, token_4.amount + 2 * ONE),
				(seller, LRNA, amount + 200 * ONE),
			])
			.with_registered_asset(100)
			.with_registered_asset(200)
			.with_registered_asset(300)
			.with_registered_asset(400)
			.with_asset_fee(asset_fee)
			.with_asset_fee(protocol_fee)
			.with_on_trade_withdrawal(Permill::from_percent(100))
			.with_initial_pool(
				stable_price,
				FixedU128::from(1),
			)
			.with_token(token_1.asset_id, token_1.price, lp1, token_1.amount)
			.with_token(token_2.asset_id, token_2.price, lp2, token_2.amount)
			.with_token(token_3.asset_id, token_3.price, lp3, token_3.amount)
			.with_token(token_4.asset_id, token_4.price, lp4, token_4.amount)
			.build()
			.execute_with(|| {
				SlipFee::<Test>::put(SlipFeeConfig { max_slip_fee: slip_max });
				set_slip_fee_levels(levels);

				let old_state_300 = Omnipool::load_asset_state(300).unwrap();
				let old_hub_liquidity = Tokens::free_balance(LRNA, &Omnipool::protocol_account());
				let old_asset_hub_liquidity = sum_asset_hub_liquidity();

				assert_eq!(old_hub_liquidity, old_asset_hub_liquidity);

				assert_ok!(Omnipool::sell(RuntimeOrigin::signed(seller), LRNA, 300, amount, Balance::zero()));

				let new_state_300 = Omnipool::load_asset_state(300).unwrap();

				assert_ne!(new_state_300.reserve, old_state_300.reserve);
				assert_asset_invariant_not_decreased!(&old_state_300, &new_state_300, "Invariant 300");

				let new_hub_liquidity = Tokens::free_balance(LRNA, &Omnipool::protocol_account());
				let new_asset_hub_liquidity = sum_asset_hub_liquidity();
				assert_eq!(new_hub_liquidity, new_asset_hub_liquidity, "Assets hub liquidity");
			});
	}
}

// ---------------------------------------------------------------------------
// Buy hub asset (LRNA) invariants with slip fees
// ---------------------------------------------------------------------------

proptest! {
	#![proptest_config(ProptestConfig::with_cases(100))]
	#[test]
	fn buy_hub_invariants_with_slip_fees(amount in trade_amount(),
		stable_price in price(),
		stable_reserve in asset_reserve(),
		native_reserve in asset_reserve(),
		token_1 in pool_token(100),
		token_2 in pool_token(200),
		token_3 in pool_token(300),
		token_4 in pool_token(400),
		asset_fee in fee(),
		protocol_fee in fee(),
		slip_max in max_slip_fee(),
		levels in slip_fee_levels(),
	) {
		let lp1: u64 = 100;
		let lp2: u64 = 200;
		let lp3: u64 = 300;
		let lp4: u64 = 400;
		let seller: u64 = 500;

		ExtBuilder::default()
			.with_endowed_accounts(vec![
				(Omnipool::protocol_account(), DAI, stable_reserve),
				(Omnipool::protocol_account(), HDX, native_reserve),
				(lp1, 100, token_1.amount + 2 * ONE),
				(lp2, 200, token_2.amount + 2 * ONE),
				(lp3, 300, token_3.amount + 2 * ONE),
				(lp4, 400, token_4.amount + 2 * ONE),
				(seller, LRNA, 100_000 * ONE),
			])
			.with_registered_asset(100)
			.with_registered_asset(200)
			.with_registered_asset(300)
			.with_registered_asset(400)
			.with_asset_fee(asset_fee)
			.with_asset_fee(protocol_fee)
			.with_initial_pool(
				stable_price,
				FixedU128::from(1),
			)
			.with_token(token_1.asset_id, token_1.price, lp1, token_1.amount)
			.with_token(token_2.asset_id, token_2.price, lp2, token_2.amount)
			.with_token(token_3.asset_id, token_3.price, lp3, token_3.amount)
			.with_token(token_4.asset_id, token_4.price, lp4, token_4.amount)
			.build()
			.execute_with(|| {
				SlipFee::<Test>::put(SlipFeeConfig { max_slip_fee: slip_max });
				set_slip_fee_levels(levels);

				let old_state_300 = Omnipool::load_asset_state(300).unwrap();
				let old_hub_liquidity = Tokens::free_balance(LRNA, &Omnipool::protocol_account());
				let old_asset_hub_liquidity = sum_asset_hub_liquidity();

				assert_eq!(old_hub_liquidity, old_asset_hub_liquidity);

				assert_ok!(Omnipool::buy(RuntimeOrigin::signed(seller), 300, LRNA, amount, Balance::MAX));

				let new_state_300 = Omnipool::load_asset_state(300).unwrap();

				assert_ne!(new_state_300.reserve, old_state_300.reserve);
				assert_asset_invariant_not_decreased!(&old_state_300, &new_state_300, "Invariant 300");

				// Total hub asset liquidity has not changed
				let new_hub_liquidity = Tokens::free_balance(LRNA, &Omnipool::protocol_account());

				assert!(old_hub_liquidity < new_hub_liquidity, "Total Hub liquidity increased incorrectly!");
			});
	}
}

proptest! {
	#![proptest_config(ProptestConfig::with_cases(100))]
	#[test]
	fn buy_hub_invariants_with_slip_fees_and_on_trade_fee_withdrawal(amount in trade_amount(),
		stable_price in price(),
		stable_reserve in asset_reserve(),
		native_reserve in asset_reserve(),
		token_1 in pool_token(100),
		token_2 in pool_token(200),
		token_3 in pool_token(300),
		token_4 in pool_token(400),
		asset_fee in fee(),
		protocol_fee in fee(),
		slip_max in max_slip_fee(),
		levels in slip_fee_levels(),
	) {
		let lp1: u64 = 100;
		let lp2: u64 = 200;
		let lp3: u64 = 300;
		let lp4: u64 = 400;
		let seller: u64 = 500;

		ExtBuilder::default()
			.with_endowed_accounts(vec![
				(Omnipool::protocol_account(), DAI, stable_reserve),
				(Omnipool::protocol_account(), HDX, native_reserve),
				(lp1, 100, token_1.amount + 2 * ONE),
				(lp2, 200, token_2.amount + 2 * ONE),
				(lp3, 300, token_3.amount + 2 * ONE),
				(lp4, 400, token_4.amount + 2 * ONE),
				(seller, LRNA, 100_000 * ONE),
			])
			.with_registered_asset(100)
			.with_registered_asset(200)
			.with_registered_asset(300)
			.with_registered_asset(400)
			.with_asset_fee(asset_fee)
			.with_asset_fee(protocol_fee)
			.with_on_trade_withdrawal(Permill::from_percent(100))
			.with_initial_pool(
				stable_price,
				FixedU128::from(1),
			)
			.with_token(token_1.asset_id, token_1.price, lp1, token_1.amount)
			.with_token(token_2.asset_id, token_2.price, lp2, token_2.amount)
			.with_token(token_3.asset_id, token_3.price, lp3, token_3.amount)
			.with_token(token_4.asset_id, token_4.price, lp4, token_4.amount)
			.build()
			.execute_with(|| {
				SlipFee::<Test>::put(SlipFeeConfig { max_slip_fee: slip_max });
				set_slip_fee_levels(levels);

				let old_state_300 = Omnipool::load_asset_state(300).unwrap();
				let old_hub_liquidity = Tokens::free_balance(LRNA, &Omnipool::protocol_account());
				let old_asset_hub_liquidity = sum_asset_hub_liquidity();

				assert_eq!(old_hub_liquidity, old_asset_hub_liquidity);

				assert_ok!(Omnipool::buy(RuntimeOrigin::signed(seller), 300, LRNA, amount, Balance::MAX));

				let new_state_300 = Omnipool::load_asset_state(300).unwrap();

				assert_ne!(new_state_300.reserve, old_state_300.reserve);
				assert_asset_invariant_not_decreased!(&old_state_300, &new_state_300, "Invariant 300");

				// Total hub asset liquidity has not changed
				let new_hub_liquidity = Tokens::free_balance(LRNA, &Omnipool::protocol_account());

				assert!(old_hub_liquidity < new_hub_liquidity, "Total Hub liquidity increased incorrectly!");
			});
	}
}

// ---------------------------------------------------------------------------
// Native asset (HDX) trades with slip fees
// ---------------------------------------------------------------------------

proptest! {
	#![proptest_config(ProptestConfig::with_cases(100))]
	#[test]
	fn sell_native_for_asset_invariants_with_slip_fees(amount in trade_amount(),
		stable_price in price(),
		stable_reserve in asset_reserve(),
		native_reserve in asset_reserve(),
		token_1 in pool_token(100),
		token_2 in pool_token(200),
		token_3 in pool_token(300),
		token_4 in pool_token(400),
		asset_fee in fee(),
		protocol_fee in fee(),
		withdraw_fee in withdrawal_fee(),
		slip_max in max_slip_fee(),
		levels in slip_fee_levels(),
	) {
		let lp1: u64 = 100;
		let lp2: u64 = 200;
		let lp3: u64 = 300;
		let lp4: u64 = 400;
		let seller: u64 = 500;

		ExtBuilder::default()
			.with_endowed_accounts(vec![
				(Omnipool::protocol_account(), DAI, stable_reserve),
				(Omnipool::protocol_account(), HDX, native_reserve),
				(lp1, 100, token_1.amount + 2 * ONE),
				(lp2, 200, token_2.amount + 2 * ONE),
				(lp3, 300, token_3.amount + 2 * ONE),
				(lp4, 400, token_4.amount + 2 * ONE),
				(seller, HDX, amount + 200 * ONE),
			])
			.with_registered_asset(100)
			.with_registered_asset(200)
			.with_registered_asset(300)
			.with_registered_asset(400)
			.with_asset_fee(asset_fee)
			.with_protocol_fee(protocol_fee)
			.with_burn_fee(Permill::from_percent(50))
			.with_on_trade_withdrawal(withdraw_fee)
			.with_initial_pool(
				stable_price,
				FixedU128::from(1),
			)
			.with_token(token_1.asset_id, token_1.price, lp1, token_1.amount)
			.with_token(token_2.asset_id, token_2.price, lp2, token_2.amount)
			.with_token(token_3.asset_id, token_3.price, lp3, token_3.amount)
			.with_token(token_4.asset_id, token_4.price, lp4, token_4.amount)
			.build()
			.execute_with(|| {
				SlipFee::<Test>::put(SlipFeeConfig { max_slip_fee: slip_max });
				set_slip_fee_levels(levels);

				let old_state_hdx = Omnipool::load_asset_state(HDX).unwrap();
				let old_state_300 = Omnipool::load_asset_state(300).unwrap();
				let old_hub_liquidity = Tokens::free_balance(LRNA, &Omnipool::protocol_account());
				let old_asset_hub_liquidity = sum_asset_hub_liquidity();

				assert_eq!(old_hub_liquidity, old_asset_hub_liquidity);

				assert_ok!(Omnipool::sell(RuntimeOrigin::signed(seller), HDX, 300, amount, Balance::zero()));

				let new_state_hdx = Omnipool::load_asset_state(HDX).unwrap();
				let new_state_300 = Omnipool::load_asset_state(300).unwrap();

				assert_ne!(new_state_hdx.reserve, old_state_hdx.reserve);
				assert_ne!(new_state_300.reserve, old_state_300.reserve);

				assert_asset_invariant_not_decreased!(&old_state_hdx, &new_state_hdx, "Invariant HDX");
				assert_asset_invariant_not_decreased!(&old_state_300, &new_state_300, "Invariant 300");

				let new_hub_liquidity = Tokens::free_balance(LRNA, &Omnipool::protocol_account());
				let new_asset_hub_liquidity = sum_asset_hub_liquidity();
				assert_eq!(new_hub_liquidity, new_asset_hub_liquidity, "Assets hub liquidity");
			});
	}
}

proptest! {
	#![proptest_config(ProptestConfig::with_cases(100))]
	#[test]
	fn sell_asset_for_native_invariants_with_slip_fees(amount in trade_amount(),
		stable_price in price(),
		stable_reserve in asset_reserve(),
		native_reserve in asset_reserve(),
		token_1 in pool_token(100),
		token_2 in pool_token(200),
		token_3 in pool_token(300),
		token_4 in pool_token(400),
		asset_fee in fee(),
		protocol_fee in fee(),
		withdraw_fee in withdrawal_fee(),
		slip_max in max_slip_fee(),
		levels in slip_fee_levels(),
	) {
		let lp1: u64 = 100;
		let lp2: u64 = 200;
		let lp3: u64 = 300;
		let lp4: u64 = 400;
		let seller: u64 = 500;

		ExtBuilder::default()
			.with_endowed_accounts(vec![
				(Omnipool::protocol_account(), DAI, stable_reserve),
				(Omnipool::protocol_account(), HDX, native_reserve),
				(lp1, 100, token_1.amount + 2 * ONE),
				(lp2, 200, token_2.amount + 2 * ONE),
				(lp3, 300, token_3.amount + 2 * ONE),
				(lp4, 400, token_4.amount + 2 * ONE),
				(seller, 200, amount + 200 * ONE),
			])
			.with_registered_asset(100)
			.with_registered_asset(200)
			.with_registered_asset(300)
			.with_registered_asset(400)
			.with_asset_fee(asset_fee)
			.with_protocol_fee(protocol_fee)
			.with_burn_fee(Permill::from_percent(50))
			.with_on_trade_withdrawal(withdraw_fee)
			.with_initial_pool(
				stable_price,
				FixedU128::from(1),
			)
			.with_token(token_1.asset_id, token_1.price, lp1, token_1.amount)
			.with_token(token_2.asset_id, token_2.price, lp2, token_2.amount)
			.with_token(token_3.asset_id, token_3.price, lp3, token_3.amount)
			.with_token(token_4.asset_id, token_4.price, lp4, token_4.amount)
			.build()
			.execute_with(|| {
				SlipFee::<Test>::put(SlipFeeConfig { max_slip_fee: slip_max });
				set_slip_fee_levels(levels);

				let old_state_200 = Omnipool::load_asset_state(200).unwrap();
				let old_state_hdx = Omnipool::load_asset_state(HDX).unwrap();
				let old_hub_liquidity = Tokens::free_balance(LRNA, &Omnipool::protocol_account());
				let old_asset_hub_liquidity = sum_asset_hub_liquidity();

				assert_eq!(old_hub_liquidity, old_asset_hub_liquidity);

				assert_ok!(Omnipool::sell(RuntimeOrigin::signed(seller), 200, HDX, amount, Balance::zero()));

				let new_state_200 = Omnipool::load_asset_state(200).unwrap();
				let new_state_hdx = Omnipool::load_asset_state(HDX).unwrap();

				assert_ne!(new_state_200.reserve, old_state_200.reserve);
				assert_ne!(new_state_hdx.reserve, old_state_hdx.reserve);

				assert_asset_invariant_not_decreased!(&old_state_200, &new_state_200, "Invariant 200");
				assert_asset_invariant_not_decreased!(&old_state_hdx, &new_state_hdx, "Invariant HDX");

				let new_hub_liquidity = Tokens::free_balance(LRNA, &Omnipool::protocol_account());
				let new_asset_hub_liquidity = sum_asset_hub_liquidity();
				assert_eq!(new_hub_liquidity, new_asset_hub_liquidity, "Assets hub liquidity");
			});
	}
}

proptest! {
	#![proptest_config(ProptestConfig::with_cases(100))]
	#[test]
	fn buy_native_with_asset_invariants_with_slip_fees(amount in trade_amount(),
		stable_price in price(),
		stable_reserve in asset_reserve(),
		native_reserve in asset_reserve(),
		token_1 in pool_token(100),
		token_2 in pool_token(200),
		token_3 in pool_token(300),
		token_4 in pool_token(400),
		asset_fee in fee(),
		protocol_fee in fee(),
		withdraw_fee in withdrawal_fee(),
		slip_max in max_slip_fee(),
		levels in slip_fee_levels(),
	) {
		let lp1: u64 = 100;
		let lp2: u64 = 200;
		let lp3: u64 = 300;
		let lp4: u64 = 400;
		let buyer: u64 = 500;

		ExtBuilder::default()
			.with_endowed_accounts(vec![
				(Omnipool::protocol_account(), DAI, stable_reserve),
				(Omnipool::protocol_account(), HDX, native_reserve),
				(lp1, 100, token_1.amount + 2 * ONE),
				(lp2, 200, token_2.amount + 2 * ONE),
				(lp3, 300, token_3.amount + 2 * ONE),
				(lp4, 400, token_4.amount + 2 * ONE),
				(buyer, 200, amount * 1000 + 200 * ONE),
			])
			.with_registered_asset(100)
			.with_registered_asset(200)
			.with_registered_asset(300)
			.with_registered_asset(400)
			.with_asset_fee(asset_fee)
			.with_protocol_fee(protocol_fee)
			.with_burn_fee(Permill::from_percent(50))
			.with_on_trade_withdrawal(withdraw_fee)
			.with_initial_pool(
				stable_price,
				FixedU128::from(1),
			)
			.with_token(token_1.asset_id, token_1.price, lp1, token_1.amount)
			.with_token(token_2.asset_id, token_2.price, lp2, token_2.amount)
			.with_token(token_3.asset_id, token_3.price, lp3, token_3.amount)
			.with_token(token_4.asset_id, token_4.price, lp4, token_4.amount)
			.build()
			.execute_with(|| {
				SlipFee::<Test>::put(SlipFeeConfig { max_slip_fee: slip_max });
				set_slip_fee_levels(levels);

				let old_state_200 = Omnipool::load_asset_state(200).unwrap();
				let old_state_hdx = Omnipool::load_asset_state(HDX).unwrap();
				let old_hub_liquidity = Tokens::free_balance(LRNA, &Omnipool::protocol_account());
				let old_asset_hub_liquidity = sum_asset_hub_liquidity();

				assert_eq!(old_hub_liquidity, old_asset_hub_liquidity);

				assert_ok!(Omnipool::buy(RuntimeOrigin::signed(buyer), HDX, 200, amount, Balance::MAX));

				let new_state_200 = Omnipool::load_asset_state(200).unwrap();
				let new_state_hdx = Omnipool::load_asset_state(HDX).unwrap();

				assert_ne!(new_state_200.reserve, old_state_200.reserve);
				assert_ne!(new_state_hdx.reserve, old_state_hdx.reserve);

				assert_asset_invariant_not_decreased!(&old_state_200, &new_state_200, "Invariant 200");
				assert_asset_invariant_not_decreased!(&old_state_hdx, &new_state_hdx, "Invariant HDX");

				let new_hub_liquidity = Tokens::free_balance(LRNA, &Omnipool::protocol_account());
				let new_asset_hub_liquidity = sum_asset_hub_liquidity();
				assert_eq!(new_hub_liquidity, new_asset_hub_liquidity, "Assets hub liquidity");
			});
	}
}

proptest! {
	#![proptest_config(ProptestConfig::with_cases(100))]
	#[test]
	fn buy_asset_with_native_invariants_with_slip_fees(amount in trade_amount(),
		stable_price in price(),
		stable_reserve in asset_reserve(),
		native_reserve in asset_reserve(),
		token_1 in pool_token(100),
		token_2 in pool_token(200),
		token_3 in pool_token(300),
		token_4 in pool_token(400),
		asset_fee in fee(),
		protocol_fee in fee(),
		withdraw_fee in withdrawal_fee(),
		slip_max in max_slip_fee(),
		levels in slip_fee_levels(),
	) {
		let lp1: u64 = 100;
		let lp2: u64 = 200;
		let lp3: u64 = 300;
		let lp4: u64 = 400;
		let buyer: u64 = 500;

		ExtBuilder::default()
			.with_endowed_accounts(vec![
				(Omnipool::protocol_account(), DAI, stable_reserve),
				(Omnipool::protocol_account(), HDX, native_reserve),
				(lp1, 100, token_1.amount + 2 * ONE),
				(lp2, 200, token_2.amount + 2 * ONE),
				(lp3, 300, token_3.amount + 2 * ONE),
				(lp4, 400, token_4.amount + 2 * ONE),
				(buyer, HDX, amount * 1000 + 200 * ONE),
			])
			.with_registered_asset(100)
			.with_registered_asset(200)
			.with_registered_asset(300)
			.with_registered_asset(400)
			.with_asset_fee(asset_fee)
			.with_protocol_fee(protocol_fee)
			.with_burn_fee(Permill::from_percent(50))
			.with_on_trade_withdrawal(withdraw_fee)
			.with_initial_pool(
				stable_price,
				FixedU128::from(1),
			)
			.with_token(token_1.asset_id, token_1.price, lp1, token_1.amount)
			.with_token(token_2.asset_id, token_2.price, lp2, token_2.amount)
			.with_token(token_3.asset_id, token_3.price, lp3, token_3.amount)
			.with_token(token_4.asset_id, token_4.price, lp4, token_4.amount)
			.build()
			.execute_with(|| {
				SlipFee::<Test>::put(SlipFeeConfig { max_slip_fee: slip_max });
				set_slip_fee_levels(levels);

				let old_state_hdx = Omnipool::load_asset_state(HDX).unwrap();
				let old_state_300 = Omnipool::load_asset_state(300).unwrap();
				let old_hub_liquidity = Tokens::free_balance(LRNA, &Omnipool::protocol_account());
				let old_asset_hub_liquidity = sum_asset_hub_liquidity();

				assert_eq!(old_hub_liquidity, old_asset_hub_liquidity);

				assert_ok!(Omnipool::buy(RuntimeOrigin::signed(buyer), 300, HDX, amount, Balance::MAX));

				let new_state_hdx = Omnipool::load_asset_state(HDX).unwrap();
				let new_state_300 = Omnipool::load_asset_state(300).unwrap();

				assert_ne!(new_state_hdx.reserve, old_state_hdx.reserve);
				assert_ne!(new_state_300.reserve, old_state_300.reserve);

				assert_asset_invariant_not_decreased!(&old_state_hdx, &new_state_hdx, "Invariant HDX");
				assert_asset_invariant_not_decreased!(&old_state_300, &new_state_300, "Invariant 300");

				let new_hub_liquidity = Tokens::free_balance(LRNA, &Omnipool::protocol_account());
				let new_asset_hub_liquidity = sum_asset_hub_liquidity();
				assert_eq!(new_hub_liquidity, new_asset_hub_liquidity, "Assets hub liquidity");
			});
	}
}

// ---------------------------------------------------------------------------
// Add / remove liquidity invariants with slip fees
// ---------------------------------------------------------------------------

proptest! {
	#![proptest_config(ProptestConfig::with_cases(100))]
	#[test]
	fn add_liquidity_invariants_with_slip_fees(amount in trade_amount(),
		stable_price in price(),
		stable_reserve in asset_reserve(),
		native_reserve in asset_reserve(),
		token_1 in pool_token(100),
		token_2 in pool_token(200),
		token_3 in pool_token(300),
		token_4 in pool_token(400),
		asset_fee in fee(),
		protocol_fee in fee(),
		buy_amount in trade_amount(),
		slip_max in max_slip_fee(),
		levels in slip_fee_levels(),
	) {
		let lp1: u64 = 100;
		let lp2: u64 = 200;
		let lp3: u64 = 300;
		let lp4: u64 = 400;
		let seller: u64 = 500;
		let buyer: u64 = 600;

		ExtBuilder::default()
			.with_endowed_accounts(vec![
				(Omnipool::protocol_account(), DAI, stable_reserve),
				(Omnipool::protocol_account(), HDX, native_reserve),
				(Omnipool::protocol_account(), token_1.asset_id, token_1.amount),
				(Omnipool::protocol_account(), token_2.asset_id, token_2.amount),
				(Omnipool::protocol_account(), token_3.asset_id, token_3.amount),
				(Omnipool::protocol_account(), token_4.asset_id, token_4.amount),
				(lp1, 100, token_1.amount + 2 * ONE),
				(lp2, 200, token_2.amount + 2 * ONE),
				(lp3, 300, token_3.amount + 2 * ONE),
				(lp4, 400, token_4.amount + 2 * ONE),
				(seller, 200, amount + 200 * ONE),
				(buyer, LRNA, 200_000 * ONE),
			])
			.with_registered_asset(100)
			.with_registered_asset(200)
			.with_registered_asset(300)
			.with_registered_asset(400)
			.with_asset_fee(asset_fee)
			.with_asset_fee(protocol_fee)
			.with_initial_pool(
				stable_price,
				FixedU128::from(1),
			)
			.build()
			.execute_with(|| {
				assert_ok!(Omnipool::add_token(RuntimeOrigin::root(), token_1.asset_id, token_1.price, Permill::from_percent(100), lp1));
				assert_ok!(Omnipool::add_token(RuntimeOrigin::root(), token_2.asset_id, token_2.price, Permill::from_percent(100), lp2));
				assert_ok!(Omnipool::add_token(RuntimeOrigin::root(), token_3.asset_id, token_3.price, Permill::from_percent(100), lp3));
				assert_ok!(Omnipool::add_token(RuntimeOrigin::root(), token_4.asset_id, token_4.price, Permill::from_percent(100), lp4));

				SlipFee::<Test>::put(SlipFeeConfig { max_slip_fee: slip_max });
				set_slip_fee_levels(levels);

				assert_ok!(Omnipool::buy(RuntimeOrigin::signed(buyer), 300, LRNA, buy_amount, Balance::MAX));

				let old_state_200 = Omnipool::load_asset_state(200).unwrap();
				assert_ok!(Omnipool::add_liquidity(RuntimeOrigin::signed(seller), 200, amount));
				let new_state_200 = Omnipool::load_asset_state(200).unwrap();

				// Price should not change
				assert_eq_approx!(old_state_200.price().unwrap(),
						new_state_200.price().unwrap(),
						FixedU128::from_float(0.0000000001),
						"Price has changed after add liquidity");
			});
	}
}

proptest! {
	#![proptest_config(ProptestConfig::with_cases(100))]
	#[test]
	fn remove_all_liquidity_invariants_with_slip_fees(amount in trade_amount(),
		stable_price in price(),
		stable_reserve in asset_reserve(),
		native_reserve in asset_reserve(),
		token_1 in pool_token(100),
		token_2 in pool_token(200),
		token_3 in pool_token(300),
		token_4 in pool_token(400),
		asset_fee in fee(),
		protocol_fee in fee(),
		buy_amount in trade_amount(),
		slip_max in max_slip_fee(),
		levels in slip_fee_levels(),
	) {
		let lp1: u64 = 100;
		let lp2: u64 = 200;
		let lp3: u64 = 300;
		let lp4: u64 = 400;
		let seller: u64 = 500;
		let buyer: u64 = 600;

		ExtBuilder::default()
			.with_endowed_accounts(vec![
				(Omnipool::protocol_account(), DAI, stable_reserve),
				(Omnipool::protocol_account(), HDX, native_reserve),
				(lp1, 100, token_1.amount + 2 * ONE),
				(lp2, 200, token_2.amount + 2 * ONE),
				(lp3, 300, token_3.amount + 2 * ONE),
				(lp4, 400, token_4.amount + 2 * ONE),
				(seller, 200, amount + 200 * ONE),
				(buyer, DAI, 200_000_000 * ONE),
			])
			.with_registered_asset(100)
			.with_registered_asset(200)
			.with_registered_asset(300)
			.with_registered_asset(400)
			.with_asset_fee(asset_fee)
			.with_asset_fee(protocol_fee)
			.with_initial_pool(
				stable_price,
				FixedU128::from(1),
			)
			.with_token(token_1.asset_id, token_1.price, lp1, token_1.amount)
			.with_token(token_2.asset_id, token_2.price, lp2, token_2.amount)
			.with_token(token_3.asset_id, token_3.price, lp3, token_3.amount)
			.with_token(token_4.asset_id, token_4.price, lp4, token_4.amount)
			.build()
			.execute_with(|| {
				SlipFee::<Test>::put(SlipFeeConfig { max_slip_fee: slip_max });
				set_slip_fee_levels(levels);

				let position_id = <NextPositionId<Test>>::get();
				assert_ok!(Omnipool::add_liquidity(RuntimeOrigin::signed(seller), 200, amount));
				let position = <Positions<Test>>::get(position_id).unwrap();
				let before_buy_state_200 = Omnipool::load_asset_state(200).unwrap();

				assert_ok!(Omnipool::buy(RuntimeOrigin::signed(buyer), 200, DAI, buy_amount, Balance::MAX));
				let old_state_200 = Omnipool::load_asset_state(200).unwrap();

				assert_asset_invariant_not_decreased!(&before_buy_state_200, &old_state_200, "Invariant 200");

				assert_ok!(Omnipool::remove_liquidity(RuntimeOrigin::signed(seller), position_id, position.shares));
				let new_state_200 = Omnipool::load_asset_state(200).unwrap();

				// Price should not change
				assert_eq_approx!(old_state_200.price().unwrap(),
						new_state_200.price().unwrap(),
						FixedU128::from_float(0.0000000001),
						"Price has changed after remove liquidity");
			});
	}
}

// ---------------------------------------------------------------------------
// Slip fee level per direction
// ---------------------------------------------------------------------------

const TRADER: u64 = 500;

/// The buy-side inverses round up; same allowance as the math crate's level properties.
const INVERSE_TOLERANCE: Balance = 5;

#[derive(Clone, Debug)]
struct Pool {
	stable_price: FixedU128,
	stable_reserve: Balance,
	native_reserve: Balance,
	token_200: PoolToken,
	token_300: PoolToken,
	asset_fee: Permill,
	protocol_fee: Permill,
	slip_max: Permill,
}

fn pool() -> impl Strategy<Value = Pool> {
	(
		price(),
		asset_reserve(),
		asset_reserve(),
		pool_token(200),
		pool_token(300),
		fee(),
		fee(),
		max_slip_fee(),
	)
		.prop_map(
			|(
				stable_price,
				stable_reserve,
				native_reserve,
				token_200,
				token_300,
				asset_fee,
				protocol_fee,
				slip_max,
			)| {
				Pool {
					stable_price,
					stable_reserve,
					native_reserve,
					token_200,
					token_300,
					asset_fee,
					protocol_fee,
					slip_max,
				}
			},
		)
}

/// Every trade buys token 300, paying with token 200 or with the hub asset.
#[derive(Clone, Copy, Debug)]
enum Kind {
	Sell,
	Buy,
	SellHub,
	BuyHub,
}

impl Kind {
	fn asset_in(self) -> AssetId {
		match self {
			Kind::Sell | Kind::Buy => 200,
			Kind::SellHub | Kind::BuyHub => LRNA,
		}
	}

	fn is_sell(self) -> bool {
		matches!(self, Kind::Sell | Kind::SellHub)
	}

	fn is_hub(self) -> bool {
		matches!(self, Kind::SellHub | Kind::BuyHub)
	}
}

fn kind() -> impl Strategy<Value = Kind> {
	prop_oneof![
		Just(Kind::Sell),
		Just(Kind::Buy),
		Just(Kind::SellHub),
		Just(Kind::BuyHub)
	]
}

/// A sell earlier in the same block, at default levels: 300 for 200 when `true` (against the measured
/// trade's flow on both assets), 200 for 300 otherwise.
type Prior = Option<(bool, Balance)>;

fn prior() -> impl Strategy<Value = Prior> {
	prop::option::of((any::<bool>(), trade_amount()))
}

/// (in, out) levels of tokens 200 and 300.
type TradeLevels = [(u8, u8); 2];

fn trade_levels() -> impl Strategy<Value = TradeLevels> {
	prop::array::uniform2((any::<u8>(), any::<u8>()))
}

/// (amount received for a sell or paid for a buy, protocol fee from the event).
type Outcome = Result<(Balance, Balance), DispatchError>;

impl Pool {
	fn ext(&self) -> sp_io::TestExternalities {
		ExtBuilder::default()
			.with_endowed_accounts(vec![
				(Omnipool::protocol_account(), DAI, self.stable_reserve),
				(Omnipool::protocol_account(), HDX, self.native_reserve),
				(200, 200, self.token_200.amount + 2 * ONE),
				(300, 300, self.token_300.amount + 2 * ONE),
				(TRADER, 200, 1_000_000_000 * ONE),
				(TRADER, 300, 1_000_000_000 * ONE),
				(TRADER, LRNA, 1_000_000 * ONE),
			])
			.with_registered_asset(200)
			.with_registered_asset(300)
			.with_asset_fee(self.asset_fee)
			.with_protocol_fee(self.protocol_fee)
			.with_initial_pool(self.stable_price, FixedU128::from(1))
			.with_token(200, self.token_200.price, 200, self.token_200.amount)
			.with_token(300, self.token_300.price, 300, self.token_300.amount)
			.build()
	}

	/// Enables the slip fee when `slip`, runs `prior`, then sets `levels`.
	fn prepare_block(&self, slip: bool, prior: Prior, levels: TradeLevels) {
		if slip {
			SlipFee::<Test>::put(SlipFeeConfig {
				max_slip_fee: self.slip_max,
			});
		}
		if let Some((against, amount)) = prior {
			let (asset_in, asset_out) = if against { (300, 200) } else { (200, 300) };
			let _ = Omnipool::sell(RuntimeOrigin::signed(TRADER), asset_in, asset_out, amount, 0);
		}
		for (asset_id, (level_in, level_out)) in [200, 300].into_iter().zip(levels) {
			SlipFeeLevel::<Test>::insert(asset_id, SlipFeeLevels { level_in, level_out });
		}
	}

	fn execute(&self, slip: bool, prior: Prior, levels: TradeLevels, kind: Kind, amount: Balance) -> Outcome {
		let mut outcome = Err(DispatchError::Other("not run"));
		self.ext().execute_with(|| {
			self.prepare_block(slip, prior, levels);
			outcome = trade(kind, amount);
		});
		outcome
	}

	fn quote_and_execute(
		&self,
		prior: Prior,
		levels: TradeLevels,
		kind: Kind,
		amount: Balance,
	) -> (Option<Balance>, Outcome) {
		let mut result = (None, Err(DispatchError::Other("not run")));
		self.ext().execute_with(|| {
			self.prepare_block(true, prior, levels);
			result = (quote(kind, amount), trade(kind, amount));
		});
		result
	}
}

fn quote(kind: Kind, amount: Balance) -> Option<Balance> {
	if kind.is_sell() {
		<Omnipool as TradeExecution<RuntimeOrigin, AccountId, AssetId, Balance>>::calculate_out_given_in(
			PoolType::Omnipool,
			kind.asset_in(),
			300,
			amount,
		)
		.ok()
	} else {
		<Omnipool as TradeExecution<RuntimeOrigin, AccountId, AssetId, Balance>>::calculate_in_given_out(
			PoolType::Omnipool,
			kind.asset_in(),
			300,
			amount,
		)
		.ok()
	}
}

/// Executes the trade and, when it succeeds, asserts the pool invariants of the existing properties.
fn trade(kind: Kind, amount: Balance) -> Outcome {
	let asset_in = kind.asset_in();
	let old_in = Omnipool::load_asset_state(asset_in).ok();
	let old_300 = Omnipool::load_asset_state(300).unwrap();
	let old_hub_liquidity = Tokens::free_balance(LRNA, &Omnipool::protocol_account());
	assert_eq!(old_hub_liquidity, sum_asset_hub_liquidity());

	let origin = RuntimeOrigin::signed(TRADER);
	let amount = if kind.is_sell() {
		let before = Tokens::free_balance(300, &TRADER);
		Omnipool::sell(origin, asset_in, 300, amount, 0)?;
		Tokens::free_balance(300, &TRADER) - before
	} else {
		let before = Tokens::free_balance(asset_in, &TRADER);
		Omnipool::buy(origin, 300, asset_in, amount, Balance::MAX)?;
		before - Tokens::free_balance(asset_in, &TRADER)
	};

	let new_300 = Omnipool::load_asset_state(300).unwrap();
	assert_asset_invariant_not_decreased!(&old_300, &new_300, "Invariant 300");
	if let Some(old_in) = old_in {
		let new_in = Omnipool::load_asset_state(asset_in).unwrap();
		assert_asset_invariant_not_decreased!(&old_in, &new_in, "Invariant 200");
	}
	let new_hub_liquidity = Tokens::free_balance(LRNA, &Omnipool::protocol_account());
	if matches!(kind, Kind::BuyHub) {
		assert!(
			old_hub_liquidity < new_hub_liquidity,
			"Total Hub liquidity increased incorrectly!"
		);
	} else {
		assert_eq!(new_hub_liquidity, sum_asset_hub_liquidity(), "Assets hub liquidity");
	}
	Ok((amount, last_protocol_fee()))
}

/// Applies `level` to the role level of the asset on the raised side: the in level of token 200 when
/// `raise_in` (and the trade is not a hub trade), otherwise the out level of token 300.
fn with_role_level(mut levels: TradeLevels, kind: Kind, raise_in: bool, level: u8) -> TradeLevels {
	if raise_in && !kind.is_hub() {
		levels[0].0 = level;
	} else {
		levels[1].1 = level;
	}
	levels
}

proptest! {
	#![proptest_config(ProptestConfig::with_cases(100))]
	#[test]
	fn trade_should_ignore_off_role_levels_when_levels_are_independent(
		pool in pool(),
		kind in kind(),
		amount in trade_amount(),
		prior in prior(),
		levels in trade_levels(),
	) {
		let [(in_200, _), (_, out_300)] = levels;
		let actual = pool.execute(true, prior, levels, kind, amount);
		let oracle = pool.execute(true, prior, [(in_200, in_200), (out_300, out_300)], kind, amount);
		prop_assert_eq!(actual, oracle);
	}
}

proptest! {
	#![proptest_config(ProptestConfig::with_cases(100))]
	#[test]
	fn sell_should_not_receive_more_when_role_level_rises(
		pool in pool(),
		hub in any::<bool>(),
		amount in trade_amount(),
		prior in prior(),
		levels in trade_levels(),
		raise_in in any::<bool>(),
		a in any::<u8>(),
		b in any::<u8>(),
	) {
		let kind = if hub { Kind::SellHub } else { Kind::Sell };
		let (low, high) = (a.min(b), a.max(b));
		let low_outcome = pool.execute(true, prior, with_role_level(levels, kind, raise_in, low), kind, amount);
		let high_outcome = pool.execute(true, prior, with_role_level(levels, kind, raise_in, high), kind, amount);
		// A higher level may make the fee infeasible; a lower one must then stay feasible.
		prop_assume!(high_outcome.is_ok());
		prop_assert!(low_outcome.is_ok(), "level {} failed with {:?}, level {} succeeded", low, low_outcome, high);
		prop_assert!(low_outcome.unwrap().0 >= high_outcome.unwrap().0);
	}
}

proptest! {
	#![proptest_config(ProptestConfig::with_cases(100))]
	#[test]
	fn buy_should_not_pay_less_when_role_level_rises(
		pool in pool(),
		hub in any::<bool>(),
		amount in trade_amount(),
		prior in prior(),
		levels in trade_levels(),
		raise_in in any::<bool>(),
		a in any::<u8>(),
		b in any::<u8>(),
	) {
		let kind = if hub { Kind::BuyHub } else { Kind::Buy };
		let (low, high) = (a.min(b), a.max(b));
		let low_outcome = pool.execute(true, prior, with_role_level(levels, kind, raise_in, low), kind, amount);
		let high_outcome = pool.execute(true, prior, with_role_level(levels, kind, raise_in, high), kind, amount);
		prop_assume!(high_outcome.is_ok());
		prop_assert!(low_outcome.is_ok(), "level {} failed with {:?}, level {} succeeded", low, low_outcome, high);
		prop_assert!(low_outcome.unwrap().0 <= high_outcome.unwrap().0 + INVERSE_TOLERANCE);
	}
}

proptest! {
	#![proptest_config(ProptestConfig::with_cases(100))]
	#[test]
	fn trade_should_equal_disabled_slip_fee_when_role_levels_are_zero(
		pool in pool(),
		kind in kind(),
		amount in trade_amount(),
		out_200 in any::<u8>(),
		in_300 in any::<u8>(),
	) {
		let levels = [(0, out_200), (in_300, 0)];
		let zeroed = pool.execute(true, None, levels, kind, amount);
		let disabled = pool.execute(false, None, levels, kind, amount);
		prop_assert!(zeroed.is_ok(), "{:?}", zeroed);
		prop_assert_eq!(zeroed, disabled);
	}
}

proptest! {
	#![proptest_config(ProptestConfig::with_cases(100))]
	#[test]
	fn router_quote_should_equal_execution_when_levels_are_independent(
		pool in pool(),
		kind in kind(),
		amount in trade_amount(),
		prior in prior(),
		levels in trade_levels(),
	) {
		let (quote, executed) = pool.quote_and_execute(prior, levels, kind, amount);
		prop_assert_eq!(quote, executed.ok().map(|(amount, _)| amount));
	}
}
