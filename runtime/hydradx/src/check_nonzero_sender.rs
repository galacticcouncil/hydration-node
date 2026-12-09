use codec::{Decode, DecodeWithMemTracking, Encode};
use core::marker::PhantomData;
use frame_support::weights::Weight;
use frame_system::CheckNonZeroSender as SubstrateCheckNonZeroSender;
use scale_info::TypeInfo;
use sp_runtime::{
	traits::{AsSystemOriginSigner, DispatchInfoOf, Implication, TransactionExtension, ValidateResult},
	transaction_validity::{InvalidTransaction, TransactionSource, TransactionValidityError},
};

const SMALL_ORDER_ED25519_ENCODINGS: [[u8; 32]; 7] = [
	[0x00; 32],
	[
		0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
		0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
	],
	[
		0x26, 0xe8, 0x95, 0x8f, 0xc2, 0xb2, 0x27, 0xb0, 0x45, 0xc3, 0xf4, 0x89, 0xf2, 0xef, 0x98, 0xf0, 0xd5, 0xdf,
		0xac, 0x05, 0xd3, 0xc6, 0x33, 0x39, 0xb1, 0x38, 0x02, 0x88, 0x6d, 0x53, 0xfc, 0x05,
	],
	[
		0xc7, 0x17, 0x6a, 0x70, 0x3d, 0x4d, 0xd8, 0x4f, 0xba, 0x3c, 0x0b, 0x76, 0x0d, 0x10, 0x67, 0x0f, 0x2a, 0x20,
		0x53, 0xfa, 0x2c, 0x39, 0xcc, 0xc6, 0x4e, 0xc7, 0xfd, 0x77, 0x92, 0xac, 0x03, 0x7a,
	],
	[
		0xec, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
		0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f,
	],
	[
		0xed, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
		0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f,
	],
	[
		0xee, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
		0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f,
	],
];

fn is_small_order_ed25519_encoding(bytes: &[u8]) -> bool {
	let Some((last, prefix)) = bytes.split_last() else {
		return false;
	};
	if prefix.len() != 31 {
		return false;
	}

	SMALL_ORDER_ED25519_ENCODINGS.iter().any(|banned| {
		let (banned_last, banned_prefix) = banned.split_last().expect("encoding has 32 bytes; qed");
		banned_prefix == prefix && *banned_last == (last & 0x7f)
	})
}

#[derive(Encode, Decode, DecodeWithMemTracking, Clone, Eq, PartialEq, TypeInfo)]
#[scale_info(skip_type_params(T))]
pub struct CheckNonZeroSender<T>(PhantomData<T>);

impl<T> CheckNonZeroSender<T> {
	pub fn new() -> Self {
		Self(PhantomData)
	}
}

impl<T> Default for CheckNonZeroSender<T> {
	fn default() -> Self {
		Self::new()
	}
}

impl<T> core::fmt::Debug for CheckNonZeroSender<T> {
	#[cfg(feature = "std")]
	fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
		write!(f, "CheckNonZeroSender")
	}

	#[cfg(not(feature = "std"))]
	fn fmt(&self, _: &mut core::fmt::Formatter) -> core::fmt::Result {
		Ok(())
	}
}

impl<T> TransactionExtension<<T as frame_system::Config>::RuntimeCall> for CheckNonZeroSender<T>
where
	T: frame_system::Config + Send + Sync,
	<T as frame_system::Config>::RuntimeOrigin: AsSystemOriginSigner<T::AccountId> + Clone,
{
	const IDENTIFIER: &'static str = "CheckNonZeroSender";
	type Implicit =
		<SubstrateCheckNonZeroSender<T> as TransactionExtension<<T as frame_system::Config>::RuntimeCall>>::Implicit;
	type Val = <SubstrateCheckNonZeroSender<T> as TransactionExtension<<T as frame_system::Config>::RuntimeCall>>::Val;
	type Pre = <SubstrateCheckNonZeroSender<T> as TransactionExtension<<T as frame_system::Config>::RuntimeCall>>::Pre;

	fn implicit(&self) -> Result<Self::Implicit, TransactionValidityError> {
		SubstrateCheckNonZeroSender::<T>::new().implicit()
	}

	fn weight(&self, call: &<T as frame_system::Config>::RuntimeCall) -> Weight {
		SubstrateCheckNonZeroSender::<T>::new().weight(call)
	}

	fn validate(
		&self,
		origin: <T as frame_system::Config>::RuntimeOrigin,
		call: &<T as frame_system::Config>::RuntimeCall,
		info: &DispatchInfoOf<<T as frame_system::Config>::RuntimeCall>,
		len: usize,
		self_implicit: Self::Implicit,
		inherited_implication: &impl Implication,
		source: TransactionSource,
	) -> ValidateResult<Self::Val, <T as frame_system::Config>::RuntimeCall> {
		if let Some(who) = origin.as_system_origin_signer() {
			if who.using_encoded(is_small_order_ed25519_encoding) {
				return Err(InvalidTransaction::BadSigner.into());
			}
		}

		SubstrateCheckNonZeroSender::<T>::new().validate(
			origin,
			call,
			info,
			len,
			self_implicit,
			inherited_implication,
			source,
		)
	}

	fn prepare(
		self,
		val: Self::Val,
		origin: &<T as frame_system::Config>::RuntimeOrigin,
		call: &<T as frame_system::Config>::RuntimeCall,
		info: &DispatchInfoOf<<T as frame_system::Config>::RuntimeCall>,
		len: usize,
	) -> Result<Self::Pre, TransactionValidityError> {
		SubstrateCheckNonZeroSender::<T>::new().prepare(val, origin, call, info, len)
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{AccountId, Runtime, RuntimeCall, RuntimeOrigin};
	use frame_support::dispatch::DispatchInfo;
	use sp_runtime::{
		traits::DispatchTransaction,
		transaction_validity::{InvalidTransaction, TransactionSource, TransactionValidityError},
	};

	fn validate(signer: [u8; 32]) -> Result<(), TransactionValidityError> {
		let call = RuntimeCall::System(frame_system::Call::remark { remark: vec![] });

		CheckNonZeroSender::<Runtime>::new()
			.validate_only(
				RuntimeOrigin::signed(AccountId::new(signer)),
				&call,
				&DispatchInfo::default(),
				0,
				TransactionSource::External,
				0,
			)
			.map(|_| ())
	}

	#[test]
	fn check_non_zero_sender_should_reject_signer_when_ed25519_encoding_has_small_order() {
		let mut signer = [0u8; 32];
		signer[31] = 0x80;

		assert_eq!(
			validate(signer),
			Err(TransactionValidityError::Invalid(InvalidTransaction::BadSigner))
		);
	}

	#[test]
	fn check_non_zero_sender_should_accept_signer_when_account_id_is_ordinary() {
		assert!(validate([1u8; 32]).is_ok());
	}

	#[test]
	fn check_non_zero_sender_should_preserve_substrate_wire_format_and_identifier() {
		let custom = CheckNonZeroSender::<Runtime>::new();
		let substrate = SubstrateCheckNonZeroSender::<Runtime>::new();

		assert_eq!(custom.encode(), substrate.encode());
		assert_eq!(
			<CheckNonZeroSender<Runtime> as TransactionExtension<RuntimeCall>>::IDENTIFIER,
			<SubstrateCheckNonZeroSender<Runtime> as TransactionExtension<RuntimeCall>>::IDENTIFIER,
		);
	}

	#[test]
	fn small_order_check_should_reject_every_known_encoding_and_sign_bit_twin() {
		for encoding in SMALL_ORDER_ED25519_ENCODINGS {
			assert!(is_small_order_ed25519_encoding(&encoding));

			let mut twin = encoding;
			twin[31] |= 0x80;
			assert!(is_small_order_ed25519_encoding(&twin));
		}
	}

	#[test]
	fn small_order_check_should_ignore_input_when_length_is_not_32_bytes() {
		assert!(!is_small_order_ed25519_encoding(&[0u8; 31]));
		assert!(!is_small_order_ed25519_encoding(&[0u8; 33]));
	}
}
