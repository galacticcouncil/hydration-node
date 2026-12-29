use crate as pallet_liquidation;
use crate::*;
use ethabi::ethereum_types::H160;
use evm::{ExitError, ExitSucceed};
use frame_support::sp_runtime::traits::Convert;
use frame_support::{
	assert_ok, parameter_types,
	sp_runtime::{
		traits::{BlakeTwo256, IdentifyAccount, IdentityLookup, Verify},
		BuildStorage, FixedU128, MultiSignature, Permill,
	},
	traits::{
		tokens::nonfungibles::{Create, Inspect, Mutate},
		Everything, Nothing,
	},
};
use frame_system::{EnsureRoot, EnsureSigned};
use hex_literal::hex;
use hydra_dx_math::{ema::EmaPrice, ratio::Ratio};
use hydradx_traits::evm::Erc20Encoding;
use hydradx_traits::fee::GetDynamicFee;
use hydradx_traits::{router::PoolType, AccountFeeCurrency, OraclePeriod, PriceOracle};
use orml_traits::parameter_type_with_key;
use pallet_currencies::{fungibles::FungibleCurrencies, BasicCurrencyAdapter, MockBoundErc20, MockErc20Currency};
use pallet_omnipool::traits::ExternalPriceProvider;
use sp_core::H256;

type Block = frame_system::mocking::MockBlock<Test>;

pub type Signature = MultiSignature;
pub type AccountId = <<Signature as Verify>::Signer as IdentifyAccount>::AccountId;
pub type Amount = i128;
pub type AssetId = u32;
pub type Balance = u128;
pub type NamedReserveIdentifier = [u8; 8];

pub const HDX: AssetId = 0;
pub const LRNA: AssetId = 1;
pub const DAI: AssetId = 2;
pub const DOT: AssetId = 3;

pub const ONE: Balance = 1_000_000_000_000;
pub const ALICE_HDX_INITIAL_BALANCE: Balance = 1_000_000_000_000 * ONE;
pub const ALICE_DOT_INITIAL_BALANCE: Balance = 1_000_000_000_000 * ONE;

pub const ALICE: AccountId = AccountId::new([1; 32]);
pub const BOB: AccountId = AccountId::new([2; 32]);
pub const MONEY_MARKET: AccountId = AccountId::new([9; 32]);

frame_support::construct_runtime!(
	pub enum Test
	 {
		 System: frame_system,
		 Balances: pallet_balances,
		 Tokens: orml_tokens,
		 Currencies: pallet_currencies,
		 AssetRegistry: pallet_asset_registry,
		 Omnipool: pallet_omnipool,
		 Router: pallet_route_executor,
		 EvmAccounts: pallet_evm_accounts,
		 Liquidation: pallet_liquidation,
		 Broadcast: pallet_broadcast,
	 }
);

parameter_types! {
	pub static EvmGasUsed: u64 = 0;
	pub static EvmProofSize: u64 = 0;
	pub static RecordedProofSize: Option<u64> = None;
	pub const LiquidationGasLimit: u64 = 1_000_000;
	pub const PokeGasLimit: u64 = 400_000;
	pub const HollarId: u32 = 222;
	pub static PriceSources: PriceSourceModel = PriceSourceModel::default();
	pub static EvmCallLog: Vec<(EvmAddress, Vec<u8>)> = Vec::new();
}

/// The contracts a liquidation reads its prices through: the pool's addresses provider, the price
/// oracle it names, each asset's source, and which sources are gated oracles or adapters over one.
#[derive(Clone, Default)]
pub struct PriceSourceModel {
	pub provider: Option<EvmAddress>,
	pub oracle: Option<EvmAddress>,
	pub sources: Vec<(EvmAddress, EvmAddress)>,
	/// gate → whether its `poke()` has a new round to store
	pub gates: Vec<(EvmAddress, bool)>,
	/// adapter → the gate it reads through `XToUsdOracle()`
	pub adapters: Vec<(EvmAddress, EvmAddress)>,
	/// `liquidationCall` reverts until a gate stored a new round
	pub healthy_until_poked: bool,
	pub new_rounds: Vec<EvmAddress>,
}

pub fn selector(signature: &str) -> Vec<u8> {
	sp_io::hashing::keccak_256(signature.as_bytes())[..4].to_vec()
}

fn address_word(address: EvmAddress) -> Vec<u8> {
	H256::from(address).as_bytes().to_vec()
}

fn evm_result(contract: EvmAddress, exit_reason: ExitReason, value: Vec<u8>) -> CallResult {
	CallResult {
		exit_reason,
		value,
		contract,
		gas_used: EvmGasUsed::get().into(),
		gas_limit: U256::zero(),
	}
}

/// Answers a call to the modelled price contracts, `None` for any other call.
fn price_source_call(contract: EvmAddress, data: &[u8]) -> Option<CallResult> {
	let model = PriceSources::get();
	let returned = |value: Vec<u8>| Some(evm_result(contract, ExitReason::Succeed(ExitSucceed::Returned), value));
	let reverted = || {
		Some(evm_result(
			contract,
			ExitReason::Revert(evm::ExitRevert::Reverted),
			vec![],
		))
	};
	let (head, args) = data.split_at(data.len().min(4));

	if head == selector("ADDRESSES_PROVIDER()").as_slice() {
		model
			.provider
			.map_or_else(reverted, |provider| returned(address_word(provider)))
	} else if head == selector("getPriceOracle()").as_slice() && model.provider == Some(contract) {
		model
			.oracle
			.map_or_else(reverted, |oracle| returned(address_word(oracle)))
	} else if head == selector("getSourceOfAsset(address)").as_slice() && model.oracle == Some(contract) {
		let asset = EvmAddress::from(H256::from_slice(args.get(..32)?));
		match model.sources.iter().find(|(a, _)| *a == asset) {
			Some((_, source)) => returned(address_word(*source)),
			None => reverted(),
		}
	} else if head == selector("poke()").as_slice() {
		match model.gates.iter().find(|(gate, _)| *gate == contract) {
			Some((_, true)) => {
				PriceSources::mutate(|m| m.new_rounds.push(contract));
				returned(H256::from_low_u64_be(418_895_000).as_bytes().to_vec())
			}
			_ => reverted(),
		}
	} else if head == selector("XToUsdOracle()").as_slice() {
		match model.adapters.iter().find(|(adapter, _)| *adapter == contract) {
			Some((_, gate)) => returned(address_word(*gate)),
			None => reverted(),
		}
	} else {
		None
	}
}

parameter_type_with_key! {
	pub ExistentialDeposits: |_currency_id: AssetId| -> Balance {
		1
	};
}

fn decode_liquidation_call_data(data: Vec<u8>) -> Option<(EvmAddress, EvmAddress, EvmAddress, crate::Balance, bool)> {
	if data.len() != 164 {
		return None;
	}
	let data = data.clone();

	let function_u32: u32 = u32::from_be_bytes(data[0..4].try_into().ok()?);
	let function = Function::try_from(function_u32).ok()?;
	if function == Function::LiquidationCall {
		let collateral_asset = EvmAddress::from(H256::from_slice(&data[4..36]));
		let debt_asset = EvmAddress::from(H256::from_slice(&data[36..68]));
		let user = EvmAddress::from(H256::from_slice(&data[68..100]));
		let debt_to_cover = Balance::try_from(U256::from_big_endian(&data[100..132])).ok()?;
		let receive_atoken = !H256(data[132..164].try_into().unwrap()).is_zero();

		Some((collateral_asset, debt_asset, user, debt_to_cover, receive_atoken))
	} else {
		None
	}
}

pub struct EvmMock;
impl EVM<CallResult> for EvmMock {
	fn call(context: CallContext, data: Vec<u8>, _value: U256, _gas: u64) -> CallResult {
		RecordedProofSize::mutate(|recorded| *recorded = recorded.map(|size| size + EvmProofSize::get()));
		EvmCallLog::mutate(|log| log.push((context.contract, data.clone())));
		if let Some(result) = price_source_call(context.contract, &data) {
			return result;
		}
		let maybe_data = decode_liquidation_call_data(data);
		match maybe_data {
			Some(data) => {
				let model = PriceSources::get();
				if model.healthy_until_poked && model.new_rounds.is_empty() {
					return evm_result(context.contract, ExitReason::Revert(evm::ExitRevert::Reverted), vec![]);
				}

				let collateral_asset = HydraErc20Mapping::decode_evm_address(data.0);
				let debt_asset = HydraErc20Mapping::decode_evm_address(data.1);

				if collateral_asset.is_none() || debt_asset.is_none() {
					return CallResult {
						exit_reason: ExitReason::Error(ExitError::DesignatedInvalid),
						value: vec![],
						contract: context.contract,
						gas_used: EvmGasUsed::get().into(),
						gas_limit: U256::zero(),
					};
				};

				let collateral_asset = collateral_asset.unwrap();
				let debt_asset = debt_asset.unwrap();

				let caller = EvmAccounts::account_id(context.sender);
				let contract_addr = EvmAccounts::account_id(context.contract);
				let amount = data.3;

				let first_transfer_result = Currencies::transfer(
					RuntimeOrigin::signed(caller.clone()),
					contract_addr.clone(),
					debt_asset,
					amount,
				);
				let second_transfer_result = Currencies::transfer(
					RuntimeOrigin::signed(contract_addr),
					caller,
					collateral_asset,
					2 * amount,
				);

				if first_transfer_result.is_err() || second_transfer_result.is_err() {
					return CallResult {
						exit_reason: ExitReason::Error(ExitError::DesignatedInvalid),
						value: vec![],
						contract: context.contract,
						gas_used: EvmGasUsed::get().into(),
						gas_limit: U256::zero(),
					};
				}
			}
			None => {
				return CallResult {
					exit_reason: ExitReason::Error(ExitError::DesignatedInvalid),
					value: vec![],
					contract: context.contract,
					gas_used: EvmGasUsed::get().into(),
					gas_limit: U256::zero(),
				}
			}
		}

		CallResult {
			exit_reason: ExitReason::Succeed(ExitSucceed::Returned),
			value: vec![],
			contract: context.contract,
			gas_used: EvmGasUsed::get().into(),
			gas_limit: U256::zero(),
		}
	}

	fn view(_context: CallContext, _data: Vec<u8>, _gas: u64) -> CallResult {
		unimplemented!()
	}
}

pub struct HydraErc20Mapping;
impl Erc20Mapping<AssetId> for HydraErc20Mapping {
	fn asset_address(asset_id: AssetId) -> EvmAddress {
		Self::encode_evm_address(asset_id)
	}
	fn address_to_asset(address: EvmAddress) -> Option<AssetId> {
		Self::decode_evm_address(address)
	}
}
impl Erc20Encoding<AssetId> for HydraErc20Mapping {
	fn encode_evm_address(asset_id: AssetId) -> EvmAddress {
		let asset_id_bytes: [u8; 4] = asset_id.to_le_bytes();

		let mut evm_address_bytes = [0u8; 20];

		evm_address_bytes[15] = 1;

		for i in 0..4 {
			evm_address_bytes[16 + i] = asset_id_bytes[3 - i];
		}

		EvmAddress::from(evm_address_bytes)
	}

	fn decode_evm_address(evm_address: EvmAddress) -> Option<AssetId> {
		if !is_asset_address(evm_address) {
			return None;
		}

		let mut asset_id: u32 = 0;
		for byte in evm_address.as_bytes() {
			asset_id = (asset_id << 8) | (*byte as u32);
		}

		Some(asset_id)
	}
}

pub fn is_asset_address(address: H160) -> bool {
	let asset_address_prefix = &(H160::from(hex!("0000000000000000000000000000000100000000"))[0..16]);

	&address.to_fixed_bytes()[0..16] == asset_address_prefix
}

pub struct DummyGasWeightMapping;
impl pallet_evm::GasWeightMapping for DummyGasWeightMapping {
	fn gas_to_weight(gas: u64, _without_base_weight: bool) -> Weight {
		Weight::from_parts(gas, gas / 4)
	}
	fn weight_to_gas(_weight: Weight) -> u64 {
		0
	}
}

impl Config for Test {
	type Currency = FungibleCurrencies<Test>;
	type Evm = EvmMock;
	type Router = Router;
	type EvmAccounts = EvmAccounts;
	type Erc20Mapping = HydraErc20Mapping;
	type GasWeightMapping = DummyGasWeightMapping;
	type GasLimit = LiquidationGasLimit;
	type PokeGasLimit = PokeGasLimit;
	type ProfitReceiver = TreasuryAccount;
	type RouterWeightInfo = ();
	type WeightInfo = ();
	type HollarId = HollarId;
	type FlashMinter = ();
	type EvmErrorDecoder = EvmErrorDecodeMock;
	type AuthorityOrigin = EnsureRoot<AccountId>;
	type GigaHdx = GigaHdxSupportMock;
	type RecordedProofSize = RecordedProofSize;
}

/// Liquidation unit tests never reach the gigahdx seize path (they bail on the
/// non-HOLLAR debt-asset guard), so every seize method just errors. The
/// asset/account getters mirror the real runtime ids (67 / 670).
pub struct GigaHdxSupportMock;

impl hydradx_traits::gigahdx::Seize<AccountId> for GigaHdxSupportMock {
	fn realize_yield(_borrower: &AccountId) -> frame_support::dispatch::DispatchResult {
		Err(DispatchError::Other("no gigahdx seize source configured"))
	}
	fn snapshot_stake(_borrower: &AccountId) -> Result<(primitives::Balance, primitives::Balance), DispatchError> {
		Err(DispatchError::Other("no gigahdx seize source configured"))
	}
	fn on_pre_seize(_borrower: &AccountId) -> Result<primitives::Balance, DispatchError> {
		Err(DispatchError::Other("no gigahdx seize source configured"))
	}
	fn on_seize(
		_borrower: &AccountId,
		_recipient: &AccountId,
		_seize_hdx: primitives::Balance,
		_seize_gigahdx: primitives::Balance,
		_orig_gigahdx: primitives::Balance,
	) -> frame_support::dispatch::DispatchResult {
		Err(DispatchError::Other("no gigahdx seize source configured"))
	}
}

impl crate::traits::GigaHdxSupport<AccountId> for GigaHdxSupportMock {
	fn gigahdx_asset_id() -> AssetId {
		67
	}
	fn sthdx_asset_id() -> AssetId {
		670
	}
	fn liquidation_account() -> AccountId {
		AccountId::new([7u8; 32])
	}
	fn pool_contract() -> Option<primitives::EvmAddress> {
		None
	}
	fn borrower_pool_debt(_borrower: &AccountId, _debt_asset: AssetId) -> Result<primitives::Balance, DispatchError> {
		Err(DispatchError::Other("no gigahdx seize source configured"))
	}
	fn clear_conflicting_votes(
		_borrower: &AccountId,
		_max_remaining_hdx: primitives::Balance,
	) -> Result<u32, DispatchError> {
		Ok(0)
	}

	fn clear_weight_for(_user: primitives::EvmAddress) -> frame_support::weights::Weight {
		frame_support::weights::Weight::zero()
	}
}

pub struct EvmErrorDecodeMock;

impl Convert<CallResult, DispatchError> for EvmErrorDecodeMock {
	fn convert(_call_result: CallResult) -> DispatchError {
		DispatchError::Other("Call failed")
	}
}

parameter_types! {
	pub DefaultRoutePoolType: PoolType<AssetId> = PoolType::Omnipool;
	pub const RouteValidationOraclePeriod: OraclePeriod = OraclePeriod::TenMinutes;
}

pub struct PriceProviderMock {}

impl PriceOracle<AssetId> for PriceProviderMock {
	type Price = Ratio;

	fn price(route: &[Trade<AssetId>], _: OraclePeriod) -> Option<Ratio> {
		let has_insufficient_asset = route.iter().any(|t| t.asset_in > 2000 || t.asset_out > 2000);
		if has_insufficient_asset {
			return None;
		}
		Some(Ratio::new(88, 100))
	}
}

impl pallet_route_executor::Config for Test {
	type AssetId = AssetId;
	type Balance = Balance;
	type NativeAssetId = HDXAssetId;
	type Currency = FungibleCurrencies<Test>;
	type AMM = Omnipool;
	type OraclePriceProvider = PriceProviderMock;
	type OraclePeriod = RouteValidationOraclePeriod;
	type DefaultRoutePoolType = DefaultRoutePoolType;
	type ForceInsertOrigin = EnsureRoot<Self::AccountId>;
	type WeightInfo = ();
}

impl pallet_broadcast::Config for Test {}

parameter_types! {
	pub const BlockHashCount: u64 = 250;
	pub const SS58Prefix: u8 = 63;
	pub const MaxReserves: u32 = 50;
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
	type AccountData = pallet_balances::AccountData<u128>;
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

impl orml_tokens::Config for Test {
	type Balance = Balance;
	type Amount = Amount;
	type CurrencyId = AssetId;
	type WeightInfo = ();
	type ExistentialDeposits = ExistentialDeposits;
	type MaxLocks = ();
	type DustRemovalWhitelist = Nothing;
	type ReserveIdentifier = NamedReserveIdentifier;
	type MaxReserves = MaxReserves;
	type CurrencyHooks = ();
}

parameter_types! {
	pub const HDXAssetId: AssetId = HDX;
	pub const LRNAAssetId: AssetId = LRNA;
	pub const PositionCollectionId: u32 = 1000;

	pub const ExistentialDeposit: u128 = 500;
	pub ProtocolFee: Permill = Permill::from_percent(0);
	pub AssetFee: Permill = Permill::from_percent(0);
	pub BurnFee: Permill = Permill::from_percent(0);
	pub AssetWeightCap: Permill = Permill::from_percent(100);
	pub MinAddedLiquidity: Balance = 1000u128;
	pub MinTradeAmount: Balance = 1000u128;
	pub MaxInRatio: Balance = 1u128;
	pub MaxOutRatio: Balance = 1u128;
	pub const TVLCap: Balance = Balance::MAX;

	pub const TransactionByteFee: Balance = 10 * ONE / 100_000;

	pub const TreasuryPalletId: PalletId = PalletId(*b"aca/trsy");
	pub TreasuryAccount: AccountId = TreasuryPalletId::get().into_account_truncating();
}

impl pallet_balances::Config for Test {
	type MaxLocks = ();
	type Balance = Balance;
	type RuntimeEvent = RuntimeEvent;
	type DustRemoval = ();
	type ExistentialDeposit = ExistentialDeposit;
	type AccountStore = frame_system::Pallet<Test>;
	type WeightInfo = ();
	type MaxReserves = MaxReserves;
	type ReserveIdentifier = NamedReserveIdentifier;
	type FreezeIdentifier = ();
	type MaxFreezes = ();
	type RuntimeHoldReason = ();
	type RuntimeFreezeReason = ();
	type DoneSlashHandler = ();
}

impl pallet_currencies::Config for Test {
	type MultiCurrency = Tokens;
	type NativeCurrency = BasicCurrencyAdapter<Test, Balances, Amount, u32>;
	type Erc20Currency = MockErc20Currency<Test>;
	type BoundErc20 = MockBoundErc20<Test>;
	type ReserveAccount = TreasuryAccount;
	type GetNativeCurrencyId = HDXAssetId;
	type RegistryInspect = MockBoundErc20<Test>;
	type EgressHandler = pallet_currencies::MockEgressHandler<Test>;
	type BoundErc20DepositHandler = ();
	type BoundErc20TransferMaxWeight = ();
	type WeightInfo = ();
}

parameter_types! {
	#[derive(PartialEq, Debug)]
	pub RegistryStringLimit: u32 = 100;
	#[derive(PartialEq, Debug)]
	pub MinRegistryStringLimit: u32 = 2;
	pub const SequentialIdOffset: u32 = 1_000_000;
}

type AssetLocation = u8;

impl pallet_asset_registry::Config for Test {
	type RegistryOrigin = EnsureRoot<AccountId>;
	type Currency = Tokens;
	type UpdateOrigin = EnsureSigned<AccountId>;
	type AssetId = AssetId;
	type AssetNativeLocation = AssetLocation;
	type StringLimit = RegistryStringLimit;
	type MinStringLimit = MinRegistryStringLimit;
	type SequentialIdStartAt = SequentialIdOffset;
	type RegisterAssetHook = ();
	type WeightInfo = ();
}

impl pallet_omnipool::Config for Test {
	type AssetId = AssetId;
	type PositionItemId = u32;
	type Currency = Currencies;
	type HubAssetId = LRNAAssetId;
	type WeightInfo = ();
	type HdxAssetId = HDXAssetId;
	type NFTCollectionId = PositionCollectionId;
	type NFTHandler = DummyNFT;
	type AssetRegistry = AssetRegistry;
	type MinimumTradingLimit = MinTradeAmount;
	type MinimumPoolLiquidity = MinAddedLiquidity;
	type UpdateTradabilityOrigin = EnsureRoot<Self::AccountId>;
	type MaxInRatio = MaxInRatio;
	type MaxOutRatio = MaxOutRatio;
	type CollectionId = u32;
	type AuthorityOrigin = EnsureRoot<Self::AccountId>;
	type OmnipoolHooks = ();
	type PriceBarrier = ();
	type MinWithdrawalFee = ();
	type ExternalPriceOracle = WithdrawFeePriceOracle;
	type Fee = FeeProvider;
	type BaseFeeOnly = frame_support::traits::Nothing;
	type BurnProtocolFee = BurnFee;
}

pub struct DummyNFT;

impl Inspect<AccountId> for DummyNFT {
	type ItemId = u32;
	type CollectionId = u32;

	fn owner(_class: &Self::CollectionId, _instance: &Self::ItemId) -> Option<AccountId> {
		unimplemented!()
	}
}

impl Create<AccountId> for DummyNFT {
	fn create_collection(_class: &Self::CollectionId, _who: &AccountId, _admin: &AccountId) -> DispatchResult {
		Ok(())
	}
}

impl Mutate<AccountId> for DummyNFT {
	fn mint_into(_class: &Self::CollectionId, _instance: &Self::ItemId, _who: &AccountId) -> DispatchResult {
		Ok(())
	}

	fn burn(
		_class: &Self::CollectionId,
		_instance: &Self::ItemId,
		_maybe_check_owner: Option<&AccountId>,
	) -> DispatchResult {
		Ok(())
	}
}

pub struct WithdrawFeePriceOracle;

impl ExternalPriceProvider<AssetId, EmaPrice> for WithdrawFeePriceOracle {
	type Error = DispatchError;

	fn get_price(_asset_a: AssetId, _asset_b: AssetId) -> Result<EmaPrice, Self::Error> {
		unimplemented!()
	}

	fn get_price_weight() -> Weight {
		unimplemented!()
	}
}

pub struct FeeProvider;

impl GetDynamicFee<(AssetId, Balance)> for FeeProvider {
	type Fee = (Permill, Permill);
	fn get(_: (AssetId, Balance)) -> Self::Fee {
		(Permill::from_percent(0), Permill::from_percent(0))
	}

	fn get_and_store(key: (AssetId, Balance)) -> Self::Fee {
		Self::get(key)
	}
}

pub struct EvmNonceProviderMock;
impl pallet_evm_accounts::EvmNonceProvider for EvmNonceProviderMock {
	fn get_nonce(_evm_address: H160) -> U256 {
		U256::zero()
	}
}

pub struct FeeCurrencyMock;
impl AccountFeeCurrency<AccountId> for FeeCurrencyMock {
	type AssetId = AssetId;

	fn get(_a: &AccountId) -> Self::AssetId {
		unimplemented!()
	}
	fn set(_who: &AccountId, _asset_id: Self::AssetId) -> DispatchResult {
		unimplemented!()
	}
	fn is_payment_currency(_asset_id: Self::AssetId) -> DispatchResult {
		unimplemented!()
	}
}

impl pallet_evm_accounts::Config for Test {
	type FeeMultiplier = ConstU32<10>;
	type EvmNonceProvider = EvmNonceProviderMock;
	type ControllerOrigin = EnsureRoot<AccountId>;
	type NttEmergencyOrigin = EnsureRoot<AccountId>;
	type AssetId = AssetId;
	type Currency = FungibleCurrencies<Test>;
	type ExistentialDeposits = ExistentialDeposits;
	type FeeCurrency = FeeCurrencyMock;
	type WeightInfo = ();
}

pub struct ExtBuilder {
	endowed_accounts: Vec<(AccountId, AssetId, Balance)>,
	init_pool: Option<(FixedU128, FixedU128)>,
}

impl Default for ExtBuilder {
	fn default() -> Self {
		Self {
			endowed_accounts: vec![
				(ALICE, HDX, ALICE_HDX_INITIAL_BALANCE),
				(MONEY_MARKET, HDX, 1_000_000_000_000 * ONE),
				(MONEY_MARKET, DOT, 1_000_000_000_000 * ONE),
				(ALICE, DAI, 1_000_000_000_000_000_000 * ONE),
				(ALICE, DOT, ALICE_DOT_INITIAL_BALANCE),
				(BOB, HDX, 1_000_000_000 * ONE),
				(BOB, DOT, 1_000_000_000 * ONE),
				(Omnipool::protocol_account(), HDX, 1_000_000 * ONE),
				(Omnipool::protocol_account(), LRNA, 1_000_000 * ONE),
				(Omnipool::protocol_account(), DAI, 1_000_000 * ONE),
				(Omnipool::protocol_account(), DOT, 1_000_000 * ONE),
			],
			init_pool: Some((FixedU128::from_float(0.5), FixedU128::from(1))),
		}
	}
}

impl ExtBuilder {
	pub fn build(self) -> sp_io::TestExternalities {
		let mut t = frame_system::GenesisConfig::<Test>::default().build_storage().unwrap();

		let registered_assets = vec![
			(
				Some(LRNA),
				Some::<BoundedVec<u8, RegistryStringLimit>>(b"LRNA".to_vec().try_into().unwrap()),
				10_000,
				Some::<BoundedVec<u8, RegistryStringLimit>>(b"LRNA".to_vec().try_into().unwrap()),
				Some(12),
				None::<Balance>,
				true,
			),
			(
				Some(DAI),
				Some::<BoundedVec<u8, RegistryStringLimit>>(b"DAI".to_vec().try_into().unwrap()),
				10_000,
				Some::<BoundedVec<u8, RegistryStringLimit>>(b"DAI".to_vec().try_into().unwrap()),
				Some(12),
				None::<Balance>,
				true,
			),
			(
				Some(DOT),
				Some::<BoundedVec<u8, RegistryStringLimit>>(b"DOT".to_vec().try_into().unwrap()),
				10_000,
				Some::<BoundedVec<u8, RegistryStringLimit>>(b"DOT".to_vec().try_into().unwrap()),
				Some(12),
				None::<Balance>,
				true,
			),
		];

		let mut initial_native_accounts: Vec<(AccountId, Balance)> = vec![];
		let additional_accounts: Vec<(AccountId, Balance)> = self
			.endowed_accounts
			.iter()
			.filter(|a| a.1 == HDX)
			.flat_map(|(x, _, amount)| vec![((*x).clone(), *amount)])
			.collect::<_>();

		initial_native_accounts.extend(additional_accounts);

		pallet_asset_registry::GenesisConfig::<Test> {
			registered_assets,
			..Default::default()
		}
		.assimilate_storage(&mut t)
		.unwrap();

		pallet_balances::GenesisConfig::<Test> {
			balances: initial_native_accounts,
			dev_accounts: None,
		}
		.assimilate_storage(&mut t)
		.unwrap();

		orml_tokens::GenesisConfig::<Test> {
			balances: self.endowed_accounts,
		}
		.assimilate_storage(&mut t)
		.unwrap();

		let mut ext: sp_io::TestExternalities = t.into();

		ext.execute_with(|| {
			System::set_block_number(1);
		});

		if let Some((stable_price, native_price)) = self.init_pool {
			ext.execute_with(|| {
				assert_ok!(Omnipool::add_token(
					RuntimeOrigin::root(),
					HDXAssetId::get(),
					native_price,
					Permill::from_percent(100),
					Omnipool::protocol_account(),
				));
				assert_ok!(Omnipool::add_token(
					RuntimeOrigin::root(),
					DAI,
					stable_price,
					Permill::from_percent(100),
					Omnipool::protocol_account(),
				));
				assert_ok!(Omnipool::add_token(
					RuntimeOrigin::root(),
					DOT,
					stable_price,
					Permill::from_percent(100),
					Omnipool::protocol_account(),
				));
			});
		}

		ext
	}
}
