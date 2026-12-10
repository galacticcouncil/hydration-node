use codec::{Decode, Encode};
use frame_support::sp_runtime::app_crypto::sp_core::U256;
use frame_support::sp_runtime::{DispatchError, DispatchResult, RuntimeDebug};
use pallet_evm::ExitReason;
use primitives::EvmAddress;
use sp_std::vec::Vec;

pub trait InspectEvmAccounts<AccountId> {
	/// Returns `True` if the account is EVM truncated account.
	fn is_evm_account(account_id: AccountId) -> bool;

	/// get the EVM address from the substrate address.
	fn evm_address(account_id: &impl AsRef<[u8; 32]>) -> EvmAddress;

	/// Get the truncated address from the EVM address.
	fn truncated_account_id(evm_address: EvmAddress) -> AccountId;

	/// Return the Substrate address bound to the EVM account. If not bound, returns `None`.
	fn bound_account_id(evm_address: EvmAddress) -> Option<AccountId>;

	/// Get the Substrate address from the EVM address.
	/// Returns the truncated version of the address if the address wasn't bind.
	fn account_id(evm_address: EvmAddress) -> AccountId;

	/// Returns `True` if the address is allowed to deploy smart contracts.
	fn can_deploy_contracts(evm_address: EvmAddress) -> bool;

	/// Returns `True` if the address is allowed to manage balances and tokens.
	fn is_approved_contract(address: EvmAddress) -> bool;
}

#[derive(Encode, Decode, Eq, PartialEq, Copy, Clone, RuntimeDebug)]
pub struct CallContext {
	pub contract: EvmAddress,
	/// msg.sender
	pub sender: EvmAddress,
	/// tx.origin
	pub origin: EvmAddress,
}

impl CallContext {
	pub fn new(contract: EvmAddress, sender: EvmAddress, origin: EvmAddress) -> Self {
		Self {
			contract,
			sender,
			origin,
		}
	}

	pub fn new_call(contract: EvmAddress, sender: EvmAddress) -> Self {
		Self {
			contract,
			sender,
			origin: sender,
		}
	}

	pub fn new_view(contract: EvmAddress) -> Self {
		Self {
			contract,
			sender: EvmAddress::default(),
			origin: EvmAddress::default(),
		}
	}
}

#[derive(Clone, Debug)]
pub struct CallResult {
	pub exit_reason: ExitReason,
	pub value: Vec<u8>,
	pub contract: EvmAddress,
	pub gas_used: U256,
	pub gas_limit: U256,
}

pub trait EVM<EvmResult> {
	fn call(context: CallContext, data: Vec<u8>, value: U256, gas: u64) -> EvmResult;
	fn view(context: CallContext, data: Vec<u8>, gas: u64) -> EvmResult;
}

pub trait MaybeEvmCall<RuntimeCall> {
	fn is_evm_call(call: &RuntimeCall) -> bool;
}

/// ERC20 interface adapter
pub trait ERC20 {
	type Balance;

	fn name(context: CallContext) -> Option<Vec<u8>>;
	fn symbol(context: CallContext) -> Option<Vec<u8>>;
	fn decimals(context: CallContext) -> Option<u8>;
	fn total_supply(context: CallContext) -> Self::Balance;
	fn balance_of(context: CallContext, address: EvmAddress) -> Self::Balance;
	fn allowance(context: CallContext, owner: EvmAddress, spender: EvmAddress) -> Self::Balance;
	fn approve(context: CallContext, spender: EvmAddress, value: Self::Balance) -> DispatchResult;
	fn transfer(context: CallContext, to: EvmAddress, value: Self::Balance) -> DispatchResult;
	fn transfer_from(context: CallContext, from: EvmAddress, to: EvmAddress, value: Self::Balance) -> DispatchResult;
}

/// Encoding from AssetId and Erc20 EVM addresses
pub trait Erc20Encoding<AssetId> {
	fn encode_evm_address(asset_id: AssetId) -> EvmAddress;
	fn decode_evm_address(evm_address: EvmAddress) -> Option<AssetId>;
}

/// Mapping from Assets to ERC20 contract addresses
pub trait Erc20Mapping<AssetId> {
	fn asset_address(asset_id: AssetId) -> EvmAddress;
	fn address_to_asset(address: EvmAddress) -> Option<AssetId>;
}

pub trait Erc20Inspect<CurrencyId> {
	fn contract_address(id: CurrencyId) -> Option<EvmAddress>;

	fn is_atoken(asset_id: CurrencyId) -> bool;
}

pub trait Erc20OnDust<AccountId, CurrencyId> {
	fn on_dust(
		account: &AccountId,
		dust_dest_account: &AccountId,
		currency_id: CurrencyId,
	) -> frame_support::dispatch::DispatchResult;
}

/// Support for providing extra gas to EVM calls.
/// Used when an operation runs out of gas and needs additional gas for retries.
pub trait ExtraGasSupport {
	/// Set extra gas to be added to subsequent EVM calls
	fn set_extra_gas(gas: u64);
	/// Clear any previously set extra gas
	fn clear_extra_gas();
	/// Returns the dispatch error that indicates an out of gas condition
	fn out_of_gas_error() -> DispatchError;
}

/// Support for overriding the EVM fee payer.
/// Used when a controller account should pay EVM gas fees
/// on behalf of another account (e.g., a pureProxy).
pub trait EvmFeePayerSupport {
	type AccountId;

	fn set_fee_payer(payer: Self::AccountId) -> Option<Self::AccountId>;
	fn clear_fee_payer() -> Option<Self::AccountId>;
}

/// what the evm calls nested inside a runtime call used
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NestedEvmUsage {
	/// standard gas, without proof-size gas
	pub gas: u64,
	/// gas as ref time plus the measured proof size
	pub weight: frame_support::weights::Weight,
	/// a nested call ran out of gas because the budget capped its limit
	pub out_of_budget: bool,
}

/// meters evm calls nested in runtime code, such as the erc20 calls behind a contract-bound asset
pub mod nested_evm {
	use super::NestedEvmUsage;
	use frame_support::weights::Weight;

	#[derive(Default)]
	struct Meter {
		usage: NestedEvmUsage,
		budget: Option<u64>,
	}

	environmental::environmental!(meter: Meter);

	/// runs `f` and returns what the nested evm calls inside it used; `gas_budget` caps their total
	/// gas. meters nest and only the innermost one records
	pub fn meter<R>(gas_budget: Option<u64>, f: impl FnOnce() -> R) -> (R, NestedEvmUsage) {
		let mut state = Meter {
			budget: gas_budget,
			..Default::default()
		};
		let result = meter::using(&mut state, f);
		(result, state.usage)
	}

	/// the gas limit a nested call may use under the active budget, and whether the budget lowered it
	pub fn cap_gas_limit(gas_limit: u64) -> (u64, bool) {
		meter::with(|m| match m.budget {
			Some(budget) if budget < gas_limit => (budget, true),
			_ => (gas_limit, false),
		})
		.unwrap_or((gas_limit, false))
	}

	/// records a finished nested call
	pub fn record(gas: u64, weight: Weight, out_of_budget: bool) {
		meter::with(|m| {
			m.usage.gas = m.usage.gas.saturating_add(gas);
			m.usage.weight = m.usage.weight.saturating_add(weight);
			m.usage.out_of_budget |= out_of_budget;
			if let Some(budget) = m.budget.as_mut() {
				*budget = budget.saturating_sub(gas);
			}
		});
	}

	#[cfg(test)]
	mod tests {
		use super::*;

		#[test]
		fn meter_caps_nested_calls_and_tracks_the_budget() {
			let (_, usage) = meter(Some(150_000), || {
				assert_eq!(cap_gas_limit(100_000), (100_000, false));
				record(60_000, Weight::from_parts(1, 10), false);
				assert_eq!(cap_gas_limit(100_000), (90_000, true));
				record(90_000, Weight::from_parts(2, 20), true);
				assert_eq!(cap_gas_limit(100_000), (0, true));
			});
			assert_eq!(usage.gas, 150_000);
			assert_eq!(usage.weight, Weight::from_parts(3, 30));
			assert!(usage.out_of_budget);
		}

		#[test]
		fn inner_meter_shadows_the_outer_one() {
			let (inner, outer) = meter(Some(10), || {
				let (_, inner) = meter(None, || {
					assert_eq!(cap_gas_limit(1_000), (1_000, false));
					record(500, Weight::zero(), false);
				});
				inner
			});
			assert_eq!(inner.gas, 500);
			assert_eq!(outer.gas, 0);
		}

		#[test]
		fn no_meter_means_no_cap() {
			assert_eq!(cap_gas_limit(400_000), (400_000, false));
			record(1, Weight::zero(), false);
		}
	}
}
