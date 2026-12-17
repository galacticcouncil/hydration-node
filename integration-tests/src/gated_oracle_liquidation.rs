#![cfg(test)]

use crate::liquidation::{borrow, get_user_account_data, supply};
use crate::pepl::ApiProvider;
use crate::polkadot_test_net::*;
use ethabi::Token;
use fp_evm::{ExitReason, ExitSucceed};
use frame_support::assert_ok;
use frame_support::dispatch::GetDispatchInfo;
use frame_support::traits::Time;
use hex_literal::hex;
use hydradx_runtime::evm::precompiles::erc20_mapping::HydraErc20Mapping;
use hydradx_runtime::evm::Executor;
use hydradx_runtime::{Currencies, EVMAccounts, Liquidation, Router, Runtime, RuntimeCall, RuntimeOrigin};
use hydradx_traits::evm::{CallContext, CallResult, Erc20Mapping, InspectEvmAccounts, EVM};
use hydradx_traits::router::{AssetPair, RouteProvider};
use orml_traits::MultiCurrency;
use pepl_worker_support::Hydration;
use primitives::{AccountId, AssetId, Balance, EvmAddress};
use sp_core::{H160, H256, U256};
use sp_runtime::traits::Dispatchable;
use std::collections::HashMap;

// Mainnet state at block 18,203,703, scraped from a local node.
const PATH_TO_SNAPSHOT: &str = "evm-snapshot/GATED_ORACLES";

const POOL: EvmAddress = H160(hex!("1b02e051683b5cfac5929c25e84adb26ecf87b38"));
const POOL_ADDRESSES_PROVIDER: EvmAddress = H160(hex!("f3ba4d1b50f78301bdd7eaea9b67822a15fca691"));
const AAVE_ORACLE: EvmAddress = H160(hex!("ad33c0f0c42c5a0eaa65b5895d2bdb20cb6e8760"));
const DOT_GATE: EvmAddress = H160(hex!("c725586e584133b6046ab938481f7964642e0d2d"));
const USDT_GATE: EvmAddress = H160(hex!("75271a0dad515269de39e80a1c2e98a42dc48307"));
// The DIA contract the gates' sources read, and its updater.
const DIA_SOURCE: EvmAddress = H160(hex!("dee629af973ebf5bf261ace12ffd1900ac715f5e"));
const DIA_UPDATER: EvmAddress = H160(hex!("33a5e905fb83fcfb62b0dd1595dfbc06792e054e"));

const DOT: AssetId = 5;
const USDT: AssetId = 10;
const WETH: AssetId = 20;
const HOLLAR: AssetId = 222;
const VDOT: AssetId = 15;
const GDOT: AssetId = 690;
const JITOSOL: AssetId = 40;
const WSTETH: AssetId = 1_000_809;

const DOT_UNIT: Balance = 10_000_000_000;

fn selector(signature: &str) -> Vec<u8> {
	sp_io::hashing::keccak_256(signature.as_bytes())[..4].to_vec()
}

fn evm_call(contract: EvmAddress, sender: EvmAddress, data: Vec<u8>) -> CallResult {
	Executor::<Runtime>::call(CallContext::new_call(contract, sender), data, U256::zero(), 5_000_000)
}

fn read_word(contract: EvmAddress, data: Vec<u8>) -> U256 {
	let result = evm_call(contract, EvmAddress::zero(), data);
	assert_eq!(result.exit_reason, ExitReason::Succeed(ExitSucceed::Returned));
	U256::from_big_endian(&result.value[..32])
}

fn gate_answer(gate: EvmAddress) -> U256 {
	read_word(gate, selector("latestAnswer()"))
}

fn check_price(gate: EvmAddress) -> U256 {
	let check = EvmAddress::from(H256(read_word(gate, selector("checkOracle()")).to_big_endian()));
	read_word(check, selector("latestAnswer()"))
}

/// A price `bps` away from the gate's check feed: `bps` below it when negative, above when positive.
fn price_off_check(gate: EvmAddress, bps: i64) -> U256 {
	check_price(gate) * U256::from(10_000 + bps) / U256::from(10_000)
}

fn asset_price(asset: AssetId) -> U256 {
	let address = HydraErc20Mapping::asset_address(asset);
	read_word(
		AAVE_ORACLE,
		[
			selector("getAssetPrice(address)"),
			H256::from(address).as_bytes().to_vec(),
		]
		.concat(),
	)
}

/// A round the gates' DIA source publishes, dated a few seconds ahead of the block as DIA does.
fn publish_dia_round(key: &str, price: U256) {
	let timestamp = U256::from(hydradx_runtime::Timestamp::now() / 1_000 + 6);
	let data = [
		selector("setValue(string,uint128,uint128)"),
		ethabi::encode(&[
			Token::String(key.to_string()),
			Token::Uint(price),
			Token::Uint(timestamp),
		]),
	]
	.concat();
	assert!(matches!(
		evm_call(DIA_SOURCE, DIA_UPDATER, data).exit_reason,
		ExitReason::Succeed(_)
	));
}

/// `account` supplies `amount` of `collateral` and borrows `debt` up to the pool's limit. Returns
/// its EVM address and the debt borrowed.
fn open_position_at_borrow_limit(
	account: [u8; 32],
	collateral: AssetId,
	amount: Balance,
	debt: AssetId,
	debt_decimals: u32,
) -> (EvmAddress, Balance) {
	let account = AccountId::from(account);
	assert_ok!(Currencies::deposit(collateral, &account, amount));
	assert_ok!(EVMAccounts::bind_evm_address(RuntimeOrigin::signed(account.clone())));
	let user = EVMAccounts::evm_address(&account);
	supply(POOL, user, HydraErc20Mapping::asset_address(collateral), amount);

	let available = get_user_account_data(POOL, user)
		.expect("account data")
		.available_borrows_base;
	let borrowed = (available * U256::exp10(debt_decimals as usize) / asset_price(debt) * U256::from(999u32)
		/ U256::from(1_000u32))
	.as_u128();
	borrow(POOL, user, HydraErc20Mapping::asset_address(debt), borrowed);
	(user, borrowed)
}

fn submit_liquidation_call(
	collateral_asset: AssetId,
	debt_asset: AssetId,
	user: EvmAddress,
	debt_to_cover: Balance,
) -> pallet_liquidation::Call<Runtime> {
	pallet_liquidation::Call::submit_liquidation {
		pool: POOL,
		collateral_asset,
		debt_asset,
		user,
		debt_to_cover,
		route: Router::get_route(AssetPair {
			asset_in: collateral_asset,
			asset_out: debt_asset,
		}),
		priority: 0,
		valid_until: hydradx_runtime::System::block_number(),
	}
}

fn apply_submit_liquidation(
	collateral_asset: AssetId,
	debt_asset: AssetId,
	user: EvmAddress,
	debt_to_cover: Balance,
) -> sp_runtime::ApplyExtrinsicResult {
	let call = RuntimeCall::Liquidation(submit_liquidation_call(
		collateral_asset,
		debt_asset,
		user,
		debt_to_cover,
	));
	hydradx_runtime::Executive::apply_extrinsic(hydradx_runtime::HydraUncheckedExtrinsic::new_bare(call))
}

fn health_factor(user: EvmAddress) -> U256 {
	get_user_account_data(POOL, user).expect("account data").health_factor
}

const ONE_HF: u128 = 1_000_000_000_000_000_000;

#[test]
fn submit_liquidation_should_poke_gate_and_liquidate_when_collateral_reads_gate_directly() {
	TestNet::reset();
	hydra_live_ext(PATH_TO_SNAPSHOT).execute_with(|| {
		let (user, borrowed) = open_position_at_borrow_limit(ALICE, DOT, 10_000 * DOT_UNIT, USDT, 6);
		let price = price_off_check(DOT_GATE, -595);
		publish_dia_round("DOT/USD", price);
		assert!(health_factor(user) > U256::from(ONE_HF));

		let result = apply_submit_liquidation(DOT, USDT, user, borrowed / 4);

		assert_eq!(result, Ok(Ok(())));
		assert_eq!(gate_answer(DOT_GATE), price);
	});
}

/// The DOT gate's band, widened as its threshold admin may: a vDOT position at its borrow limit (LTV 60%,
/// threshold 70%) does not flip on any DOT round within 600 bps of the check feed.
fn widen_dot_gate_band() {
	let threshold_admin = EvmAddress::from(H256(read_word(DOT_GATE, selector("thresholdAdmin()")).to_big_endian()));
	let data = [
		selector("setMaxDiffBps(uint256)"),
		U256::from(2_500u32).to_big_endian().to_vec(),
	]
	.concat();
	assert!(matches!(
		evm_call(DOT_GATE, threshold_admin, data).exit_reason,
		ExitReason::Succeed(_)
	));
}

#[test]
fn submit_liquidation_should_poke_gate_behind_adapter_when_collateral_is_derived() {
	TestNet::reset();
	hydra_live_ext(PATH_TO_SNAPSHOT).execute_with(|| {
		let (user, borrowed) = open_position_at_borrow_limit(ALICE, VDOT, 10_000 * DOT_UNIT, USDT, 6);
		widen_dot_gate_band();
		let price = price_off_check(DOT_GATE, -2_000);
		publish_dia_round("DOT/USD", price);

		let result = apply_submit_liquidation(VDOT, USDT, user, borrowed / 4);

		assert_eq!(result, Ok(Ok(())));
		assert_eq!(gate_answer(DOT_GATE), price);
	});
}

// DOT's check feed quotes DOT in the USDT gate and answers nothing while that gate has a round to copy,
// so DOT can only be poked after USDT. The liquidation pokes its collateral before its debt.
#[test]
fn submit_liquidation_should_fail_when_collateral_gate_waits_for_a_new_round_of_its_quote_gate() {
	TestNet::reset();
	hydra_live_ext(PATH_TO_SNAPSHOT).execute_with(|| {
		let (user, borrowed) = open_position_at_borrow_limit(ALICE, DOT, 10_000 * DOT_UNIT, USDT, 6);
		let dot_before = gate_answer(DOT_GATE);
		let dot_price = price_off_check(DOT_GATE, -595);
		let usdt_price = price_off_check(USDT_GATE, 295);
		publish_dia_round("DOT/USD", dot_price);
		publish_dia_round("USDT/USD", usdt_price);

		let result = apply_submit_liquidation(DOT, USDT, user, borrowed / 4);

		assert_eq!(
			result,
			Ok(Err(
				pallet_dispatcher::Error::<Runtime>::AaveHealthFactorNotBelowThreshold.into()
			))
		);
		assert_eq!(gate_answer(DOT_GATE), dot_before);
	});
}

#[test]
fn submit_liquidation_should_poke_gate_and_liquidate_when_debt_is_hollar() {
	TestNet::reset();
	hydra_live_ext(PATH_TO_SNAPSHOT).execute_with(|| {
		let (user, borrowed) = open_position_at_borrow_limit(ALICE, DOT, 10_000 * DOT_UNIT, HOLLAR, 18);
		let price = price_off_check(DOT_GATE, -595);
		publish_dia_round("DOT/USD", price);

		let result = apply_submit_liquidation(DOT, HOLLAR, user, borrowed / 4);

		assert_eq!(result, Ok(Ok(())));
		assert_eq!(gate_answer(DOT_GATE), price);
	});
}

#[test]
fn submit_liquidation_should_fail_and_leave_gate_unchanged_when_round_is_outside_band() {
	TestNet::reset();
	hydra_live_ext(PATH_TO_SNAPSHOT).execute_with(|| {
		let (user, borrowed) = open_position_at_borrow_limit(ALICE, DOT, 10_000 * DOT_UNIT, USDT, 6);
		let answer_before = gate_answer(DOT_GATE);
		publish_dia_round("DOT/USD", price_off_check(DOT_GATE, -700));

		let result = apply_submit_liquidation(DOT, USDT, user, borrowed / 4);

		assert_eq!(
			result,
			Ok(Err(
				pallet_dispatcher::Error::<Runtime>::AaveHealthFactorNotBelowThreshold.into()
			))
		);
		assert_eq!(gate_answer(DOT_GATE), answer_before);
	});
}

#[test]
fn submit_liquidation_should_liquidate_when_another_account_poked_first_in_the_same_block() {
	TestNet::reset();
	hydra_live_ext(PATH_TO_SNAPSHOT).execute_with(|| {
		let (user, borrowed) = open_position_at_borrow_limit(ALICE, DOT, 10_000 * DOT_UNIT, USDT, 6);
		let price = price_off_check(DOT_GATE, -595);
		publish_dia_round("DOT/USD", price);
		let poke = evm_call(DOT_GATE, H160::repeat_byte(0x42), selector("poke()"));
		assert_eq!(poke.exit_reason, ExitReason::Succeed(ExitSucceed::Returned));

		let result = apply_submit_liquidation(DOT, USDT, user, borrowed / 4);

		assert_eq!(result, Ok(Ok(())));
		assert_eq!(gate_answer(DOT_GATE), price);
	});
}

#[test]
fn submit_liquidation_should_liquidate_both_positions_when_two_liquidations_read_the_same_gate() {
	TestNet::reset();
	hydra_live_ext(PATH_TO_SNAPSHOT).execute_with(|| {
		let (alice, alice_debt) = open_position_at_borrow_limit(ALICE, DOT, 10_000 * DOT_UNIT, USDT, 6);
		let (bob, bob_debt) = open_position_at_borrow_limit(BOB, DOT, 10_000 * DOT_UNIT, USDT, 6);
		let price = price_off_check(DOT_GATE, -595);
		publish_dia_round("DOT/USD", price);

		let first = apply_submit_liquidation(DOT, USDT, alice, alice_debt / 4);
		let second = apply_submit_liquidation(DOT, USDT, bob, bob_debt / 4);

		assert_eq!((first, second), (Ok(Ok(())), Ok(Ok(()))));
		assert_eq!(gate_answer(DOT_GATE), price);
	});
}

#[test]
fn liquidate_should_poke_gate_before_liquidating() {
	TestNet::reset();
	hydra_live_ext(PATH_TO_SNAPSHOT).execute_with(|| {
		let (user, borrowed) = open_position_at_borrow_limit(ALICE, DOT, 10_000 * DOT_UNIT, USDT, 6);
		let price = price_off_check(DOT_GATE, -595);
		publish_dia_round("DOT/USD", price);

		assert_ok!(Liquidation::liquidate(
			RuntimeOrigin::signed(BOB.into()),
			DOT,
			USDT,
			user,
			borrowed / 4,
			Router::get_route(AssetPair {
				asset_in: DOT,
				asset_out: USDT,
			}),
		));
		assert_eq!(gate_answer(DOT_GATE), price);
	});
}

#[test]
fn liquidate_with_pool_should_poke_gate_before_liquidating() {
	TestNet::reset();
	hydra_live_ext(PATH_TO_SNAPSHOT).execute_with(|| {
		let (user, borrowed) = open_position_at_borrow_limit(ALICE, DOT, 10_000 * DOT_UNIT, USDT, 6);
		let price = price_off_check(DOT_GATE, -595);
		publish_dia_round("DOT/USD", price);

		assert_ok!(Liquidation::liquidate_with_pool(
			RuntimeOrigin::none(),
			POOL,
			DOT,
			USDT,
			user,
			borrowed / 4,
			Router::get_route(AssetPair {
				asset_in: DOT,
				asset_out: USDT,
			}),
			None,
		));
		assert_eq!(gate_answer(DOT_GATE), price);
	});
}

#[test]
fn submit_liquidation_should_report_actual_weight_below_declared_weight_when_it_pokes() {
	TestNet::reset();
	hydra_live_ext(PATH_TO_SNAPSHOT).execute_with(|| {
		let (user, borrowed) = open_position_at_borrow_limit(ALICE, DOT, 10_000 * DOT_UNIT, USDT, 6);
		publish_dia_round("DOT/USD", price_off_check(DOT_GATE, -595));
		let call = submit_liquidation_call(DOT, USDT, user, borrowed / 4);
		let declared = call.get_dispatch_info().call_weight;

		let post_info = RuntimeCall::Liquidation(call)
			.dispatch(RuntimeOrigin::none())
			.expect("liquidation succeeds");

		let actual = post_info.actual_weight.expect("actual weight is reported");
		assert_eq!(
			declared.saturating_sub(actual),
			frame_support::weights::Weight::from_parts(96_900_443_000, 0)
		);
	});
}

fn runtime_api_caller() -> EvmAddress {
	let caller = pepl_worker::contracts::RUNTIME_API_CALLER;
	assert_ok!(Currencies::deposit(
		WETH,
		&EVMAccounts::account_id(caller),
		1_000_000_000_000_000_000
	));
	caller
}

fn shipped_gates() -> Vec<EvmAddress> {
	pepl_worker::gate_oracles_from_priority_json(include_str!("../../node/src/tx_priority.json"))
}

/// The DIA keys of the first 12 gates in the shipped priority list, in its order.
const DIA_KEYS: [&str; 12] = [
	"USDC/USD", "USDT/USD", "WBTC/USD", "DOT/USD", "tBTC/USD", "ETH/USD", "PAXG/USD", "SOL/USD", "EUR/USD", "HYPE/USD",
	"ZEC/USD", "NEAR/USD",
];

fn mainnet_gate_map() -> pepl_worker_support::types::GateMap {
	let api = ApiProvider::<Runtime>(Runtime);
	let block = hydradx_runtime::System::block_hash(hydradx_runtime::System::block_number());
	let hydration = Hydration::new(runtime_api_caller(), POOL_ADDRESSES_PROVIDER, "test");
	let mm = hydration.fetch_money_market(&api, block).expect("money market");
	hydration.fetch_gate_map(&api, block, &mm, &shipped_gates(), &HashMap::new())
}

#[test]
fn fetch_gate_map_should_find_every_gate_and_gated_reserve_when_reading_mainnet_state() {
	TestNet::reset();
	hydra_live_ext(PATH_TO_SNAPSHOT).execute_with(|| {
		let gates = mainnet_gate_map();

		assert_eq!((gates.answers.len(), gates.reserves.len()), (19, 28));
		assert_eq!(
			gates.reserves.get(&HydraErc20Mapping::asset_address(DOT)),
			Some(&DOT_GATE)
		);
		assert_eq!(
			gates.reserves.get(&HydraErc20Mapping::asset_address(GDOT)),
			Some(&DOT_GATE)
		);
	});
}

#[test]
fn fetch_gate_map_should_name_each_dia_gate_by_its_dia_key() {
	TestNet::reset();
	hydra_live_ext(PATH_TO_SNAPSHOT).execute_with(|| {
		let gates = mainnet_gate_map();

		let named: Vec<EvmAddress> = DIA_KEYS
			.iter()
			.filter_map(|key| gates.descriptions.get(*key).copied())
			.collect();
		assert_eq!(named, shipped_gates()[..12].to_vec());
	});
}

#[test]
fn fast_path_candidates_should_name_position_that_submit_liquidation_then_liquidates() {
	TestNet::reset();
	hydra_live_ext(PATH_TO_SNAPSHOT).execute_with(|| {
		let (user, _) = open_position_at_borrow_limit(ALICE, DOT, 10_000 * DOT_UNIT, USDT, 6);
		let api = ApiProvider::<Runtime>(Runtime);
		let block_number = hydradx_runtime::System::block_number();
		let block = hydradx_runtime::System::block_hash(block_number);
		let hydration = Hydration::new(runtime_api_caller(), POOL_ADDRESSES_PROVIDER, "test");
		let mm = hydration.fetch_money_market(&api, block).expect("money market");
		let now = hydradx_runtime::Timestamp::now() / 1_000;
		let mut market = pepl_worker::MmInstance::new(
			"test",
			POOL_ADDRESSES_PROVIDER,
			Some(POOL),
			pepl_worker::InstanceSource::Chain,
		);
		market.cached_gates = hydration.fetch_gate_map(&api, block, &mm, &shipped_gates(), &HashMap::new());
		market.cached_borrowers = vec![hydration
			.fetch_borrower(&api, block, block_number, &mm, user, now)
			.expect("borrower")];
		market.cached_mm = Some(mm);
		market.cached_at = Some(block_number);
		let price = price_off_check(DOT_GATE, -595);
		let gate_price = pepl_worker::PendingDiaPrices::default()
			.on_dia_update(DOT_GATE, price, block_number, pepl_worker::GATE_POKE_SPEC_VERSION)
			.expect("runtime pokes the gate");

		let candidates = pepl_worker::fast_path_candidates(
			&pepl_worker::LiquidationTaskConfig::default(),
			&[market],
			&gate_price,
			&HashMap::new(),
			block_number,
			Some(block_number),
		);

		let decision = candidates
			.first()
			.and_then(|(_, _, options)| options.first())
			.expect("the position is decided")
			.clone();
		assert_eq!(
			(
				candidates.len(),
				decision.user,
				decision.collateral_asset,
				decision.debt_asset
			),
			(1, user, DOT, USDT)
		);
		publish_dia_round("DOT/USD", price);
		assert_eq!(
			apply_submit_liquidation(DOT, USDT, user, decision.debt_to_cover),
			Ok(Ok(()))
		);
	});
}

fn gas_of(contract: EvmAddress, data: Vec<u8>) -> (bool, u64) {
	let result = Executor::<Runtime>::call(
		CallContext::new_call(contract, EvmAddress::repeat_byte(0x42)),
		data,
		U256::zero(),
		1_000_000,
	);
	(
		matches!(result.exit_reason, ExitReason::Succeed(_)),
		result.gas_used.as_u64(),
	)
}

#[test]
fn poke_chain_should_cost_measured_gas_when_reading_mainnet_gates_and_adapters() {
	TestNet::reset();
	hydra_live_ext(PATH_TO_SNAPSHOT).execute_with(|| {
		let lookup = |asset: AssetId| {
			[
				selector("getSourceOfAsset(address)"),
				H256::from(HydraErc20Mapping::asset_address(asset)).as_bytes().to_vec(),
			]
			.concat()
		};
		let gdot_adapter = EvmAddress::from(H256(read_word(AAVE_ORACLE, lookup(GDOT)).to_big_endian()));

		let mut steps = vec![
			gas_of(POOL, selector("ADDRESSES_PROVIDER()")),
			gas_of(POOL_ADDRESSES_PROVIDER, selector("getPriceOracle()")),
			gas_of(AAVE_ORACLE, lookup(GDOT)),
			gas_of(gdot_adapter, selector("poke()")),
			gas_of(gdot_adapter, selector("XToUsdOracle()")),
			gas_of(AAVE_ORACLE, lookup(USDT)),
			gas_of(USDT_GATE, selector("XToUsdOracle()")),
		];
		publish_dia_round("USDT/USD", price_off_check(USDT_GATE, 295));
		steps.push(gas_of(USDT_GATE, selector("poke()")));
		steps.push(gas_of(USDT_GATE, selector("poke()")));
		publish_dia_round("DOT/USD", price_off_check(DOT_GATE, -595));
		steps.push(gas_of(DOT_GATE, selector("poke()")));
		steps.push(gas_of(DOT_GATE, selector("poke()")));

		assert_eq!(
			steps,
			vec![
				(true, 26_376),
				(true, 23_466),
				(true, 23_768),
				(false, 21_257),
				(true, 23_400),
				(true, 23_756),
				(false, 21_303),
				(true, 91_858),
				(false, 42_240),
				(true, 140_046),
				(false, 42_240),
			]
		);
	});
}

// `handleIntentUpdate` of the DOT/USD update in mainnet block 18,204,056, sent by its sender with a 400,000
// gas limit; that block's time.
const DOT_UPDATE: [u8; 772] = hex!("7ea2f04c0000000000000000000000000000000000000000000000000000000000000020000000000000000000000000000000000000000000000000000000000000016000000000000000000000000000000000000000000000000000000000000001a0000000000000000000000000000000000000000000000000000000000000041a00000000000000000000000000000000000000000000000018f142d8e5277ed3000000000000000000000000000000000000000000000000000000006b229ac600000000000000000000000000000000000000000000000000000000000001e0000000000000000000000000000000000000000000000000077258b4fea38fc0000000000000000000000000000000000000000000000000000000006b228cb600000000000000000000000000000000000000000000000000000000000002200000000000000000000000000000000000000000000000000000000000000260000000000000000000000000ffe167086bd18d73c6e4ad99e1bf7011b90bef85000000000000000000000000000000000000000000000000000000000000000c4f7261636c6555706461746500000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000003312e3000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000007444f542f55534400000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000a444941204f7261636c65000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000041bcaa491ba73935f0adbf07dbb52d2ab7403a8ddd320256c56cd9d829fc822fa85a6a9beadbd3b53d51193e6196fdbb85f553bc29c97ea06f8b831412029e52b61b00000000000000000000000000000000000000000000000000000000000000");
const DOT_UPDATE_SENDER: EvmAddress = H160(hex!("723963d2abac25a2fde18c5c9207e9c74c810b5a"));
const DOT_UPDATE_BLOCK_TIME_MS: u64 = 1_797_426_354_000;
const NEW_DIA: EvmAddress = H160(hex!("944b7c9a5dea567b1c76133a8ba2f474ae5477ed"));

fn dia_update_tx(input: Vec<u8>) -> pallet_ethereum::Transaction {
	pallet_ethereum::Transaction::Legacy(ethereum::LegacyTransaction {
		nonce: U256::zero(),
		gas_price: U256::zero(),
		gas_limit: U256::from(400_000u64),
		action: ethereum::TransactionAction::Call(NEW_DIA),
		value: U256::zero(),
		input,
		signature: ethereum::legacy::TransactionSignature::new(27, H256::from_low_u64_be(1), H256::from_low_u64_be(1))
			.expect("sig in range"),
	})
}

fn dry_run_real_dot_update(input: Vec<u8>) -> bool {
	assert_ok!(Currencies::deposit(
		WETH,
		&EVMAccounts::account_id(DOT_UPDATE_SENDER),
		1_000_000_000_000_000_000
	));
	pallet_timestamp::Pallet::<Runtime>::set_timestamp(DOT_UPDATE_BLOCK_TIME_MS);
	let block = hydradx_runtime::System::block_hash(hydradx_runtime::System::block_number());
	pepl_worker::dia_update_succeeds(
		&ApiProvider::<Runtime>(Runtime),
		block,
		&dia_update_tx(input),
		DOT_UPDATE_SENDER,
	)
}

#[test]
fn dia_update_should_parse_mainnet_dot_update_when_it_is_sent_to_dia_contract() {
	assert_eq!(
		pepl_worker::dia_update(&dia_update_tx(DOT_UPDATE.to_vec()), &[NEW_DIA]),
		Some(("DOT/USD".to_string(), U256::from(53_658_883u64)))
	);
}

#[test]
fn dia_update_succeeds_should_be_true_when_update_is_a_real_mainnet_update() {
	TestNet::reset();
	hydra_live_ext(PATH_TO_SNAPSHOT).execute_with(|| {
		assert!(dry_run_real_dot_update(DOT_UPDATE.to_vec()));
	});
}

#[test]
fn dia_update_succeeds_should_be_false_when_signature_is_tampered() {
	TestNet::reset();
	hydra_live_ext(PATH_TO_SNAPSHOT).execute_with(|| {
		let mut input = DOT_UPDATE.to_vec();
		let signature = input
			.windows(4)
			.position(|w| w == [0xbc, 0xaa, 0x49, 0x1b])
			.expect("signature in calldata");
		input[signature] ^= 0x01;

		assert!(!dry_run_real_dot_update(input));
	});
}

// DIA's switch to its intent oracle: DIA points each of its adapters, with `setDiaOracleAddress`, at the decimals
// adapter deployed on mainnet at this address, which reads the intent oracle (18 decimals) and answers in 8. Its
// deployed code; its storage holds the owner, the oracle it reads, and the source and target decimals.
const DECIMALS_ADAPTER: EvmAddress = H160(hex!("dd917bd698afaffc4d72365d54e281c483f8c57a"));
const DECIMALS_ADAPTER_CODE: [u8; 2943] = hex!("608060405234801561000f575f5ffd5b5060043610610060575f3560e01c80632b1e597f14610064578063715018a6146100805780638da5cb5b1461008a578063960384a0146100a8578063f2fde38b146100d9578063ff828fe6146100f5575b5f5ffd5b61007e60048036038101906100799190610537565b610111565b005b61008861015c565b005b61009261016f565b60405161009f9190610571565b60405180910390f35b6100c260048036038101906100bd91906105eb565b610196565b6040516100d0929190610660565b60405180910390f35b6100f360048036038101906100ee9190610537565b6102f3565b005b61010f600480360381019061010a91906106ba565b610375565b005b61011961038f565b8060015f6101000a81548173ffffffffffffffffffffffffffffffffffffffff021916908373ffffffffffffffffffffffffffffffffffffffff16021790555050565b61016461038f565b61016d5f61040d565b565b5f5f5f9054906101000a900473ffffffffffffffffffffffffffffffffffffffff16905090565b5f5f5f5f60015f9054906101000a900473ffffffffffffffffffffffffffffffffffffffff1673ffffffffffffffffffffffffffffffffffffffff1663960384a087876040518363ffffffff1660e01b81526004016101f6929190610752565b6040805180830381865afa158015610210573d5f5f3e3d5ffd5b505050506040513d601f19601f82011682018060405250810190610234919061079e565b91509150600354600254036102505781819350935050506102ec565b60035460025411156102a6575f60035460025461026d9190610809565b905080600a61027c919061096b565b836fffffffffffffffffffffffffffffffff1661029991906109e2565b82945094505050506102ec565b5f6002546003546102b79190610809565b905080600a6102c6919061096b565b836fffffffffffffffffffffffffffffffff166102e39190610a12565b82945094505050505b9250929050565b6102fb61038f565b5f73ffffffffffffffffffffffffffffffffffffffff168173ffffffffffffffffffffffffffffffffffffffff1603610369576040517f08c379a000000000000000000000000000000000000000000000000000000000815260040161036090610ac3565b60405180910390fd5b6103728161040d565b50565b61037d61038f565b81600281905550806003819055505050565b6103976104ce565b73ffffffffffffffffffffffffffffffffffffffff166103b561016f565b73ffffffffffffffffffffffffffffffffffffffff161461040b576040517f08c379a000000000000000000000000000000000000000000000000000000000815260040161040290610b2b565b60405180910390fd5b565b5f5f5f9054906101000a900473ffffffffffffffffffffffffffffffffffffffff169050815f5f6101000a81548173ffffffffffffffffffffffffffffffffffffffff021916908373ffffffffffffffffffffffffffffffffffffffff1602179055508173ffffffffffffffffffffffffffffffffffffffff168173ffffffffffffffffffffffffffffffffffffffff167f8be0079c531659141344cd1fd0a4f28419497f9722a3daafe3b4186f6b6457e060405160405180910390a35050565b5f33905090565b5f5ffd5b5f5ffd5b5f73ffffffffffffffffffffffffffffffffffffffff82169050919050565b5f610506826104dd565b9050919050565b610516816104fc565b8114610520575f5ffd5b50565b5f813590506105318161050d565b92915050565b5f6020828403121561054c5761054b6104d5565b5b5f61055984828501610523565b91505092915050565b61056b816104fc565b82525050565b5f6020820190506105845f830184610562565b92915050565b5f5ffd5b5f5ffd5b5f5ffd5b5f5f83601f8401126105ab576105aa61058a565b5b8235905067ffffffffffffffff8111156105c8576105c761058e565b5b6020830191508360018202830111156105e4576105e3610592565b5b9250929050565b5f5f60208385031215610601576106006104d5565b5b5f83013567ffffffffffffffff81111561061e5761061d6104d9565b5b61062a85828601610596565b92509250509250929050565b5f6fffffffffffffffffffffffffffffffff82169050919050565b61065a81610636565b82525050565b5f6040820190506106735f830185610651565b6106806020830184610651565b9392505050565b5f819050919050565b61069981610687565b81146106a3575f5ffd5b50565b5f813590506106b481610690565b92915050565b5f5f604083850312156106d0576106cf6104d5565b5b5f6106dd858286016106a6565b92505060206106ee858286016106a6565b9150509250929050565b5f82825260208201905092915050565b828183375f83830152505050565b5f601f19601f8301169050919050565b5f61073183856106f8565b935061073e838584610708565b61074783610716565b840190509392505050565b5f6020820190508181035f83015261076b818486610726565b90509392505050565b61077d81610636565b8114610787575f5ffd5b50565b5f8151905061079881610774565b92915050565b5f5f604083850312156107b4576107b36104d5565b5b5f6107c18582860161078a565b92505060206107d28582860161078a565b9150509250929050565b7f4e487b71000000000000000000000000000000000000000000000000000000005f52601160045260245ffd5b5f61081382610687565b915061081e83610687565b9250828203905081811115610836576108356107dc565b5b92915050565b5f8160011c9050919050565b5f5f8291508390505b60018511156108915780860481111561086d5761086c6107dc565b5b600185161561087c5780820291505b808102905061088a8561083c565b9450610851565b94509492505050565b5f826108a95760019050610964565b816108b6575f9050610964565b81600181146108cc57600281146108d657610905565b6001915050610964565b60ff8411156108e8576108e76107dc565b5b8360020a9150848211156108ff576108fe6107dc565b5b50610964565b5060208310610133831016604e8410600b841016171561093a5782820a905083811115610935576109346107dc565b5b610964565b6109478484846001610848565b9250905081840481111561095e5761095d6107dc565b5b81810290505b9392505050565b5f61097582610687565b915061098083610687565b92506109ad7fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff848461089a565b905092915050565b7f4e487b71000000000000000000000000000000000000000000000000000000005f52601260045260245ffd5b5f6109ec82610687565b91506109f783610687565b925082610a0757610a066109b5565b5b828204905092915050565b5f610a1c82610687565b9150610a2783610687565b9250828202610a3581610687565b91508282048414831517610a4c57610a4b6107dc565b5b5092915050565b7f4f776e61626c653a206e6577206f776e657220697320746865207a65726f20615f8201527f6464726573730000000000000000000000000000000000000000000000000000602082015250565b5f610aad6026836106f8565b9150610ab882610a53565b604082019050919050565b5f6020820190508181035f830152610ada81610aa1565b9050919050565b7f4f776e61626c653a2063616c6c6572206973206e6f7420746865206f776e65725f82015250565b5f610b156020836106f8565b9150610b2082610ae1565b602082019050919050565b5f6020820190508181035f830152610b4281610b09565b905091905056fea2646970667358221220e5bab76035135673a1c3aa970b5a8120108876fb148791340e07bfd9c65b47b664736f6c63430008220033");
const DIA_TEST_SIGNER_KEY: [u8; 32] = [0x11; 32];

fn switch_dia_adapters_to_decimals_adapter() {
	assert_ok!(pallet_evm::Pallet::<Runtime>::create_account(
		DECIMALS_ADAPTER,
		DECIMALS_ADAPTER_CODE.to_vec(),
		None
	));
	let storage = [
		H256::from(H160(hex!("d4dc5ab72c486c1020a29d60eb2cb89c20b85ce7"))),
		H256::from(NEW_DIA),
		H256::from_low_u64_be(18),
		H256::from_low_u64_be(8),
	];
	for (slot, value) in storage.into_iter().enumerate() {
		pallet_evm::AccountStorages::<Runtime>::insert(DECIMALS_ADAPTER, H256::from_low_u64_be(slot as u64), value);
	}
	for gate in &shipped_gates()[..12] {
		let adapter = EvmAddress::from(H256(read_word(*gate, selector("source()")).to_big_endian()));
		let owner = EvmAddress::from(H256(read_word(adapter, selector("owner()")).to_big_endian()));
		let data = [
			selector("setDiaOracleAddress(address)"),
			H256::from(DECIMALS_ADAPTER).as_bytes().to_vec(),
		]
		.concat();
		assert!(matches!(
			evm_call(adapter, owner, data).exit_reason,
			ExitReason::Succeed(_)
		));
	}
}

/// What the poke keeper does after new rounds: pokes every DIA gate that has a round to take. Two passes: USDC
/// precedes USDT in the list but its check feed answers only once USDT has taken its round.
fn poke_dia_gates_with_new_rounds() {
	for gate in shipped_gates()[..12].iter().chain(&shipped_gates()[..12]) {
		if read_word(*gate, selector("previewPoke()")) == U256::one() {
			assert!(matches!(
				evm_call(*gate, H160::repeat_byte(0x42), selector("poke()")).exit_reason,
				ExitReason::Succeed(_)
			));
		}
	}
}

fn dia_test_signer() -> EvmAddress {
	let secret = libsecp256k1::SecretKey::parse(&DIA_TEST_SIGNER_KEY).expect("valid key");
	let public = libsecp256k1::PublicKey::from_secret_key(&secret).serialize();
	EvmAddress::from_slice(&sp_io::hashing::keccak_256(&public[1..])[12..])
}

/// Adds the test key to the intent oracle's authorized signers (a mapping at storage slot 6).
fn authorize_dia_test_signer() {
	let slot = sp_io::hashing::keccak_256(
		&[
			H256::from(dia_test_signer()).as_bytes(),
			H256::from_low_u64_be(6).as_bytes(),
		]
		.concat(),
	);
	pallet_evm::AccountStorages::<Runtime>::insert(NEW_DIA, H256(slot), H256::from_low_u64_be(1));
}

/// `handleIntentUpdate` as DIA sends it: `price` (8 decimals) plus digits below the 8th that the decimals adapter
/// drops, dated a few seconds ahead of the block, an EIP-712 intent signed by the test key with the oracle's domain
/// separator (storage slot 9).
fn signed_dia_update(key: &str, price: U256) -> Vec<u8> {
	let hash = |s: &str| Token::FixedBytes(sp_io::hashing::keccak_256(s.as_bytes()).to_vec());
	let timestamp = U256::from(hydradx_runtime::Timestamp::now() / 1_000 + 6);
	let price = price * U256::exp10(10) + U256::from(4_321_987_654u64);
	let nonce =
		U256::from_big_endian(&sp_io::hashing::keccak_256(&[key.as_bytes(), &timestamp.to_big_endian()].concat())[..8]);
	let (chain_id, expiry) = (U256::from(1_050u32), timestamp + 3_600);
	let struct_hash = sp_io::hashing::keccak_256(&ethabi::encode(&[
		hash("OracleIntent(string intentType,string version,uint256 chainId,uint256 nonce,uint256 expiry,string symbol,uint256 price,uint256 timestamp,string source)"),
		hash("OracleUpdate"),
		hash("1.0"),
		Token::Uint(chain_id),
		Token::Uint(nonce),
		Token::Uint(expiry),
		hash(key),
		Token::Uint(price),
		Token::Uint(timestamp),
		hash("DIA Oracle"),
	]));
	let domain = pallet_evm::AccountStorages::<Runtime>::get(NEW_DIA, H256::from_low_u64_be(9));
	let digest = sp_io::hashing::keccak_256(&[&[0x19, 0x01][..], domain.as_bytes(), &struct_hash].concat());
	let (signature, recovery) = libsecp256k1::sign(
		&libsecp256k1::Message::parse(&digest),
		&libsecp256k1::SecretKey::parse(&DIA_TEST_SIGNER_KEY).expect("valid key"),
	);
	let signature = [&signature.serialize()[..], &[27 + recovery.serialize()]].concat();
	[
		selector(
			"handleIntentUpdate((string,string,uint256,uint256,uint256,string,uint256,uint256,string,bytes,address))",
		),
		ethabi::encode(&[Token::Tuple(vec![
			Token::String("OracleUpdate".into()),
			Token::String("1.0".into()),
			Token::Uint(chain_id),
			Token::Uint(nonce),
			Token::Uint(expiry),
			Token::String(key.into()),
			Token::Uint(price),
			Token::Uint(timestamp),
			Token::String("DIA Oracle".into()),
			Token::Bytes(signature),
			Token::Address(dia_test_signer()),
		])]),
	]
	.concat()
}

/// Sends `update` to the intent oracle and checks that the oracle stored it: it emits no error, only its rejected
/// event, on an update it refuses.
fn publish_signed_dia_update(key: &str, update: Vec<u8>) {
	let before = read_word(
		NEW_DIA,
		[
			selector("getValue(string)"),
			ethabi::encode(&[Token::String(key.into())]),
		]
		.concat(),
	);
	assert!(matches!(
		evm_call(NEW_DIA, H160::repeat_byte(0x77), update).exit_reason,
		ExitReason::Succeed(_)
	));
	let after = read_word(
		NEW_DIA,
		[
			selector("getValue(string)"),
			ethabi::encode(&[Token::String(key.into())]),
		]
		.concat(),
	);
	assert_ne!(before, after, "the intent oracle stored the update");
}

fn switch_dia_and_poke_new_rounds() {
	switch_dia_adapters_to_decimals_adapter();
	authorize_dia_test_signer();
	poke_dia_gates_with_new_rounds();
}

#[test]
fn submit_liquidation_should_poke_gate_and_liquidate_when_dia_adapters_read_decimals_adapter() {
	TestNet::reset();
	hydra_live_ext(PATH_TO_SNAPSHOT).execute_with(|| {
		let (user, borrowed) = open_position_at_borrow_limit(ALICE, DOT, 10_000 * DOT_UNIT, USDT, 6);
		switch_dia_and_poke_new_rounds();
		let price = price_off_check(DOT_GATE, -595);
		publish_signed_dia_update("DOT/USD", signed_dia_update("DOT/USD", price));

		let result = apply_submit_liquidation(DOT, USDT, user, borrowed / 4);

		assert_eq!(result, Ok(Ok(())));
		assert_eq!(gate_answer(DOT_GATE), price);
	});
}

#[test]
fn dia_update_should_predict_price_gate_takes_when_dia_adapters_read_decimals_adapter() {
	TestNet::reset();
	hydra_live_ext(PATH_TO_SNAPSHOT).execute_with(|| {
		switch_dia_and_poke_new_rounds();
		let update = signed_dia_update("DOT/USD", price_off_check(DOT_GATE, -595));
		let predicted = pepl_worker::dia_update(&dia_update_tx(update.clone()), &[NEW_DIA]);
		publish_signed_dia_update("DOT/USD", update);

		assert!(gas_of(DOT_GATE, selector("poke()")).0);
		assert_eq!(predicted, Some(("DOT/USD".to_string(), gate_answer(DOT_GATE))));
	});
}

#[test]
fn poke_should_cost_measured_gas_when_dia_adapters_read_decimals_adapter() {
	TestNet::reset();
	hydra_live_ext(PATH_TO_SNAPSHOT).execute_with(|| {
		switch_dia_and_poke_new_rounds();

		let new_round: Vec<(bool, u64)> = shipped_gates()[..12]
			.iter()
			.zip(DIA_KEYS)
			.map(|(gate, key)| {
				publish_signed_dia_update(key, signed_dia_update(key, price_off_check(*gate, 0)));
				gas_of(*gate, selector("poke()"))
			})
			.collect();
		let nothing_new = gas_of(DOT_GATE, selector("poke()"));

		assert_eq!(
			new_round,
			vec![
				(true, 146_520),
				(true, 102_929),
				(true, 153_677),
				(true, 148_077),
				(true, 153_677),
				(true, 160_823),
				(true, 153_677),
				(true, 160_823),
				(true, 112_104),
				(true, 153_677),
				(true, 153_677),
				(true, 148_077),
			]
		);
		assert_eq!(nothing_new, (false, 53_300));
	});
}

/// `poke()` on `gate` as the worker dry-runs a pending poke, proof-size gas included: whether it succeeds and the gas
/// it charges. A runtime API call writes to state here, so the dry run is rolled back.
fn dry_run_poke(caller: EvmAddress, gate: EvmAddress, gas_limit: u64) -> (bool, u64) {
	frame_support::storage::with_transaction(|| {
		let run = pepl_worker_support::traits::RuntimeApiProvider::call(
			&ApiProvider::<Runtime>(Runtime),
			H256::zero(),
			caller,
			gate,
			selector("poke()"),
			U256::from(gas_limit),
		)
		.expect("runtime api call");
		sp_runtime::TransactionOutcome::Rollback(Ok::<_, sp_runtime::DispatchError>((
			matches!(run.exit_reason, ExitReason::Succeed(_)),
			run.used_gas.effective.as_u64(),
		)))
	})
	.expect("dry run rolled back")
}

#[test]
fn poke_dry_run_should_copy_new_round_within_min_copy_poke_gas_limit_when_dia_adapters_read_decimals_adapter() {
	TestNet::reset();
	hydra_live_ext(PATH_TO_SNAPSHOT).execute_with(|| {
		switch_dia_and_poke_new_rounds();
		let caller = runtime_api_caller();

		let dry_runs: Vec<(bool, u64)> = shipped_gates()[..12]
			.iter()
			.zip(DIA_KEYS)
			.map(|(gate, key)| {
				publish_signed_dia_update(key, signed_dia_update(key, price_off_check(*gate, 0)));
				let dry_run = dry_run_poke(caller, *gate, pepl_worker::MIN_COPY_POKE_GAS_LIMIT);
				assert!(matches!(
					evm_call(*gate, H160::repeat_byte(0x42), selector("poke()")).exit_reason,
					ExitReason::Succeed(_)
				));
				dry_run
			})
			.collect();

		assert_eq!(
			dry_runs,
			vec![
				(true, 276_616),
				(true, 157_452),
				(true, 327_240),
				(true, 327_240),
				(true, 327_240),
				(true, 377_864),
				(true, 327_240),
				(true, 377_864),
				(true, 166_532),
				(true, 327_240),
				(true, 327_240),
				(true, 327_240),
			]
		);
	});
}

#[test]
fn fetch_poke_price_should_return_none_when_mainnet_gate_has_no_new_round() {
	TestNet::reset();
	hydra_live_ext(PATH_TO_SNAPSHOT).execute_with(|| {
		switch_dia_and_poke_new_rounds();
		let block = hydradx_runtime::System::block_hash(hydradx_runtime::System::block_number());

		let dry_run = pepl_worker_support::fetch_poke_price(
			&ApiProvider::<Runtime>(Runtime),
			block,
			runtime_api_caller(),
			DOT_GATE,
			U256::from(pepl_worker::MIN_COPY_POKE_GAS_LIMIT),
		);

		assert_eq!(dry_run.ok(), Some(None));
	});
}

// The costliest chain a liquidation pokes: collateral and debt both priced through an adapter over the two dearest DIA
// gates, both with a new round. Over the runtime's allowance, its last poke runs out of gas.
#[test]
fn poke_chain_should_fit_poke_gas_limit_when_collateral_and_debt_read_adapters_over_new_dia_rounds() {
	TestNet::reset();
	hydra_live_ext(PATH_TO_SNAPSHOT).execute_with(|| {
		switch_dia_and_poke_new_rounds();
		for (gate, key) in [(shipped_gates()[5], "ETH/USD"), (shipped_gates()[7], "SOL/USD")] {
			publish_signed_dia_update(key, signed_dia_update(key, price_off_check(gate, 0)));
		}

		let mut steps = vec![
			gas_of(POOL, selector("ADDRESSES_PROVIDER()")),
			gas_of(POOL_ADDRESSES_PROVIDER, selector("getPriceOracle()")),
		];
		for asset in [WSTETH, JITOSOL] {
			let lookup = [
				selector("getSourceOfAsset(address)"),
				H256::from(HydraErc20Mapping::asset_address(asset)).as_bytes().to_vec(),
			]
			.concat();
			let adapter = EvmAddress::from(H256(read_word(AAVE_ORACLE, lookup.clone()).to_big_endian()));
			let gate = EvmAddress::from(H256(read_word(adapter, selector("XToUsdOracle()")).to_big_endian()));
			steps.extend([
				gas_of(AAVE_ORACLE, lookup),
				gas_of(adapter, selector("poke()")),
				gas_of(adapter, selector("XToUsdOracle()")),
				gas_of(gate, selector("poke()")),
			]);
		}

		let total: u64 = steps.iter().map(|(_, gas)| gas).sum();
		let allowance = hydradx_runtime::LiquidationPokeGasLimit::get();
		assert!(total <= allowance, "poke chain {total} gas, allowance {allowance}");
		assert_eq!(
			steps,
			vec![
				(true, 26_376),
				(true, 23_466),
				(true, 23_780),
				(false, 21_257),
				(true, 23_400),
				(true, 160_812),
				(true, 23_756),
				(false, 21_257),
				(true, 23_400),
				(true, 160_812),
			]
		);
	});
}
