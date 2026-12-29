use crate::Config;
use frame_support::traits::Get;
use frame_support::weights::Weight;
use orml_traits::{GetByKey, Handler, Happened};
use sp_runtime::traits::Bounded;
use sp_std::marker::PhantomData;

pub trait AssetDepositLimiter<AccountId, AssetId, Balance> {
	type DepositLimit: GetByKey<AssetId, Option<Balance>>;
	type Period: Get<u128>;
	type Issuance: GetByKey<AssetId, Balance>;
	type OnLimitReached: Happened<AssetId>;
	type OnLockdownDeposit: Handler<(AssetId, AccountId, Balance)>;
	type OnDepositRelease: Handler<(AssetId, AccountId)>;

	/// Minimum receipt for this excess. The caller caps it at the incoming deposit.
	fn required_receipt_amount(_asset_id: AssetId, _who: &AccountId, excess: Balance) -> Balance {
		excess
	}

	/// Release bookkeeping the `release_deposit` benchmark does not cover for this asset.
	fn release_bookkeeping_weight(_asset_id: AssetId) -> Weight {
		Weight::zero()
	}

	/// Upper bound for the contract calls made when releasing this asset.
	fn max_release_call_weight(_asset_id: AssetId) -> Weight {
		Weight::zero()
	}
}

pub struct NoDepositLimit<T>(PhantomData<T>);

impl<T: Config> AssetDepositLimiter<T::AccountId, T::AssetId, T::Balance> for NoDepositLimit<T> {
	type DepositLimit = NoIssuanceIncreaseLimit<T>;
	type Period = ();
	type Issuance = NoIssuance<T>;
	type OnLimitReached = ();
	type OnLockdownDeposit = ();
	type OnDepositRelease = ();
}

pub struct NoIssuanceIncreaseLimit<T>(PhantomData<T>);

impl<T: Config> GetByKey<T::AssetId, Option<T::Balance>> for NoIssuanceIncreaseLimit<T> {
	fn get(_: &T::AssetId) -> Option<T::Balance> {
		Some(T::Balance::max_value())
	}
}

pub struct NoIssuance<T>(PhantomData<T>);
impl<T: Config> GetByKey<T::AssetId, T::Balance> for NoIssuance<T> {
	fn get(_: &T::AssetId) -> T::Balance {
		T::Balance::default()
	}
}
