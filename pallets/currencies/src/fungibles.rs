use crate::module::{BalanceOf, CurrencyIdOf};
use crate::{Config, Error, Pallet};
use frame_support::fail;
use frame_support::traits::fungibles::Inspect as FungibleInspect;
use frame_support::traits::{
	tokens::{
		fungible, fungibles, DepositConsequence, Fortitude, Precision, Preservation, Provenance, WithdrawConsequence,
	},
	ExistenceRequirement,
};

use hydradx_traits::circuit_breaker::AssetWithdrawHandler;
use hydradx_traits::{BoundErc20, Inspect};
use orml_traits::currency::{OnDeposit, OnTransfer};
use orml_traits::{Handler, MultiCurrency};
use orml_utilities::with_transaction_result;
#[cfg(any(feature = "try-runtime", test))]
use sp_runtime::traits::Zero;
use sp_runtime::traits::{CheckedSub, Get};
use sp_runtime::DispatchError;
use sp_std::marker::PhantomData;
use sp_std::vec::Vec;

pub struct FungibleCurrencies<T>(PhantomData<T>);

impl<T: Config> fungibles::Inspect<T::AccountId> for FungibleCurrencies<T>
where
	T::MultiCurrency: fungibles::Inspect<T::AccountId>,
	<T::MultiCurrency as fungibles::Inspect<T::AccountId>>::AssetId: From<CurrencyIdOf<T>>,
	<T::MultiCurrency as fungibles::Inspect<T::AccountId>>::Balance: Into<BalanceOf<T>> + From<BalanceOf<T>>,
	WithdrawConsequence<BalanceOf<T>>:
		From<WithdrawConsequence<<T::MultiCurrency as fungibles::Inspect<T::AccountId>>::Balance>>,
	T::NativeCurrency: fungible::Inspect<T::AccountId>,
	<T::NativeCurrency as fungible::Inspect<T::AccountId>>::Balance: Into<BalanceOf<T>> + From<BalanceOf<T>>,
	WithdrawConsequence<BalanceOf<T>>:
		From<WithdrawConsequence<<T::NativeCurrency as fungible::Inspect<T::AccountId>>::Balance>>,
{
	type AssetId = CurrencyIdOf<T>;
	type Balance = BalanceOf<T>;

	fn total_issuance(asset: Self::AssetId) -> Self::Balance {
		<Pallet<T>>::total_issuance(asset)
	}

	fn minimum_balance(asset: Self::AssetId) -> Self::Balance {
		<Pallet<T>>::minimum_balance(asset)
	}

	fn total_balance(asset: Self::AssetId, who: &T::AccountId) -> Self::Balance {
		<Pallet<T>>::total_balance(asset, who)
	}

	fn balance(asset: Self::AssetId, who: &T::AccountId) -> Self::Balance {
		if asset == T::GetNativeCurrencyId::get() {
			<T::NativeCurrency as fungible::Inspect<T::AccountId>>::balance(who).into()
		} else {
			match T::BoundErc20::contract_address(asset) {
				Some(contract) => T::Erc20Currency::free_balance(contract, who),
				None => <T::MultiCurrency as fungibles::Inspect<T::AccountId>>::balance(asset.into(), who).into(),
			}
		}
	}

	fn reducible_balance(
		asset: Self::AssetId,
		who: &T::AccountId,
		preservation: Preservation,
		force: Fortitude,
	) -> Self::Balance {
		if asset == T::GetNativeCurrencyId::get() {
			<T::NativeCurrency as fungible::Inspect<T::AccountId>>::reducible_balance(who, preservation, force).into()
		} else {
			match T::BoundErc20::contract_address(asset) {
				Some(contract) => T::Erc20Currency::free_balance(contract, who),
				None => <T::MultiCurrency as fungibles::Inspect<T::AccountId>>::reducible_balance(
					asset.into(),
					who,
					preservation,
					force,
				)
				.into(),
			}
		}
	}

	fn can_deposit(
		asset: Self::AssetId,
		who: &T::AccountId,
		amount: Self::Balance,
		provenance: Provenance,
	) -> DepositConsequence {
		if asset == T::GetNativeCurrencyId::get() {
			<T::NativeCurrency as fungible::Inspect<T::AccountId>>::can_deposit(who, amount.into(), provenance)
		} else {
			match T::BoundErc20::contract_address(asset) {
				Some(_) => DepositConsequence::UnknownAsset,
				None => <T::MultiCurrency as fungibles::Inspect<T::AccountId>>::can_deposit(
					asset.into(),
					who,
					amount.into(),
					provenance,
				),
			}
		}
	}

	fn can_withdraw(
		asset: Self::AssetId,
		who: &T::AccountId,
		amount: Self::Balance,
	) -> WithdrawConsequence<Self::Balance> {
		if asset == T::GetNativeCurrencyId::get() {
			<T::NativeCurrency as fungible::Inspect<T::AccountId>>::can_withdraw(who, amount.into()).into()
		} else {
			match T::BoundErc20::contract_address(asset) {
				Some(_) => WithdrawConsequence::UnknownAsset,
				None => <T::MultiCurrency as fungibles::Inspect<T::AccountId>>::can_withdraw(
					asset.into(),
					who,
					amount.into(),
				)
				.into(),
			}
		}
	}

	fn asset_exists(asset: Self::AssetId) -> bool {
		if asset == T::GetNativeCurrencyId::get() {
			true
		} else {
			match T::BoundErc20::contract_address(asset) {
				Some(_) => true,
				None => <T::MultiCurrency as fungibles::Inspect<T::AccountId>>::asset_exists(asset.into()),
			}
		}
	}
}

impl<T: Config> fungibles::metadata::Inspect<T::AccountId> for FungibleCurrencies<T>
where
	T::MultiCurrency: fungibles::Inspect<T::AccountId>,
	<T::MultiCurrency as fungibles::Inspect<T::AccountId>>::AssetId: From<CurrencyIdOf<T>>,
	<T::MultiCurrency as fungibles::Inspect<T::AccountId>>::Balance: Into<BalanceOf<T>> + From<BalanceOf<T>>,
	WithdrawConsequence<BalanceOf<T>>:
		From<WithdrawConsequence<<T::MultiCurrency as fungibles::Inspect<T::AccountId>>::Balance>>,
	T::NativeCurrency: fungible::Inspect<T::AccountId>,
	<T::NativeCurrency as fungible::Inspect<T::AccountId>>::Balance: Into<BalanceOf<T>> + From<BalanceOf<T>>,
	WithdrawConsequence<BalanceOf<T>>:
		From<WithdrawConsequence<<T::NativeCurrency as fungible::Inspect<T::AccountId>>::Balance>>,
{
	fn name(asset: Self::AssetId) -> Vec<u8> {
		T::RegistryInspect::asset_name(asset).unwrap_or_default()
	}

	fn symbol(asset: Self::AssetId) -> Vec<u8> {
		T::RegistryInspect::asset_symbol(asset).unwrap_or_default()
	}

	fn decimals(asset: Self::AssetId) -> u8 {
		T::RegistryInspect::decimals(asset).unwrap_or_default()
	}
}

impl<T: Config> fungibles::Unbalanced<T::AccountId> for FungibleCurrencies<T>
where
	T::MultiCurrency: fungibles::Unbalanced<T::AccountId>,
	T::NativeCurrency: fungible::Unbalanced<T::AccountId>, // + fungible::Inspect<T::AccountId>,
	T::MultiCurrency: fungibles::Inspect<T::AccountId>,
	<T::MultiCurrency as fungibles::Inspect<T::AccountId>>::AssetId: From<CurrencyIdOf<T>>,
	<T::MultiCurrency as fungibles::Inspect<T::AccountId>>::Balance: Into<BalanceOf<T>> + From<BalanceOf<T>>,
	WithdrawConsequence<BalanceOf<T>>:
		From<WithdrawConsequence<<T::MultiCurrency as fungibles::Inspect<T::AccountId>>::Balance>>,
	T::NativeCurrency: fungible::Inspect<T::AccountId>,
	<T::NativeCurrency as fungible::Inspect<T::AccountId>>::Balance: Into<BalanceOf<T>> + From<BalanceOf<T>>,
	WithdrawConsequence<BalanceOf<T>>:
		From<WithdrawConsequence<<T::NativeCurrency as fungible::Inspect<T::AccountId>>::Balance>>,
{
	fn handle_dust(dust: fungibles::Dust<T::AccountId, Self>) {
		let asset = dust.0;
		if asset == T::GetNativeCurrencyId::get() {
			<T::NativeCurrency as fungible::Unbalanced<T::AccountId>>::handle_dust(fungible::Dust(dust.1.into()))
		} else {
			match T::BoundErc20::contract_address(asset) {
				Some(_) => {}
				None => <T::MultiCurrency as fungibles::Unbalanced<T::AccountId>>::handle_dust(fungibles::Dust(
					dust.0.into(),
					dust.1.into(),
				)),
			}
		}
	}

	fn write_balance(
		asset: Self::AssetId,
		who: &T::AccountId,
		amount: Self::Balance,
	) -> Result<Option<Self::Balance>, DispatchError> {
		if asset == T::GetNativeCurrencyId::get() {
			let result = <T::NativeCurrency as fungible::Unbalanced<T::AccountId>>::write_balance(who, amount.into())?;
			Ok(result.map(|balance| balance.into()))
		} else {
			match T::BoundErc20::contract_address(asset) {
				Some(_) => fail!(Error::<T>::NotSupported),
				None => {
					let result = <T::MultiCurrency as fungibles::Unbalanced<T::AccountId>>::write_balance(
						asset.into(),
						who,
						amount.into(),
					)?;
					Ok(result.map(|balance| balance.into()))
				}
			}
		}
	}

	fn set_total_issuance(asset: Self::AssetId, amount: Self::Balance) {
		if asset == T::GetNativeCurrencyId::get() {
			<T::NativeCurrency as fungible::Unbalanced<T::AccountId>>::set_total_issuance(amount.into())
		} else if T::BoundErc20::contract_address(asset).is_none() {
			<T::MultiCurrency as fungibles::Unbalanced<T::AccountId>>::set_total_issuance(asset.into(), amount.into())
		}
	}

	fn deactivate(asset: Self::AssetId, amount: Self::Balance) {
		if asset == T::GetNativeCurrencyId::get() {
			<T::NativeCurrency as fungible::Unbalanced<T::AccountId>>::deactivate(amount.into())
		} else if T::BoundErc20::contract_address(asset).is_none() {
			<T::MultiCurrency as fungibles::Unbalanced<T::AccountId>>::deactivate(asset.into(), amount.into())
		}
	}

	fn reactivate(asset: Self::AssetId, amount: Self::Balance) {
		if asset == T::GetNativeCurrencyId::get() {
			<T::NativeCurrency as fungible::Unbalanced<T::AccountId>>::reactivate(amount.into())
		} else if T::BoundErc20::contract_address(asset).is_none() {
			<T::MultiCurrency as fungibles::Unbalanced<T::AccountId>>::reactivate(asset.into(), amount.into())
		}
	}
}

impl<T: Config> fungibles::Mutate<T::AccountId> for FungibleCurrencies<T>
where
	T::MultiCurrency: fungibles::Inspect<T::AccountId> + fungibles::Mutate<T::AccountId>,
	<T::MultiCurrency as fungibles::Inspect<T::AccountId>>::AssetId: From<CurrencyIdOf<T>>,
	<T::MultiCurrency as fungibles::Inspect<T::AccountId>>::Balance: Into<BalanceOf<T>> + From<BalanceOf<T>>,
	WithdrawConsequence<BalanceOf<T>>:
		From<WithdrawConsequence<<T::MultiCurrency as fungibles::Inspect<T::AccountId>>::Balance>>,
	T::NativeCurrency: fungible::Inspect<T::AccountId> + fungible::Mutate<T::AccountId>,
	<T::NativeCurrency as fungible::Inspect<T::AccountId>>::Balance: Into<BalanceOf<T>> + From<BalanceOf<T>>,
	WithdrawConsequence<BalanceOf<T>>:
		From<WithdrawConsequence<<T::NativeCurrency as fungible::Inspect<T::AccountId>>::Balance>>,
	Result<Self::Balance, DispatchError>:
		From<Result<<T::NativeCurrency as fungible::Inspect<T::AccountId>>::Balance, DispatchError>>,
	Result<Self::Balance, DispatchError>:
		From<Result<<T::MultiCurrency as fungibles::Inspect<T::AccountId>>::Balance, DispatchError>>,
{
	fn mint_into(
		asset: Self::AssetId,
		who: &T::AccountId,
		amount: Self::Balance,
	) -> Result<Self::Balance, DispatchError> {
		let is_bound_erc20 = asset != T::GetNativeCurrencyId::get() && T::BoundErc20::contract_address(asset).is_some();
		let result = if asset == T::GetNativeCurrencyId::get() {
			<T::NativeCurrency as fungible::Mutate<T::AccountId>>::mint_into(who, amount.into()).into()
		} else {
			match T::BoundErc20::contract_address(asset) {
				Some(contract) => with_transaction_result(|| {
					let old_balance = Self::balance(asset, who);
					T::Erc20Currency::deposit(contract, who, amount)?;
					let new_balance = Self::balance(asset, who);
					let minted = new_balance
						.checked_sub(&old_balance)
						.ok_or(crate::Error::<T>::DepositFailed)?;
					T::BoundErc20DepositHandler::on_deposit(asset, who, amount)?;
					<T::EgressHandler as AssetWithdrawHandler<
						T::AccountId,
						CurrencyIdOf<T>,
						BalanceOf<T>,
					>>::OnDeposit::handle(&(asset, amount, Some(who.clone())))?;
					Ok(minted)
				}),
				None => {
					<T::MultiCurrency as fungibles::Mutate<T::AccountId>>::mint_into(asset.into(), who, amount.into())
						.into()
				}
			}
		};

		if result.is_ok() && !is_bound_erc20 {
			<T::EgressHandler as AssetWithdrawHandler<T::AccountId, CurrencyIdOf<T>, BalanceOf<T>>>::OnDeposit::handle(
				&(asset, amount, Some(who.clone())),
			)?;
		}

		result
	}

	fn burn_from(
		asset: Self::AssetId,
		who: &T::AccountId,
		amount: Self::Balance,
		preservation: Preservation,
		precision: Precision,
		force: Fortitude,
	) -> Result<Self::Balance, DispatchError> {
		let result = if asset == T::GetNativeCurrencyId::get() {
			<T::NativeCurrency as fungible::Mutate<T::AccountId>>::burn_from(
				who,
				amount.into(),
				preservation,
				precision,
				force,
			)
			.into()
		} else {
			match T::BoundErc20::contract_address(asset) {
				Some(contract) => {
					let old_balance = Self::balance(asset, who);
					T::Erc20Currency::withdraw(contract, who, amount, ExistenceRequirement::AllowDeath)?;
					let new_balance = Self::balance(asset, who);
					let burnt = old_balance
						.checked_sub(&new_balance)
						.ok_or(crate::Error::<T>::BalanceTooLow)?;

					Ok(burnt)
				}
				None => <T::MultiCurrency as fungibles::Mutate<T::AccountId>>::burn_from(
					asset.into(),
					who,
					amount.into(),
					preservation,
					precision,
					force,
				)
				.into(),
			}
		};

		if result.is_ok() {
			<T::EgressHandler as AssetWithdrawHandler<T::AccountId, CurrencyIdOf<T>, BalanceOf<T>>>::OnWithdraw::handle(
				&(asset, amount)
			)?;
		}

		result
	}

	fn transfer(
		asset: Self::AssetId,
		source: &T::AccountId,
		dest: &T::AccountId,
		amount: Self::Balance,
		preservation: Preservation,
	) -> Result<Self::Balance, DispatchError> {
		#[cfg(any(feature = "try-runtime", test))]
		let (initial_source_balance, initial_dest_balance) = {
			(
				<Self as fungibles::Inspect<T::AccountId>>::total_balance(asset, source),
				<Self as fungibles::Inspect<T::AccountId>>::total_balance(asset, dest),
			)
		};

		let result = if asset == T::GetNativeCurrencyId::get() {
			<T::NativeCurrency as fungible::Mutate<T::AccountId>>::transfer(source, dest, amount.into(), preservation)
				.into()
		} else {
			match T::BoundErc20::contract_address(asset) {
				Some(contract) => {
					T::Erc20Currency::transfer(contract, source, dest, amount, ExistenceRequirement::AllowDeath)
						.map(|_| amount)
				}
				None => <T::MultiCurrency as fungibles::Mutate<T::AccountId>>::transfer(
					asset.into(),
					source,
					dest,
					amount.into(),
					preservation,
				)
				.into(),
			}
		};

		if result.is_ok() {
			<T::EgressHandler as AssetWithdrawHandler<T::AccountId, CurrencyIdOf<T>, BalanceOf<T>>>::OnTransfer::on_transfer(
				asset, source, dest, amount
			)?;

			#[cfg(any(feature = "try-runtime", test))]
			{
				let (final_source_balance, final_dest_balance) = {
					(
						<Self as fungibles::Inspect<T::AccountId>>::total_balance(asset, source),
						<Self as fungibles::Inspect<T::AccountId>>::total_balance(asset, dest),
					)
				};
				debug_assert!(
					final_source_balance == initial_source_balance - amount || final_source_balance.is_zero(),
					"Transfer - source sent incorrect amount"
				);
				debug_assert_eq!(
					initial_dest_balance + amount,
					final_dest_balance,
					"Transfer - dest received incorrect amount"
				);
			}
		}

		result
	}
}
