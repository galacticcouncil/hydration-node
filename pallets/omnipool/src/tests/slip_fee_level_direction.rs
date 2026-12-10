use super::slip_fee_level::{enable_slip_fee, last_protocol_fee};
use super::*;
use crate::types::SlipFeeLevels;
use codec::{Decode, Encode};
use frame_support::{assert_noop, assert_ok};
use hydra_dx_math::omnipool::types::TradeSlipFees;
use hydradx_traits::router::{PoolType, TradeExecution};
use sp_runtime::{ArithmeticError, DispatchError, Permill};

const TOKEN: AssetId = 100;
const TRADER: AccountId = 10;
const CAP: Permill = Permill::from_percent(50);

/// The pool of `slip_fee_level.rs` with zero fees, plus a trader holding every traded asset.
fn ext() -> sp_io::TestExternalities {
	ExtBuilder::default()
		.with_endowed_accounts(vec![
			(Omnipool::protocol_account(), DAI, 1000 * ONE),
			(Omnipool::protocol_account(), HDX, NATIVE_AMOUNT),
			(LP2, TOKEN, 2000 * ONE),
			(LP1, TOKEN, 5000 * ONE),
			(LP1, HDX, 5000 * ONE),
			(LP3, LRNA, 500 * ONE),
			(TRADER, TOKEN, 10_000 * ONE),
			(TRADER, HDX, 10_000 * ONE),
			(TRADER, LRNA, 1_000 * ONE),
		])
		.with_registered_asset(TOKEN)
		.with_initial_pool(FixedU128::from_float(0.5), FixedU128::from(1))
		.with_token(TOKEN, FixedU128::from_float(0.65), LP2, 2000 * ONE)
		.build()
}

fn set_levels(asset_id: AssetId, level_in: u8, level_out: u8) {
	assert_ok!(Omnipool::set_asset_slip_fee_level(
		RuntimeOrigin::root(),
		asset_id,
		level_in,
		level_out
	));
}

#[derive(Clone, Copy, Debug)]
enum Side {
	Sell,
	Buy,
}

/// `amount` is the amount sold for a sell and the amount bought for a buy.
#[derive(Clone, Copy, Debug)]
struct Swap {
	side: Side,
	asset_in: AssetId,
	asset_out: AssetId,
	amount: Balance,
}

const fn sell(asset_in: AssetId, asset_out: AssetId, amount: Balance) -> Swap {
	Swap {
		side: Side::Sell,
		asset_in,
		asset_out,
		amount,
	}
}

const fn buy(asset_in: AssetId, asset_out: AssetId, amount: Balance) -> Swap {
	Swap {
		side: Side::Buy,
		asset_in,
		asset_out,
		amount,
	}
}

type Outcome = Result<(Balance, Balance), DispatchError>;

impl Swap {
	/// (amount received for a sell or paid for a buy, protocol fee from the event).
	fn execute(self) -> Outcome {
		let origin = RuntimeOrigin::signed(TRADER);
		match self.side {
			Side::Sell => {
				let before = Tokens::free_balance(self.asset_out, &TRADER);
				Omnipool::sell(origin, self.asset_in, self.asset_out, self.amount, 0)?;
				Ok((
					Tokens::free_balance(self.asset_out, &TRADER) - before,
					last_protocol_fee(),
				))
			}
			Side::Buy => {
				let before = Tokens::free_balance(self.asset_in, &TRADER);
				Omnipool::buy(origin, self.asset_out, self.asset_in, self.amount, Balance::MAX)?;
				Ok((
					before - Tokens::free_balance(self.asset_in, &TRADER),
					last_protocol_fee(),
				))
			}
		}
	}

	fn quote(self) -> Balance {
		match self.side {
			Side::Sell => {
				<Omnipool as TradeExecution<RuntimeOrigin, AccountId, AssetId, Balance>>::calculate_out_given_in(
					PoolType::Omnipool,
					self.asset_in,
					self.asset_out,
					self.amount,
				)
			}
			Side::Buy => {
				<Omnipool as TradeExecution<RuntimeOrigin, AccountId, AssetId, Balance>>::calculate_in_given_out(
					PoolType::Omnipool,
					self.asset_in,
					self.asset_out,
					self.amount,
				)
			}
		}
		.expect("quote")
	}
}

const SELL_TOKEN_FOR_HDX: Swap = sell(TOKEN, HDX, 50 * ONE);
const BUY_HDX_WITH_TOKEN: Swap = buy(TOKEN, HDX, 10 * ONE);
const SELL_HDX_FOR_TOKEN: Swap = sell(HDX, TOKEN, 50 * ONE);
const BUY_TOKEN_WITH_HDX: Swap = buy(HDX, TOKEN, 10 * ONE);
const SELL_HUB_FOR_TOKEN: Swap = sell(LRNA, TOKEN, 50 * ONE);
const BUY_TOKEN_WITH_HUB: Swap = buy(LRNA, TOKEN, 10 * ONE);

/// Runs `swap` in a fresh pool with the slip fee enabled and `levels` set as (asset, in, out).
fn run_with_cap(cap: Permill, levels: &[(AssetId, u8, u8)], swap: Swap) -> Outcome {
	let mut outcome = Err(DispatchError::Other("not run"));
	ext().execute_with(|| {
		enable_slip_fee(cap);
		for (asset_id, level_in, level_out) in levels {
			set_levels(*asset_id, *level_in, *level_out);
		}
		outcome = swap.execute();
	});
	outcome
}

fn run(levels: &[(AssetId, u8, u8)], swap: Swap) -> Outcome {
	run_with_cap(CAP, levels, swap)
}

/// Runs `swap` with `x` at (`level_in`, `level_out`) and asserts it equals the run with both of x's levels set to
/// the one of its role: the in level when x is sold, the out level when x is bought.
fn run_with_role_oracle(x: AssetId, level_in: u8, level_out: u8, swap: Swap) -> (Balance, Balance) {
	let role_level = if x == swap.asset_in { level_in } else { level_out };
	let actual = run(&[(x, level_in, level_out)], swap);
	assert_eq!(
		actual,
		run(&[(x, role_level, role_level)], swap),
		"{swap:?} with {x} at {level_in}/{level_out}"
	);
	actual.expect("trade")
}

/// Pinned rows are (level_in, level_out, amount, protocol fee) for `x`. Also asserts that the level of the other
/// direction would have given a different result, so the oracle cannot pass by accident.
fn assert_role(x: AssetId, swap: Swap, pinned: &[(u8, u8, Balance, Balance)]) {
	let actual: Vec<(u8, u8, Balance, Balance)> = pinned
		.iter()
		.map(|&(level_in, level_out, _, _)| {
			let result = run_with_role_oracle(x, level_in, level_out, swap);
			let other = if x == swap.asset_in { level_out } else { level_in };
			assert_ne!(Ok(result), run(&[(x, other, other)], swap), "{swap:?}");
			(level_in, level_out, result.0, result.1)
		})
		.collect();
	assert_eq!(actual, pinned);
}

// ---------------------------------------------------------------------------
// Extrinsic and storage
// ---------------------------------------------------------------------------

#[test]
fn set_asset_slip_fee_level_should_store_both_levels_when_levels_differ() {
	ext().execute_with(|| {
		set_levels(TOKEN, 200, 10);
		assert!(SlipFeeLevel::<Test>::contains_key(TOKEN));
		assert_eq!(
			SlipFeeLevel::<Test>::get(TOKEN),
			SlipFeeLevels {
				level_in: 200,
				level_out: 10
			}
		);
	});
}

#[test]
fn set_asset_slip_fee_level_should_remove_entry_when_both_levels_are_full() {
	ext().execute_with(|| {
		set_levels(TOKEN, 200, 10);
		set_levels(TOKEN, 100, 100);
		assert!(!SlipFeeLevel::<Test>::contains_key(TOKEN));
		assert_eq!(SlipFeeLevel::<Test>::get(TOKEN), SlipFeeLevels::default());
	});
}

#[test]
fn set_asset_slip_fee_level_should_keep_entry_when_only_in_level_is_full() {
	ext().execute_with(|| {
		set_levels(TOKEN, 100, 10);
		assert!(SlipFeeLevel::<Test>::contains_key(TOKEN));
		assert_eq!(
			SlipFeeLevel::<Test>::get(TOKEN),
			SlipFeeLevels {
				level_in: 100,
				level_out: 10
			}
		);
	});
}

#[test]
fn set_asset_slip_fee_level_should_keep_entry_when_only_out_level_is_full() {
	ext().execute_with(|| {
		set_levels(TOKEN, 10, 100);
		assert!(SlipFeeLevel::<Test>::contains_key(TOKEN));
		assert_eq!(
			SlipFeeLevel::<Test>::get(TOKEN),
			SlipFeeLevels {
				level_in: 10,
				level_out: 100
			}
		);
	});
}

#[test]
fn set_asset_slip_fee_level_should_emit_event_with_both_levels() {
	ext().execute_with(|| {
		set_levels(TOKEN, 200, 10);
		expect_last_events(vec![Event::AssetSlipFeeLevelSet {
			asset_id: TOKEN,
			level_in: 200,
			level_out: 10,
		}
		.into()]);
	});
}

#[test]
fn set_asset_slip_fee_level_should_fail_when_asset_is_not_in_pool() {
	ext().execute_with(|| {
		assert_noop!(
			Omnipool::set_asset_slip_fee_level(RuntimeOrigin::root(), 1_234, 200, 10),
			Error::<Test>::AssetNotFound
		);
	});
}

#[test]
fn set_asset_slip_fee_level_should_fail_when_asset_is_hub_asset() {
	ext().execute_with(|| {
		assert_noop!(
			Omnipool::set_asset_slip_fee_level(RuntimeOrigin::root(), LRNA, 200, 10),
			Error::<Test>::AssetNotFound
		);
	});
}

#[test]
fn set_asset_slip_fee_level_should_fail_when_origin_is_not_authority() {
	ext().execute_with(|| {
		assert_noop!(
			Omnipool::set_asset_slip_fee_level(RuntimeOrigin::signed(LP1), TOKEN, 200, 10),
			DispatchError::BadOrigin
		);
	});
}

#[test]
fn set_asset_slip_fee_level_should_store_levels_when_out_level_is_above_in_level() {
	ext().execute_with(|| {
		for (level_in, level_out) in [(0, 255), (255, 0), (1, 101), (99, 255)] {
			set_levels(TOKEN, level_in, level_out);
			assert_eq!(SlipFeeLevel::<Test>::get(TOKEN), SlipFeeLevels { level_in, level_out });
		}
	});
}

#[test]
fn slip_fee_levels_should_encode_in_level_as_first_byte() {
	// Older node binaries decode the value as a single u8, so the first byte must be the in level.
	assert_eq!(
		SlipFeeLevels {
			level_in: 200,
			level_out: 10
		}
		.encode(),
		vec![200, 10]
	);
}

#[test]
fn set_asset_slip_fee_level_should_store_in_level_as_first_raw_byte() {
	ext().execute_with(|| {
		set_levels(TOKEN, 200, 10);
		let raw = frame_support::storage::unhashed::get_raw(&SlipFeeLevel::<Test>::hashed_key_for(TOKEN));
		assert_eq!(raw, Some(vec![200, 10]));
	});
}

#[test]
fn set_asset_slip_fee_level_call_should_decode_when_levels_differ() {
	let call = crate::Call::<Test>::set_asset_slip_fee_level {
		asset_id: TOKEN,
		level_in: 200,
		level_out: 10,
	};
	let encoded = call.encode();
	assert_eq!(encoded[encoded.len() - 2..], [200, 10]);
	assert_eq!(crate::Call::<Test>::decode(&mut &encoded[..]), Ok(call));
}

#[test]
fn slip_fee_levels_should_default_to_full_when_asset_has_no_entry() {
	ext().execute_with(|| {
		assert!(!SlipFeeLevel::<Test>::contains_key(TOKEN));
		assert_eq!(
			SlipFeeLevel::<Test>::get(TOKEN),
			SlipFeeLevels {
				level_in: 100,
				level_out: 100
			}
		);
		assert_eq!(SlipFeeLevels::default(), SlipFeeLevel::<Test>::get(TOKEN));
	});
}

#[test]
fn slip_fee_levels_should_read_as_full_when_stored_value_is_single_byte() {
	ext().execute_with(|| {
		frame_support::storage::unhashed::put_raw(&SlipFeeLevel::<Test>::hashed_key_for(TOKEN), &[50]);
		assert_eq!(SlipFeeLevel::<Test>::get(TOKEN), SlipFeeLevels::default());
	});
}

#[test]
fn remove_token_should_clear_slip_fee_levels_when_levels_differ() {
	ExtBuilder::default()
		.with_endowed_accounts(vec![
			(Omnipool::protocol_account(), DAI, 1000 * ONE),
			(Omnipool::protocol_account(), HDX, NATIVE_AMOUNT),
			(LP2, 1_000, 2000 * ONE),
		])
		.with_initial_pool(FixedU128::from_float(0.5), FixedU128::from(1))
		.with_token(1_000, FixedU128::from_float(0.65), LP2, 2000 * ONE)
		.build()
		.execute_with(|| {
			let position_id = <NextPositionId<Test>>::get() - 1;
			set_levels(1_000, 200, 10);
			assert_ok!(Omnipool::set_asset_tradable_state(
				RuntimeOrigin::root(),
				1_000,
				Tradability::FROZEN
			));
			assert_ok!(Omnipool::sacrifice_position(RuntimeOrigin::signed(LP2), position_id));
			assert_ok!(Omnipool::remove_token(RuntimeOrigin::root(), 1_000, LP1));
			assert!(!SlipFeeLevel::<Test>::contains_key(1_000));
		});
}

#[test]
fn remove_asset_should_clear_slip_fee_levels_when_levels_differ() {
	ext().execute_with(|| {
		set_levels(TOKEN, 10, 200);
		assert_ok!(Omnipool::remove_asset(TOKEN));
		assert!(!SlipFeeLevel::<Test>::contains_key(TOKEN));
	});
}

// ---------------------------------------------------------------------------
// Level picked by the asset's role in the trade
// ---------------------------------------------------------------------------

#[test]
fn sell_should_use_in_level_when_asset_is_sold() {
	assert_role(
		HDX,
		SELL_HDX_FOR_TOKEN,
		&[
			(200, 10, 70_434_243_198_358, 2_297_812_440_335),
			(10, 200, 71_065_596_412_178, 1_856_781_862_640),
		],
	);
}

#[test]
fn sell_should_use_out_level_when_asset_is_bought() {
	assert_role(
		HDX,
		SELL_TOKEN_FOR_HDX,
		&[
			(200, 10, 30_809_861_829_619, 802_237_119_229),
			(10, 200, 30_630_554_431_159, 982_651_287_237),
		],
	);
}

#[test]
fn buy_should_use_in_level_when_asset_is_sold() {
	assert_role(
		HDX,
		BUY_TOKEN_WITH_HDX,
		&[
			(200, 10, 6_578_637_264_620, 41_648_946_470),
			(10, 200, 6_570_401_912_587, 33_424_412_464),
		],
	);
}

#[test]
fn buy_should_use_out_level_when_asset_is_bought() {
	assert_role(
		HDX,
		BUY_HDX_WITH_TOKEN,
		&[
			(200, 10, 15_644_404_897_363, 79_927_638_293),
			(10, 200, 15_674_693_494_494, 99_310_511_105),
		],
	);
}

#[test]
fn sell_hub_asset_should_use_out_level_when_asset_is_bought() {
	assert_role(
		TOKEN,
		SELL_HUB_FOR_TOKEN,
		&[
			(200, 10, 73_800_738_007_380, 191_570_881_226),
			(10, 200, 68_965_517_241_380, 3_571_428_571_428),
		],
	);
}

#[test]
fn buy_for_hub_asset_should_use_out_level_when_asset_is_bought() {
	assert_role(
		TOKEN,
		BUY_TOKEN_WITH_HUB,
		&[
			(200, 10, 6_535_947_712_419, 3_284_395_836),
			(10, 200, 6_598_984_771_574, 66_321_454_991),
		],
	);
}

// ---------------------------------------------------------------------------
// Boundaries of each direction, with the other direction at 255 - level
// ---------------------------------------------------------------------------

const BOUNDARY_LEVELS: [u8; 6] = [0, 1, 99, 100, 101, 255];

/// Pinned rows are (level_in, level_out, amount, protocol fee) for `x`, in `BOUNDARY_LEVELS` order of x's role
/// level. The row at level 100 must also equal a run with no entry at all.
fn assert_boundaries(x: AssetId, swap: Swap, pinned: &[(u8, u8, Balance, Balance)]) {
	let actual: Vec<(u8, u8, Balance, Balance)> = BOUNDARY_LEVELS
		.iter()
		.map(|&level| {
			let other = u8::MAX - level;
			let (level_in, level_out) = if x == swap.asset_in {
				(level, other)
			} else {
				(other, level)
			};
			let result = run_with_role_oracle(x, level_in, level_out, swap);
			if level == 100 {
				assert_eq!(Ok(result), run(&[], swap), "{swap:?}");
			}
			(level_in, level_out, result.0, result.1)
		})
		.collect();
	assert_eq!(actual, pinned);
}

#[test]
fn sell_should_apply_in_level_boundaries_when_out_level_differs() {
	assert_boundaries(
		TOKEN,
		SELL_TOKEN_FOR_HDX,
		&[
			(0, 255, 31_507_513_330_101, 100_217_632_373),
			(1, 254, 31_499_875_121_567, 107_904_195_647),
			(99, 156, 30_732_689_218_755, 879_886_871_234),
			(100, 155, 30_724_665_785_933, 887_959_842_171),
			(101, 154, 30_716_638_314_462, 896_036_863_687),
			(255, 0, 29_430_237_661_623, 2_190_209_863_520),
		],
	);
}

#[test]
fn sell_should_apply_out_level_boundaries_when_in_level_differs() {
	assert_boundaries(
		HDX,
		SELL_TOKEN_FOR_HDX,
		&[
			(255, 0, 30_819_357_230_998, 792_682_926_829),
			(254, 1, 30_818_407_427_491, 793_638_611_888),
			(156, 99, 30_725_609_820_026, 887_009_980_116),
			(155, 100, 30_724_665_785_933, 887_959_842_171),
			(154, 101, 30_723_721_809_849, 888_909_645_678),
			(0, 255, 30_579_038_521_445, 1_034_483_977_244),
		],
	);
}

#[test]
fn buy_should_apply_in_level_boundaries_when_out_level_differs() {
	assert_boundaries(
		TOKEN,
		BUY_HDX_WITH_TOKEN,
		&[
			(0, 255, 15_535_187_199_009, 10_030_070_150),
			(1, 254, 15_536_394_189_048, 10_802_565_732),
			(99, 156, 15_657_472_685_252, 88_290_304_728),
			(100, 155, 15_658_737_521_062, 89_099_724_413),
			(101, 154, 15_660_002_967_071, 89_909_533_573),
			(255, 0, 15_862_518_018_089, 219_493_857_041),
		],
	);
}

#[test]
fn buy_should_apply_out_level_boundaries_when_in_level_differs() {
	assert_boundaries(
		HDX,
		BUY_HDX_WITH_TOKEN,
		&[
			(255, 0, 15_642_814_003_263, 78_909_546_054),
			(254, 1, 15_642_973_078_112, 79_011_346_031),
			(156, 99, 15_658_578_125_395, 88_997_720_723),
			(155, 100, 15_658_737_521_062, 89_099_724_413),
			(154, 101, 15_658_896_919_976, 89_201_730_165),
			(0, 255, 15_683_483_150_071, 104_935_250_752),
		],
	);
}

// ---------------------------------------------------------------------------
// Router quotes
// ---------------------------------------------------------------------------

fn quote_and_execute(levels: &[(AssetId, u8, u8)], swap: Swap) -> (Balance, Balance) {
	let mut result = (0, 0);
	ext().execute_with(|| {
		enable_slip_fee(CAP);
		for (asset_id, level_in, level_out) in levels {
			set_levels(*asset_id, *level_in, *level_out);
		}
		let quote = swap.quote();
		result = (quote, swap.execute().expect("trade").0);
	});
	result
}

#[test]
fn router_quote_should_match_execution_when_levels_differ_for_sell() {
	let (quote, executed) = quote_and_execute(&[(TOKEN, 200, 10), (HDX, 10, 200)], SELL_TOKEN_FOR_HDX);
	assert_eq!(quote, executed);
	assert_eq!(quote, 29_812_263_314_802);
}

#[test]
fn router_quote_should_match_execution_when_levels_differ_for_buy() {
	let (quote, executed) = quote_and_execute(&[(TOKEN, 200, 10), (HDX, 10, 200)], BUY_HDX_WITH_TOKEN);
	assert_eq!(quote, executed);
	assert_eq!(quote, 15_804_623_697_572);
}

#[test]
fn router_quote_should_match_execution_when_levels_differ_for_hub_asset_sell() {
	let (quote, executed) = quote_and_execute(&[(TOKEN, 10, 200)], SELL_HUB_FOR_TOKEN);
	assert_eq!(quote, executed);
	assert_eq!(quote, 68_965_517_241_380);
}

#[test]
fn router_quote_should_match_execution_when_levels_differ_for_hub_asset_buy() {
	let (quote, executed) = quote_and_execute(&[(TOKEN, 10, 200)], BUY_TOKEN_WITH_HUB);
	assert_eq!(quote, executed);
	assert_eq!(quote, 6_598_984_771_574);
}

// ---------------------------------------------------------------------------
// Same block, opposing flow
// ---------------------------------------------------------------------------

/// Slip fee parameters for `asset_in` -> `asset_out` from the block's snapshots and deltas, with the levels applied
/// by hand.
fn slip_after_prior_flow(asset_in: AssetId, level_in: u8, asset_out: AssetId, level_out: u8) -> TradeSlipFees {
	let q0 = |asset_id| SlipFeeHubReserveAtBlockStart::<Test>::get(asset_id).expect("snapshot");
	TradeSlipFees {
		asset_in_hub_reserve: q0(asset_in) * 100 / level_in as Balance,
		asset_in_delta: SlipFeeDelta::<Test>::get(asset_in),
		asset_out_hub_reserve: q0(asset_out) * 100 / level_out as Balance,
		asset_out_delta: SlipFeeDelta::<Test>::get(asset_out),
		asset_in_max_slip_fee: CAP,
		asset_out_max_slip_fee: CAP,
	}
}

#[test]
fn sell_should_charge_in_level_on_remaining_flow_when_asset_was_net_bought_in_block() {
	ext().execute_with(|| {
		enable_slip_fee(CAP);
		set_levels(HDX, 200, 10);
		let first = buy(TOKEN, HDX, 100 * ONE).execute().expect("buy");
		assert!(SlipFeeDelta::<Test>::get(HDX).is_positive());

		let second = sell(HDX, TOKEN, 300 * ONE);
		let slip = slip_after_prior_flow(HDX, 200, TOKEN, 100);
		let expected = hydra_dx_math::omnipool::calculate_sell_state_changes(
			&(&Omnipool::load_asset_state(HDX).unwrap()).into(),
			&(&Omnipool::load_asset_state(TOKEN).unwrap()).into(),
			second.amount,
			Permill::zero(),
			Permill::zero(),
			Permill::zero(),
			Some(&slip),
		)
		.unwrap();
		let second = second.execute().expect("sell");

		assert_eq!(second, (*expected.asset_out.delta_reserve, expected.fee.protocol_fee));
		assert!(SlipFeeDelta::<Test>::get(HDX).is_negative());
		assert_eq!(
			(first, second),
			(
				(187_798_002_422_729, 10_580_367_067_476),
				(382_290_749_510_836, 45_770_727_325_035)
			)
		);
	});
}

#[test]
fn buy_should_charge_out_level_on_remaining_flow_when_asset_was_net_sold_in_block() {
	ext().execute_with(|| {
		enable_slip_fee(CAP);
		set_levels(HDX, 200, 10);
		let first = sell(HDX, TOKEN, 100 * ONE).execute().expect("sell");
		assert!(SlipFeeDelta::<Test>::get(HDX).is_negative());

		let second = buy(TOKEN, HDX, 300 * ONE);
		let slip = slip_after_prior_flow(TOKEN, 100, HDX, 10);
		let expected = hydra_dx_math::omnipool::calculate_buy_state_changes(
			&(&Omnipool::load_asset_state(TOKEN).unwrap()).into(),
			&(&Omnipool::load_asset_state(HDX).unwrap()).into(),
			second.amount,
			Permill::zero(),
			Permill::zero(),
			Permill::zero(),
			Some(&slip),
		)
		.unwrap();
		let second = second.execute().expect("buy");

		assert_eq!(second, (*expected.asset_in.delta_reserve, expected.fee.protocol_fee));
		assert!(SlipFeeDelta::<Test>::get(HDX).is_positive());
		assert_eq!(
			(first, second),
			(
				(129_864_044_394_762, 8_736_647_215_587),
				(1_453_347_533_161_390, 304_602_577_168_906)
			)
		);
	});
}

// ---------------------------------------------------------------------------
// Out level above in level
// ---------------------------------------------------------------------------

#[test]
fn buy_should_fail_when_earlier_outflow_reaches_out_scaled_reserve() {
	ext().execute_with(|| {
		enable_slip_fee(Permill::from_percent(90));
		set_levels(TOKEN, 100, 255);
		// 1500 TOKEN take 557 of the 1300 hub reserve out at the in level; the out level leaves 509.8 of it.
		sell(TOKEN, HDX, 1_500 * ONE).execute().expect("sell");
		assert_noop!(
			Omnipool::buy(RuntimeOrigin::signed(TRADER), TOKEN, HDX, ONE, Balance::MAX),
			DispatchError::Arithmetic(ArithmeticError::Overflow)
		);
	});
}

#[test]
fn buy_should_succeed_after_same_outflow_when_out_level_is_full() {
	ext().execute_with(|| {
		enable_slip_fee(Permill::from_percent(90));
		set_levels(TOKEN, 100, 100);
		sell(TOKEN, HDX, 1_500 * ONE).execute().expect("sell");
		assert_eq!(buy(HDX, TOKEN, ONE).execute(), Ok((798_073_674_136, 641_737_263_370)));
	});
}

// ---------------------------------------------------------------------------
// Figures: the slip fee of HDX alone
// ---------------------------------------------------------------------------

/// (in, out) levels on HDX.
const FIGURE_LEVELS: [(u8, u8); 9] = [
	(100, 100),
	(50, 50),
	(200, 200),
	(255, 255),
	(0, 0),
	(200, 10),
	(255, 10),
	(10, 200),
	(10, 255),
];

/// HDX is `asset_in`. The sells are about 0.1%, 1% and 5% of HDX's hub reserve of 10_000; the buy takes about 1%.
const FIGURE_HDX_SOLD: [Swap; 4] = [
	sell(HDX, TOKEN, 10 * ONE),
	sell(HDX, TOKEN, 100 * ONE),
	sell(HDX, TOKEN, 500 * ONE),
	buy(HDX, TOKEN, 143 * ONE),
];

/// HDX is `asset_out`. The sells move about 10, 100 and 500 hub asset into HDX; the buy about 1%.
const FIGURE_HDX_BOUGHT: [Swap; 4] = [
	sell(TOKEN, HDX, 15_500_000_000_000),
	sell(TOKEN, HDX, 167 * ONE),
	sell(TOKEN, HDX, 1_250 * ONE),
	buy(TOKEN, HDX, 100 * ONE),
];

/// HDX at `levels` and TOKEN at (0, 0), with asset and protocol fees at zero: the event's protocol fee is HDX's slip
/// fee alone. Also checks the cap does not bind and the role oracle holds.
fn figure(swap: Swap, (level_in, level_out): (u8, u8)) -> (Balance, Balance) {
	let levels = [(HDX, level_in, level_out), (TOKEN, 0, 0)];
	let result = run(&levels, swap);
	assert_eq!(result, run_with_cap(Permill::one(), &levels, swap), "cap binds");
	let role_level = if swap.asset_in == HDX { level_in } else { level_out };
	assert_eq!(
		result,
		run(&[(HDX, role_level, role_level), (TOKEN, 0, 0)], swap),
		"{swap:?} at {level_in}/{level_out}"
	);
	result.expect("trade")
}

type FigureRow = (u8, u8, [(Balance, Balance); 4]);

fn assert_figures(swaps: [Swap; 4], pinned: &[FigureRow]) {
	let actual: Vec<FigureRow> = FIGURE_LEVELS
		.iter()
		.map(|&levels| (levels.0, levels.1, swaps.map(|swap| figure(swap, levels))))
		.collect();
	assert_eq!(actual, pinned);
}

#[test]
fn figures_pool_should_hold_pinned_reserves_when_built() {
	ext().execute_with(|| {
		let hdx = Omnipool::load_asset_state(HDX).unwrap();
		let token = Omnipool::load_asset_state(TOKEN).unwrap();
		assert_eq!(
			(hdx.reserve, hdx.hub_reserve, token.reserve, token.hub_reserve),
			(10_000 * ONE, 10_000 * ONE, 2_000 * ONE, 1_300 * ONE)
		);
	});
}

#[test]
fn figures_should_match_pinned_values_when_hdx_is_sold() {
	assert_figures(
		FIGURE_HDX_SOLD,
		&[
			(
				100,
				100,
				[
					(15_236_904_117_318, 9_990_009_990),
					(140_226_628_895_185, 990_099_009_900),
					(516_304_347_826_087, 23_809_523_809_523),
					(102_174_509_141_104, 1_033_404_274_374),
				],
			),
			(
				50,
				50,
				[
					(15_244_475_849_757, 4_992_508_740),
					(140_888_229_845_058, 492_586_572_090),
					(526_558_283_419_996, 11_614_401_858_304),
					(101_639_099_895_804, 508_742_829_042),
				],
			),
			(
				200,
				200,
				[
					(15_221_737_740_755, 20_000_020_000),
					(138_881_928_883_863, 2_000_200_020_001),
					(493_683_751_996_515, 50_125_313_283_207),
					(103_298_172_308_426, 2_134_330_224_423),
				],
			),
			(
				255,
				255,
				[
					(15_213_383_185_232, 25_514_072_286),
					(138_129_852_864_341, 2_564_502_260_281),
					(479_865_999_683_107, 65_814_943_863_724),
					(103_948_794_407_767, 2_771_675_108_063),
				],
			),
			(
				0,
				0,
				[
					(15_252_039_960_343, 0),
					(141_542_816_702_052, 0),
					(536_193_029_490_616, 0),
					(101_119_989_556_194, 0),
				],
			),
			(
				200,
				10,
				[
					(15_221_737_740_755, 20_000_020_000),
					(138_881_928_883_863, 2_000_200_020_001),
					(493_683_751_996_515, 50_125_313_283_207),
					(103_298_172_308_426, 2_134_330_224_423),
				],
			),
			(
				255,
				10,
				[
					(15_213_383_185_232, 25_514_072_286),
					(138_129_852_864_341, 2_564_502_260_281),
					(479_865_999_683_107, 65_814_943_863_724),
					(103_948_794_407_767, 2_771_675_108_063),
				],
			),
			(
				10,
				200,
				[
					(15_250_527_747_422, 998_102_706),
					(141_412_455_098_389, 98_126_760_148),
					(534_312_906_996_160, 2_278_423_331_054),
					(101_222_551_340_211, 100_517_596_819),
				],
			),
			(
				10,
				255,
				[
					(15_250_527_747_422, 998_102_706),
					(141_412_455_098_389, 98_126_760_148),
					(534_312_906_996_160, 2_278_423_331_054),
					(101_222_551_340_211, 100_517_596_819),
				],
			),
		],
	);
}

#[test]
fn figures_should_match_pinned_values_when_hdx_is_bought() {
	assert_figures(
		FIGURE_HDX_BOUGHT,
		&[
			(
				100,
				100,
				[
					(9_977_569_038_341, 9_985_056_487),
					(98_216_628_514_037, 993_739_409_734),
					(454_545_454_545_455, 23_809_523_809_523),
					(170_357_751_277_686, 1_030_715_316_429),
				],
			),
			(
				50,
				50,
				[
					(9_982_549_116_990, 4_995_022_641),
					(98_701_334_127_430, 499_346_233_674),
					(465_116_279_069_767, 12_195_121_951_219),
					(169_419_737_399_410, 512_741_629_492),
				],
			),
			(
				200,
				200,
				[
					(9_967_623_772_906, 19_950_187_657),
					(97_261_360_225_434, 1_967_958_472_579),
					(434_782_608_695_652, 45_454_545_454_545),
					(172_265_288_544_361, 2_082_682_495_053),
				],
			),
			(
				255,
				255,
				[
					(9_962_162_323_176, 25_422_538_231),
					(96_743_841_158_288, 2_495_665_679_745),
					(424_628_450_106_157, 56_541_019_955_654),
					(173_332_755_557_484, 2_670_562_546_145),
				],
			),
			(
				0,
				0,
				[
					(9_987_534_169_510, 0),
					(99_190_847_576_882, 0),
					(476_190_476_190_476, 0),
					(168_491_996_630_162, 0),
				],
			),
			(
				200,
				10,
				[
					(9_986_536_760_738, 999_403_991),
					(99_092_556_829_878, 100_269_060_552),
					(473_933_649_289_100, 2_487_562_189_054),
					(168_676_731_044_956, 102_133_570_283),
				],
			),
			(
				255,
				10,
				[
					(9_986_536_760_738, 999_403_991),
					(99_092_556_829_878, 100_269_060_552),
					(473_933_649_289_100, 2_487_562_189_054),
					(168_676_731_044_956, 102_133_570_283),
				],
			),
			(
				10,
				200,
				[
					(9_967_623_772_906, 19_950_187_657),
					(97_261_360_225_434, 1_967_958_472_579),
					(434_782_608_695_652, 45_454_545_454_545),
					(172_265_288_544_361, 2_082_682_495_053),
				],
			),
			(
				10,
				255,
				[
					(9_962_162_323_176, 25_422_538_231),
					(96_743_841_158_288, 2_495_665_679_745),
					(424_628_450_106_157, 56_541_019_955_654),
					(173_332_755_557_484, 2_670_562_546_145),
				],
			),
		],
	);
}

// ---------------------------------------------------------------------------
// Cap binding through the level of the asset's role
// ---------------------------------------------------------------------------

const CAP_10: Permill = Permill::from_percent(10);
const CAP_20: Permill = Permill::from_percent(20);

/// About 101.8 hub asset leaves TOKEN: a rate above 20% on 509.8 (level 255), below 10% on 1300 (level 100).
const SELL_TOKEN_CAPPED: Swap = sell(TOKEN, HDX, 170 * ONE);
/// About 99 hub asset enters TOKEN: a rate above 10% on 509.8, below 10% on 1300.
const SELL_HDX_FOR_TOKEN_CAPPED: Swap = sell(HDX, TOKEN, 100 * ONE);
const BUY_TOKEN_CAPPED: Swap = buy(HDX, TOKEN, 128 * ONE);
const SELL_HUB_FOR_TOKEN_CAPPED: Swap = sell(LRNA, TOKEN, 100 * ONE);

/// HDX charges nothing on its side of the trade, so the protocol fee is TOKEN's slip fee alone.
fn token_only(swap: Swap, level_in: u8, level_out: u8) -> Vec<(AssetId, u8, u8)> {
	let hdx = if swap.asset_in == HDX {
		(HDX, 0, 100)
	} else {
		(HDX, 100, 0)
	};
	vec![(TOKEN, level_in, level_out), hdx]
}

fn last_hub_amount_in() -> Balance {
	System::events()
		.into_iter()
		.rev()
		.find_map(|record| match record.event {
			RuntimeEvent::Omnipool(Event::SellExecuted { hub_amount_in, .. })
			| RuntimeEvent::Omnipool(Event::BuyExecuted { hub_amount_in, .. }) => Some(hub_amount_in),
			_ => None,
		})
		.expect("trade event")
}

/// (amount, protocol fee, hub asset taken from `swap.asset_in`: the event's hub amount in, or the trader's hub asset
/// spent when selling hub asset).
fn run_with_hub_in(cap: Permill, levels: &[(AssetId, u8, u8)], swap: Swap) -> (Balance, Balance, Balance) {
	let mut result = (0, 0, 0);
	ext().execute_with(|| {
		enable_slip_fee(cap);
		for &(asset_id, level_in, level_out) in levels {
			set_levels(asset_id, level_in, level_out);
		}
		let hub_before = Tokens::free_balance(LRNA, &TRADER);
		let (amount, fee) = swap.execute().expect("trade");
		let hub_in = if swap.asset_in == LRNA {
			hub_before - Tokens::free_balance(LRNA, &TRADER)
		} else {
			last_hub_amount_in()
		};
		result = (amount, fee, hub_in);
	});
	result
}

/// TOKEN at (`level_in`, `level_out`) charges exactly `CAP_10` of the hub amount; it equals TOKEN with both levels
/// at 255 and differs from both at 100, where the cap does not bind.
fn assert_capped(swap: Swap, level_in: u8, level_out: u8, pinned: (Balance, Balance, Balance)) {
	let levels = token_only(swap, level_in, level_out);
	let (amount, fee, hub_in) = run_with_hub_in(CAP_10, &levels, swap);
	assert_eq!(fee, CAP_10.mul_floor(hub_in));
	assert_eq!((amount, fee, hub_in), pinned);
	assert_eq!(
		run_with_cap(CAP_10, &token_only(swap, 255, 255), swap),
		Ok((amount, fee))
	);
	let full = run_with_cap(CAP_10, &token_only(swap, 100, 100), swap);
	assert_ne!(full, Ok((amount, fee)));
	assert_eq!(full, run_with_cap(Permill::one(), &token_only(swap, 100, 100), swap));
}

/// TOKEN at (`level_in`, `level_out`) gives the same result as with a 100% cap and as with both levels at 100.
fn assert_not_capped(swap: Swap, level_in: u8, level_out: u8, pinned: (Balance, Balance)) {
	let levels = token_only(swap, level_in, level_out);
	let result = run_with_cap(CAP_10, &levels, swap);
	assert_eq!(result, run_with_cap(Permill::one(), &levels, swap));
	assert_eq!(result, run_with_cap(CAP_10, &token_only(swap, 100, 100), swap));
	assert_eq!(result, Ok(pinned));
}

#[test]
fn sell_should_charge_capped_fee_when_in_level_raises_rate_above_cap() {
	assert_capped(
		SELL_TOKEN_CAPPED,
		255,
		100,
		(90_826_479_868_851, 10_184_331_797_235, 101_843_317_972_350),
	);
}

#[test]
fn sell_should_charge_capped_fee_when_out_level_raises_rate_above_cap() {
	assert_capped(
		SELL_HDX_FOR_TOKEN_CAPPED,
		100,
		255,
		(128_296_507_483_964, 9_900_990_099_009, 99_009_900_990_099),
	);
}

#[test]
fn buy_should_charge_capped_fee_when_out_level_raises_rate_above_cap() {
	assert_capped(
		BUY_TOKEN_CAPPED,
		100,
		255,
		(99_750_623_441_397, 9_876_543_209_876, 98_765_432_098_765),
	);
}

#[test]
fn sell_should_not_cap_fee_when_only_out_level_of_sold_asset_is_raised() {
	assert_not_capped(SELL_TOKEN_CAPPED, 100, 255, (92_326_278_415_220, 8_656_682_027_649));
}

#[test]
fn sell_should_not_cap_fee_when_only_in_level_of_bought_asset_is_raised() {
	assert_not_capped(
		SELL_HDX_FOR_TOKEN_CAPPED,
		255,
		100,
		(132_187_706_543_292, 7_007_070_133_764),
	);
}

#[test]
fn buy_should_not_cap_fee_when_only_in_level_of_bought_asset_is_raised() {
	assert_not_capped(BUY_TOKEN_CAPPED, 255, 100, (96_331_974_805_485, 6_523_955_147_808));
}

#[test]
fn sell_should_charge_current_cap_when_cap_changes_and_in_level_binds() {
	let levels = token_only(SELL_TOKEN_CAPPED, 255, 100);
	let at_10 = run_with_hub_in(CAP_10, &levels, SELL_TOKEN_CAPPED);
	let at_20 = run_with_hub_in(CAP_20, &levels, SELL_TOKEN_CAPPED);
	assert_eq!(at_10.2, at_20.2);
	assert_eq!(
		(at_10.1, at_20.1),
		(CAP_10.mul_floor(at_10.2), CAP_20.mul_floor(at_20.2))
	);
	assert!(at_20.1.abs_diff(2 * at_10.1) <= 1);
	assert_eq!(
		(at_10, at_20),
		(
			(90_826_479_868_851, 10_184_331_797_235, 101_843_317_972_350),
			(80_816_207_123_527, 20_368_663_594_470, 101_843_317_972_350)
		)
	);
}

#[test]
fn sell_hub_asset_should_charge_capped_fee_when_out_level_raises_rate_above_cap() {
	let levels = [(TOKEN, 100, 255)];
	let (amount, fee, hub_in) = run_with_hub_in(CAP_10, &levels, SELL_HUB_FOR_TOKEN_CAPPED);
	assert_eq!(hub_in, SELL_HUB_FOR_TOKEN_CAPPED.amount);
	assert_eq!(fee, CAP_10.mul_floor(hub_in));
	assert_eq!((amount, fee), (129_496_402_877_697, 10_000_000_000_000));
	assert_eq!(
		run_with_cap(CAP_10, &[(TOKEN, 255, 255)], SELL_HUB_FOR_TOKEN_CAPPED),
		Ok((amount, fee))
	);
	assert_ne!(
		run_with_cap(CAP_10, &[(TOKEN, 100, 100)], SELL_HUB_FOR_TOKEN_CAPPED),
		Ok((amount, fee))
	);
}

#[test]
fn sell_hub_asset_should_not_cap_fee_when_only_in_level_is_raised() {
	let levels = [(TOKEN, 255, 100)];
	let result = run_with_cap(CAP_10, &levels, SELL_HUB_FOR_TOKEN_CAPPED);
	assert_eq!(result, run_with_cap(Permill::one(), &levels, SELL_HUB_FOR_TOKEN_CAPPED));
	assert_eq!(
		result,
		run_with_cap(CAP_10, &[(TOKEN, 100, 100)], SELL_HUB_FOR_TOKEN_CAPPED)
	);
	assert_eq!(result, Ok((133_333_333_333_333, 7_142_857_142_857)));
}
