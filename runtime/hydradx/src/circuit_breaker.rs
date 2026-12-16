use super::*;
use crate::types::TenMinutesOraclePrice;
use hydradx_traits::circuit_breaker::{AssetWithdrawHandler, WithdrawFuseControl};
use hydradx_traits::price::PriceProvider;
use pallet_asset_registry::AssetType;
use pallet_circuit_breaker::types::EgressOperationKind;
use pallet_circuit_breaker::GlobalAssetCategory;
use primitives::Balance;
use sp_runtime::helpers_128bit::multiply_by_rational_with_rounding;
use sp_runtime::{DispatchResult, FixedPointNumber, FixedU128, Rounding};
use sp_std::marker::PhantomData;

pub struct WithdrawLimitHandler;
impl AssetWithdrawHandler<AccountId, AssetId, Balance> for WithdrawLimitHandler {
	type OnWithdraw = OnWithdrawHook;
	type OnDeposit = OnDepositHook;
	type OnTransfer = OnTransferHook;
}

pub struct WithdrawCircuitBreaker;
impl WithdrawCircuitBreaker {
	fn convert_to_hdx(asset_id: AssetId, amount: Balance) -> Result<Balance, DispatchError> {
		let ref_currency = NativeAssetId::get();
		if asset_id == ref_currency {
			return Ok(amount);
		}

		MultiTransactionPayment::currency_price(asset_id)
			.and_then(|price| {
				multiply_by_rational_with_rounding(amount, FixedU128::DIV, price.into_inner(), Rounding::Up)
			})
			.or_else(|| {
				// Assets outside `AcceptedCurrencies` are valued over their on-chain route, so an asset
				// with no route and no oracle data has no valuation and the operation is rejected.
				let price = TenMinutesOraclePrice::get_price(ref_currency, asset_id)?;
				multiply_by_rational_with_rounding(amount, price.n, price.d, Rounding::Up)
			})
			.ok_or_else(|| pallet_circuit_breaker::Error::<Runtime>::FailedToConvertAsset.into())
	}

	pub fn global_asset_category(asset_id: AssetId) -> Option<GlobalAssetCategory> {
		if let Some(overridden) = CircuitBreaker::global_asset_overrides(asset_id) {
			return Some(overridden);
		}

		let asset_details = AssetRegistry::assets(asset_id)?;
		match asset_details.asset_type {
			AssetType::External | AssetType::Erc20 => Some(GlobalAssetCategory::External),
			AssetType::Token | AssetType::XYK | AssetType::StableSwap | AssetType::Bond => None,
		}
	}

	pub fn should_account_withdraw_operation(
		asset_id: AssetId,
		op_kind: EgressOperationKind,
		maybe_dest: Option<&AccountId>,
	) -> bool {
		if CircuitBreaker::ignore_withdraw_limit() || Self::global_asset_category(asset_id).is_none() {
			return false;
		}

		match op_kind {
			EgressOperationKind::Withdraw => true,
			EgressOperationKind::Transfer => maybe_dest.and_then(CircuitBreaker::is_account_egress).is_some(),
		}
	}

	pub fn should_account_deposit_operation(asset_id: AssetId, maybe_source: Option<AccountId>) -> bool {
		let is_source_egress = maybe_source.and_then(CircuitBreaker::is_account_egress).is_some();

		match Self::global_asset_category(asset_id) {
			Some(GlobalAssetCategory::External) => true,
			Some(GlobalAssetCategory::Local) if is_source_egress => true,
			_ => false,
		}
	}

	pub fn is_lockdown_active() -> bool {
		let now = pallet_circuit_breaker::Pallet::<Runtime>::timestamp_now();
		pallet_circuit_breaker::Pallet::<Runtime>::is_lockdown_at(now)
	}

	pub fn ensure_inbound_xcm_withdraw_can_proceed(asset_id: AssetId, amount: Balance) -> DispatchResult {
		if !pallet_circuit_breaker::XcmEgressBuffer::<Runtime>::exists()
			|| !Self::should_account_withdraw_operation(asset_id, EgressOperationKind::Withdraw, None)
		{
			return Ok(());
		}

		let amount_ref_currency = Self::convert_to_hdx(asset_id, amount)?;
		let buffered_withdraw = pallet_circuit_breaker::XcmEgressBuffer::<Runtime>::get()
			.map(|buffer| buffer.0)
			.unwrap_or_default();

		pallet_circuit_breaker::Pallet::<Runtime>::ensure_xcm_withdraw_can_proceed(
			amount_ref_currency,
			buffered_withdraw,
		)
	}

	/// Inside an XCM message, gate `amount_ref_currency` against `current + buffered` and buffer it.
	/// Returns `false` when no message is being processed.
	fn try_buffer_xcm_egress(amount_ref_currency: Balance) -> Result<bool, DispatchError> {
		let Some(mut buffer) = pallet_circuit_breaker::XcmEgressBuffer::<Runtime>::get() else {
			return Ok(false);
		};

		// Settlement runs after the message, when the funds have already left; the window must be
		// enforced here, before they move.
		pallet_circuit_breaker::Pallet::<Runtime>::ensure_xcm_withdraw_can_proceed(amount_ref_currency, buffer.0)?;

		buffer.0 = buffer.0.saturating_add(amount_ref_currency);
		pallet_circuit_breaker::XcmEgressBuffer::<Runtime>::put(buffer);
		Ok(true)
	}
}

pub struct OnWithdrawHook;
impl orml_traits::Handler<(AssetId, Balance)> for OnWithdrawHook {
	fn handle(t: &(AssetId, Balance)) -> DispatchResult {
		// `who` is not used: in XCM path all withdrawals go to buffer regardless of origin;
		// in non-XCM path Withdraw is always accounted for both Local and External assets regardless of who.
		let (asset_id, amount) = t;

		if !WithdrawCircuitBreaker::should_account_withdraw_operation(*asset_id, EgressOperationKind::Withdraw, None) {
			return Ok(());
		}

		let amount_ref_currency = WithdrawCircuitBreaker::convert_to_hdx(*asset_id, *amount)?;

		if WithdrawCircuitBreaker::try_buffer_xcm_egress(amount_ref_currency)? {
			return Ok(());
		}

		pallet_circuit_breaker::Pallet::<Runtime>::note_egress(amount_ref_currency)
	}
}

pub struct OnTransferHook;
impl orml_traits::currency::OnTransfer<AccountId, AssetId, Balance> for OnTransferHook {
	fn on_transfer(asset_id: AssetId, from: &AccountId, to: &AccountId, amount: Balance) -> DispatchResult {
		let is_from_egress = CircuitBreaker::is_account_egress(from).is_some();
		let is_to_egress = CircuitBreaker::is_account_egress(to).is_some();

		if is_from_egress && is_to_egress {
			return Ok(());
		}

		let try_convert = || WithdrawCircuitBreaker::convert_to_hdx(asset_id, amount);

		if WithdrawCircuitBreaker::should_account_withdraw_operation(asset_id, EgressOperationKind::Transfer, Some(to))
		{
			let amount_ref_currency = try_convert()?;
			if !WithdrawCircuitBreaker::try_buffer_xcm_egress(amount_ref_currency)? {
				pallet_circuit_breaker::Pallet::<Runtime>::note_egress(amount_ref_currency)?;
			}
		}

		// Ingress: transfer FROM an egress account, only for Local assets
		// (tokens returning from outside; External transfers between local
		// accounts are never ingress — no tokens arrived from another chain)
		if is_from_egress
			&& matches!(
				WithdrawCircuitBreaker::global_asset_category(asset_id),
				Some(GlobalAssetCategory::Local)
			) {
			if let Ok(amount_ref_currency) = try_convert() {
				CircuitBreaker::note_deposit(amount_ref_currency);
			}
		}
		Ok(())
	}
}

pub struct OnDepositHook;
impl orml_traits::Handler<(AssetId, Balance, Option<AccountId>)> for OnDepositHook {
	fn handle(t: &(AssetId, Balance, Option<AccountId>)) -> DispatchResult {
		let (asset_id, amount, maybe_dest) = t;

		let buffer_active = pallet_circuit_breaker::XcmEgressBuffer::<Runtime>::exists();

		// During XCM execution (buffer active), only check that the asset participates
		// in accounting. All deposits of participating assets must be buffered so that
		// the net egress is computed correctly (e.g. fee-escrow refunds cancel out the
		// initial WithdrawAsset).
		// Outside XCM, use the stricter should_account_deposit_operation check which,
		// for Local assets, requires the source to be an egress account.
		if buffer_active {
			if WithdrawCircuitBreaker::global_asset_category(*asset_id).is_none() {
				return Ok(());
			}
		} else if !WithdrawCircuitBreaker::should_account_deposit_operation(*asset_id, maybe_dest.clone()) {
			return Ok(());
		}

		let Ok(amount_ref_currency) = WithdrawCircuitBreaker::convert_to_hdx(*asset_id, *amount) else {
			return Ok(());
		};

		if let Some(mut buffer) = pallet_circuit_breaker::XcmEgressBuffer::<Runtime>::get() {
			// If depositing to an egress account, skip (real egress, do not compensate)
			let is_egress = maybe_dest
				.as_ref()
				.and_then(CircuitBreaker::is_account_egress)
				.is_some();

			if !is_egress {
				buffer.1 = buffer.1.saturating_add(amount_ref_currency);
				pallet_circuit_breaker::XcmEgressBuffer::<Runtime>::put(buffer);
			}
			return Ok(());
		}

		CircuitBreaker::note_deposit(amount_ref_currency);
		Ok(())
	}
}

pub struct IgnoreWithdrawFuse<T>(PhantomData<T>);
impl<T: pallet_circuit_breaker::Config> WithdrawFuseControl for IgnoreWithdrawFuse<T> {
	fn set_withdraw_fuse_active(value: bool) {
		pallet_circuit_breaker::IgnoreWithdrawLimit::<T>::set(!value);
	}
}
