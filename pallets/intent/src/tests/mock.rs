// Copyright (C) 2020-2026  Intergalactic, Limited (GIB).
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

use crate as pallet_intent;
use crate::types::IntentInput;
use crate::Config;
use frame_support::parameter_types;
use frame_support::storage::with_transaction;
use frame_support::traits::Everything;
use hydra_dx_math::ema::EmaPrice;
use hydradx_traits::lazy_executor::ForwardAction;
use hydradx_traits::lazy_executor::Source;
use hydradx_traits::price::PriceProvider;
use hydradx_traits::registry::Inspect;
use ice_support::AssetId;
use ice_support::Balance;
use orml_traits::parameter_type_with_key;
use primitives::constants::time::SLOT_DURATION;
use sp_core::ConstU32;
use sp_core::ConstU64;
use sp_core::H256;
use sp_runtime::traits::BlakeTwo256;
use sp_runtime::traits::IdentityLookup;
use sp_runtime::{BuildStorage, DispatchError, DispatchResult, Permill, TransactionOutcome};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::vec;

pub(crate) const ONE_DOT: u128 = 10_000_000_000;
/// Existential deposit `DummyRegistry` reports for every asset.
pub(crate) const ED: Balance = 1_000;
pub(crate) const ONE_HDX: u128 = 1_000_000_000_000;
pub(crate) const ONE_QUINTIL: u128 = 1_000_000_000_000_000_000;

pub(crate) const HDX: AssetId = 0;
pub(crate) const HUB_ASSET_ID: AssetId = 1;
pub(crate) const DOT: AssetId = 2;
pub(crate) const ETH: AssetId = 3;
pub(crate) const BTC: AssetId = 4;

pub(crate) const ALICE: AccountId = 2;
pub(crate) const BOB: AccountId = 3;
pub(crate) const CHARLIE: AccountId = 4;

//5 SEC.
pub(crate) const MAX_INTENT_DEADLINE: pallet_intent::types::Moment = 5 * ONE_SECOND;
/// Headroom the solver view keeps so an intent cannot expire between solve and execution.
pub(crate) const SOLVER_DEADLINE_MARGIN: pallet_intent::types::Moment = 2 * ONE_SECOND;
pub(crate) const ONE_SECOND: pallet_intent::types::Moment = 1_000;

type AccountId = u64;
type Block = frame_system::mocking::MockBlock<Test>;

frame_support::construct_runtime!(
	pub enum Test {
		System: frame_system,
		Currencies: orml_tokens,
		Timestamp: pallet_timestamp,
		IntentPallet: pallet_intent,
	 }
);

parameter_types! {
	pub const BlockHashCount: u64 = 250;
	pub const SS58Prefix: u8 = 63;
}

impl frame_system::Config for Test {
	type BaseCallFilter = Everything;
	type BlockWeights = ();
	type BlockLength = ();
	type RuntimeOrigin = RuntimeOrigin;
	type RuntimeCall = RuntimeCall;
	type RuntimeTask = RuntimeTask;
	type Nonce = u64;
	type Block = Block;
	type Hash = H256;
	type Hashing = BlakeTwo256;
	type AccountId = AccountId;
	type Lookup = IdentityLookup<Self::AccountId>;
	type RuntimeEvent = RuntimeEvent;
	type BlockHashCount = BlockHashCount;
	type DbWeight = ();
	type Version = ();
	type PalletInfo = PalletInfo;
	type AccountData = ();
	type OnNewAccount = ();
	type OnKilledAccount = ();
	type SystemWeightInfo = ();
	type SS58Prefix = SS58Prefix;
	type OnSetCode = ();
	type MaxConsumers = frame_support::traits::ConstU32<16>;
	type SingleBlockMigrations = ();
	type MultiBlockMigrator = ();
	type PreInherents = ();
	type PostInherents = ();
	type PostTransactions = ();
	type ExtensionsWeightInfo = ();
}

pub(crate) type Extrinsic = sp_runtime::testing::TestXt<RuntimeCall, ()>;
impl<LocalCall> frame_system::offchain::CreateTransactionBase<LocalCall> for Test
where
	RuntimeCall: From<LocalCall>,
{
	type RuntimeCall = RuntimeCall;
	type Extrinsic = Extrinsic;
}

impl<LocalCall> hydradx_traits::CreateBare<LocalCall> for Test
where
	RuntimeCall: From<LocalCall>,
{
	fn create_bare(call: Self::RuntimeCall) -> Extrinsic {
		Extrinsic::new_bare(call)
	}
}

parameter_type_with_key! {
	pub ExistentialDeposits: |_currency_id: AssetId| -> Balance {
		0
	};
}

impl orml_tokens::Config for Test {
	type Balance = Balance;
	type Amount = i128;
	type CurrencyId = AssetId;
	type WeightInfo = ();
	type ExistentialDeposits = ExistentialDeposits;
	type CurrencyHooks = ();
	type MaxLocks = ();
	type MaxReserves = ConstU32<50>;
	type ReserveIdentifier = [u8; 8];
	type DustRemovalWhitelist = Everything;
}

parameter_types! {
	pub const MinimumPeriod: u64 = SLOT_DURATION / 2;
}

impl pallet_timestamp::Config for Test {
	type Moment = u64;
	type MinimumPeriod = MinimumPeriod;
	type OnTimestampSet = ();
	type WeightInfo = ();
}

pub(crate) const MIN_DCA_PERIOD: u32 = 5;

thread_local! {
	pub static QUEUD_TASKS: RefCell<Vec<(Source, AccountId, ForwardAction)>> = RefCell::new(Vec::default());
	pub static ORACLE_PRICE: RefCell<Option<EmaPrice>> = const { RefCell::new(None) };
	/// Per directed pair override; falls back to `ORACLE_PRICE`.
	pub static PAIR_ORACLE_PRICES: RefCell<BTreeMap<(AssetId, AssetId), EmaPrice>> = const { RefCell::new(BTreeMap::new()) };
	pub static BLOCK_NUMBER: RefCell<u64> = const { RefCell::new(1) };
}

thread_local! {
	pub static SETTLEMENT_ENABLED: std::cell::RefCell<bool> = const { std::cell::RefCell::new(true) };
}

thread_local! {
	pub static MOVABLE_RESERVE: RefCell<BTreeMap<(AccountId, AssetId), Balance>> = const { RefCell::new(BTreeMap::new()) };
}

pub struct MovableReserveMock;
impl pallet_intent::MovableReserve<AccountId> for MovableReserveMock {
	fn movable_reserve(asset: AssetId, who: &AccountId) -> Balance {
		MOVABLE_RESERVE.with(|v| v.borrow().get(&(*who, asset)).copied().unwrap_or(Balance::MAX))
	}
}

pub fn set_movable_reserve(who: AccountId, asset: AssetId, amount: Balance) {
	MOVABLE_RESERVE.with(|v| {
		v.borrow_mut().insert((who, asset), amount);
	});
}

pub struct SettlementEnabledMock;
impl frame_support::traits::Get<bool> for SettlementEnabledMock {
	fn get() -> bool {
		SETTLEMENT_ENABLED.with(|v| *v.borrow())
	}
}

pub fn set_settlement_enabled(enabled: bool) {
	SETTLEMENT_ENABLED.with(|v| *v.borrow_mut() = enabled);
}

pub fn set_oracle_price(price: Option<EmaPrice>) {
	ORACLE_PRICE.with(|v| *v.borrow_mut() = price);
}

/// `n/d` = `asset_in` per `asset_out`, so `{ n: 3, d: 7 }` sells 1 `asset_in` for 7/3 `asset_out`.
pub fn set_pair_oracle_price(asset_in: AssetId, asset_out: AssetId, price: EmaPrice) {
	PAIR_ORACLE_PRICES.with(|v| {
		v.borrow_mut().insert((asset_in, asset_out), price);
	});
}

pub fn set_block_number(n: u64) {
	BLOCK_NUMBER.with(|v| *v.borrow_mut() = n);
}

pub struct MockOracleProvider;
impl PriceProvider<AssetId> for MockOracleProvider {
	type Price = EmaPrice;

	fn get_price(asset_a: AssetId, asset_b: AssetId) -> Option<Self::Price> {
		PAIR_ORACLE_PRICES
			.with(|v| v.borrow().get(&(asset_a, asset_b)).copied())
			.or_else(|| ORACLE_PRICE.with(|v| *v.borrow()))
	}
}

pub struct MockBlockNumberProvider;
impl sp_runtime::traits::BlockNumberProvider for MockBlockNumberProvider {
	type BlockNumber = u64;

	fn current_block_number() -> Self::BlockNumber {
		BLOCK_NUMBER.with(|v| *v.borrow())
	}
}

pub struct DummyLazyExecutor<T>(sp_std::marker::PhantomData<T>);
impl<T: Config> hydradx_traits::lazy_executor::Mutate<AccountId> for DummyLazyExecutor<T> {
	type Error = DispatchError;

	fn queue(src: Source, origin: AccountId, forward: ForwardAction) -> Result<(), Self::Error> {
		// Accumulate every queued forward — a DCA intent queues one per trade under the same `Source`.
		QUEUD_TASKS.with(|v| v.borrow_mut().push((src, origin, forward)));
		Ok(())
	}
}

/// First queued task for `src`, if any. Kept for tests that only assert a forward was queued.
pub fn get_queued_task(src: Source) -> Option<(Source, AccountId)> {
	QUEUD_TASKS.with(|v| {
		v.borrow()
			.iter()
			.find(|(s, _, _)| *s == src)
			.map(|(s, acc, _)| (s.clone(), *acc))
	})
}

/// All forwards queued for `src`, in queue order (one per executed trade for DCA).
pub fn get_queued_forwards(src: Source) -> Vec<ForwardAction> {
	QUEUD_TASKS.with(|v| {
		v.borrow()
			.iter()
			.filter(|(s, _, _)| *s == src)
			.map(|(_, _, f)| f.clone())
			.collect()
	})
}

/// A non-zero `Forward` action for tests that only need *some* `on_resolved`.
pub fn dummy_on_resolved() -> Option<crate::types::OnResolved> {
	Some(crate::types::OnResolved::Forward {
		contract: primitives::EvmAddress::repeat_byte(1),
		data: sp_runtime::BoundedVec::truncate_from(b"success".to_vec()),
	})
}

pub struct DummyRegistry;

impl Inspect for DummyRegistry {
	type AssetId = AssetId;
	type Location = u8;

	fn exists(_id: Self::AssetId) -> bool {
		todo!()
	}

	fn decimals(_id: Self::AssetId) -> Option<u8> {
		todo!()
	}

	fn is_banned(_id: Self::AssetId) -> bool {
		todo!()
	}

	fn asset_type(_id: Self::AssetId) -> Option<hydradx_traits::AssetKind> {
		todo!()
	}

	fn asset_name(_id: Self::AssetId) -> Option<Vec<u8>> {
		todo!()
	}

	fn asset_symbol(_id: Self::AssetId) -> Option<Vec<u8>> {
		todo!()
	}

	fn is_sufficient(_id: Self::AssetId) -> bool {
		todo!()
	}

	fn existential_deposit(_id: Self::AssetId) -> Option<u128> {
		Some(ED)
	}
}

parameter_types! {
	pub const MinDcaPeriod: u32 = MIN_DCA_PERIOD;
	pub MaxDcaSlippage: Permill = Permill::from_percent(5);
}

impl pallet_intent::Config for Test {
	type Currency = Currencies;
	type LazyExecutorHandler = DummyLazyExecutor<Test>;
	type RegistryHandler = DummyRegistry;
	type TimestampProvider = Timestamp;
	type HubAssetId = ConstU32<HUB_ASSET_ID>;
	type MaxAllowedIntentDuration = ConstU64<MAX_INTENT_DEADLINE>;
	type SolverDeadlineMargin = ConstU64<SOLVER_DEADLINE_MARGIN>;
	type OraclePriceProvider = MockOracleProvider;
	type BlockNumberProvider = MockBlockNumberProvider;
	type MinDcaPeriod = MinDcaPeriod;
	type MaxDcaSlippage = MaxDcaSlippage;
	type DcaEarlyWindow = ConstU32<4>;
	type SettlementEnabled = SettlementEnabledMock;
	type MaxIntentsPerAccount = ConstU32<5>;
	type MovableReserve = MovableReserveMock;
	type WeightInfo = ();
}

pub struct ExtBuilder {
	endowed_accounts: Vec<(AccountId, AssetId, Balance)>,
	intents: Vec<(AccountId, IntentInput)>,
}

impl Default for ExtBuilder {
	fn default() -> Self {
		QUEUD_TASKS.with(|v| {
			v.borrow_mut().clear();
		});
		ORACLE_PRICE.with(|v| *v.borrow_mut() = None);
		PAIR_ORACLE_PRICES.with(|v| v.borrow_mut().clear());
		BLOCK_NUMBER.with(|v| *v.borrow_mut() = 1);

		Self {
			endowed_accounts: vec![],
			intents: vec![],
		}
	}
}

impl ExtBuilder {
	pub fn with_endowed_accounts(mut self, accounts: Vec<(AccountId, AssetId, Balance)>) -> Self {
		self.endowed_accounts = accounts;
		self
	}

	pub fn with_intents(mut self, intents: Vec<(AccountId, IntentInput)>) -> Self {
		self.intents = intents;
		self
	}

	pub fn build(self) -> sp_io::TestExternalities {
		let mut t = frame_system::GenesisConfig::<Test>::default().build_storage().unwrap();

		orml_tokens::GenesisConfig::<Test> {
			balances: self
				.endowed_accounts
				.iter()
				.flat_map(|(x, asset, amount)| vec![(*x, *asset, *amount)])
				.collect(),
		}
		.assimilate_storage(&mut t)
		.unwrap();
		let mut r: sp_io::TestExternalities = t.into();

		r.execute_with(|| {
			frame_system::Pallet::<Test>::set_block_number(1);

			let _ = with_transaction(|| {
				for (owner, intent) in self.intents {
					pallet_intent::Pallet::<Test>::add_intent(owner, intent).expect("add_intent should work");
				}

				TransactionOutcome::Commit(DispatchResult::Ok(()))
			});
		});

		r
	}
}
