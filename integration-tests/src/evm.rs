#![cfg(test)]

use crate::utils::executive::assert_executive_apply_signed_extrinsic;
use crate::{assert_balance, assert_reserved_balance, polkadot_test_net::*};

use fp_evm::{Context, Transfer};
use fp_rpc::runtime_decl_for_ethereum_runtime_rpc_api::EthereumRuntimeRPCApi;
use frame_support::dispatch::DispatchInfo;
use frame_support::storage::with_transaction;
use frame_support::traits::fungible::Mutate;
use frame_support::weights::Weight;
use hydradx_runtime::evm::precompiles::CALLPERMIT;

use crate::utils::accounts::alith_evm_account;
use crate::utils::accounts::alith_evm_address;
use crate::utils::accounts::alith_secret_key;
use crate::utils::accounts::alith_truncated_account;
use crate::utils::accounts::MockAccount;
use frame_support::{assert_ok, dispatch::GetDispatchInfo, sp_runtime::codec::Encode, traits::Contains};
use frame_system::RawOrigin;
use hex_literal::hex;
use hydradx_runtime::evm::Erc20Currency;
use hydradx_runtime::MultiTransactionPayment;
use hydradx_runtime::Runtime;
use hydradx_traits::evm::CallContext;
use hydradx_traits::evm::ERC20;

use libsecp256k1::sign;
use libsecp256k1::Message;

use libsecp256k1::SecretKey;
use sp_core::bounded_vec::BoundedVec;

use hydradx_runtime::evm::precompiles::DISPATCH_ADDR;
use hydradx_runtime::evm::ExtendedAddressMapping;
use hydradx_runtime::evm::Function;
use hydradx_runtime::XYK;
use hydradx_runtime::{
	evm::precompiles::{
		handle::EvmDataWriter, multicurrency::MultiCurrencyPrecompile, Address, Bytes, HydraDXPrecompiles,
	},
	AssetRegistry, Balances, CallFilter, Currencies, EVMAccounts, Omnipool, RuntimeCall, RuntimeOrigin, System, Tokens,
	TransactionPause, EVM,
};
use hydradx_traits::router::{PoolType, Trade};
use hydradx_traits::AssetKind;
use hydradx_traits::Create;
use orml_traits::MultiCurrency;
use pallet_evm::*;
use pallet_evm_accounts::EvmNonceProvider;
use pallet_transaction_multi_payment::EVMPermit;
use pretty_assertions::assert_eq;
use primitives::EvmAddress;
use primitives::{AssetId, Balance};
use sp_core::{blake2_256, Get, Pair, H160, H256, U256};
use sp_runtime::traits::IdentifyAccount;
use sp_runtime::TransactionOutcome;
use sp_runtime::{
	traits::{DispatchTransaction, TransactionExtension},
	DispatchError, FixedU128, Permill,
};
use std::{borrow::Cow, cmp::Ordering};
use xcm_emulator::TestExt;

pub const TREASURY_ACCOUNT_INIT_BALANCE: Balance = 1000 * UNITS;

mod account_conversion {
	use super::*;
	use crate::erc20::{bind_erc20, deploy_token_contract, deployer};
	use fp_evm::ExitSucceed;
	use frame_support::{assert_noop, assert_ok};
	use hydradx_runtime::evm::Erc20Currency;
	use hydradx_runtime::Runtime;
	use hydradx_traits::evm::CallContext;
	use pretty_assertions::assert_eq;
	use sp_core::Pair;
	use sp_runtime::traits::{Dispatchable, IdentifyAccount};

	#[test]
	fn binding_should_fail_when_signed_evm_call_has_used_twin_with_zero_nonce() {
		use codec::Encode;
		TestNet::reset();
		Hydra::execute_with(|| {
			let pair = sp_core::sr25519::Pair::from_seed(&[81u8; 32]);
			let who: AccountId = sp_runtime::MultiSigner::from(pair.public()).into_account();
			let address = EVMAccounts::evm_address(&who);
			let twin = EVMAccounts::truncated_account_id(address);
			assert_ok!(Currencies::update_balance(
				RuntimeOrigin::root(),
				who.clone(),
				HDX,
				(1_000 * UNITS) as i128,
			));
			assert_ok!(Currencies::update_balance(
				RuntimeOrigin::root(),
				twin.clone(),
				WETH,
				(100 * UNITS) as i128,
			));
			let send = |call: RuntimeCall| {
				let extra = crate::utils::executive::signed_extra(System::account_nonce(&who), 0);
				let payload = sp_runtime::generic::SignedPayload::new(call.clone(), extra.clone()).unwrap();
				let signature = payload.using_encoded(|data| pair.sign(data));
				let extrinsic =
					hydradx_runtime::HydraUncheckedExtrinsic::new_signed(call, who.clone(), signature.into(), extra);
				hydradx_runtime::Executive::apply_extrinsic(extrinsic).unwrap()
			};
			let remark = RuntimeCall::System(frame_system::Call::remark_with_event { remark: vec![1] });
			assert_ok!(send(RuntimeCall::EVM(pallet_evm::Call::call {
				source: address,
				target: DISPATCH_ADDR,
				input: remark.encode(),
				value: U256::zero(),
				gas_limit: 1_000_000,
				max_fee_per_gas: gas_price(),
				max_priority_fee_per_gas: None,
				nonce: None,
				access_list: vec![],
				authorization_list: vec![],
			})));
			assert!(System::events().iter().any(|record| matches!(
				record.event,
				hydradx_runtime::RuntimeEvent::EVM(pallet_evm::Event::Executed { .. })
			)));
			assert!(pallet_evm_accounts::MarkedEvmAccounts::<Runtime>::contains_key(&twin));
			assert_eq!(hydradx_runtime::evm::EvmNonceProvider::get_nonce(address), U256::zero());
			let twin_before = System::account(&twin);
			assert_eq!(
				send(RuntimeCall::EVMAccounts(pallet_evm_accounts::Call::bind_evm_address {})),
				Err(pallet_evm_accounts::Error::<Runtime>::TruncatedAccountAlreadyUsed.into())
			);
			assert_eq!(EVMAccounts::account_id(address), twin);
			assert_eq!(EVMAccounts::bound_account_id(address), None);
			assert_eq!(System::account(&twin), twin_before);
		});
	}

	#[test]
	fn eth_address_should_convert_to_truncated_address_when_not_bound() {
		TestNet::reset();

		Hydra::execute_with(|| {
			let evm_address = EVMAccounts::evm_address(&Into::<AccountId>::into(ALICE));
			// truncated address
			let substrate_address: AccountId = EVMAccounts::truncated_account_id(evm_address);

			assert_eq!(ExtendedAddressMapping::into_account_id(evm_address), substrate_address);

			assert_eq!(EVMAccounts::account_id(evm_address), substrate_address);
			assert_eq!(EVMAccounts::bound_account_id(evm_address), None);
		});
	}

	#[test]
	fn eth_address_should_convert_to_full_address_when_bound() {
		TestNet::reset();

		Hydra::execute_with(|| {
			let substrate_address: AccountId = Into::<AccountId>::into(ALICE);
			let evm_address = EVMAccounts::evm_address(&substrate_address);

			assert_ok!(EVMAccounts::bind_evm_address(RuntimeOrigin::signed(
				substrate_address.clone()
			)));

			assert_eq!(ExtendedAddressMapping::into_account_id(evm_address), substrate_address);

			assert_eq!(EVMAccounts::account_id(evm_address), substrate_address);
			assert_eq!(EVMAccounts::bound_account_id(evm_address), Some(substrate_address));
		});
	}

	#[test]
	fn bind_address_should_fail_when_already_bound() {
		TestNet::reset();

		Hydra::execute_with(|| {
			assert_ok!(EVMAccounts::bind_evm_address(RuntimeOrigin::signed(ALICE.into())),);

			assert_noop!(
				EVMAccounts::bind_evm_address(RuntimeOrigin::signed(ALICE.into())),
				pallet_evm_accounts::Error::<Runtime>::AddressAlreadyBound,
			);
		});
	}

	#[test]
	fn bind_address_should_fail_when_nonce_is_not_zero() {
		TestNet::reset();

		Hydra::execute_with(|| {
			// Arrange
			let evm_address = EVMAccounts::evm_address(&Into::<AccountId>::into(ALICE));
			let truncated_address = EVMAccounts::truncated_account_id(evm_address);

			assert_ok!(Currencies::update_balance(
				RuntimeOrigin::root(),
				truncated_address,
				WETH,
				100 * UNITS as i128,
			));

			let data =
				hex!["4d0045544800d1820d45118d78d091e685490c674d7596e62d1f0000000000000000140000000f0000c16ff28623"]
					.to_vec();

			// Act
			assert_ok!(EVM::call(
				evm_signed_origin(evm_address),
				evm_address,
				DISPATCH_ADDR,
				data,
				U256::from(0),
				1000000,
				gas_price(),
				None,
				Some(U256::zero()),
				[].into(),
				vec![],
			));

			// Assert
			assert!(hydradx_runtime::evm::EvmNonceProvider::get_nonce(evm_address) != U256::zero());

			assert_noop!(
				EVMAccounts::bind_evm_address(RuntimeOrigin::signed(ALICE.into())),
				pallet_evm_accounts::Error::<Runtime>::TruncatedAccountAlreadyUsed,
			);
		});
	}

	#[test]
	fn truncated_address_should_be_used_in_evm_precompile_when_not_bound() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			let evm_address = EVMAccounts::evm_address(&Into::<AccountId>::into(ALICE));
			let truncated_address = EVMAccounts::truncated_account_id(evm_address);

			assert_ok!(Currencies::update_balance(
				RuntimeOrigin::root(),
				truncated_address,
				HDX,
				100 * UNITS as i128,
			));

			let data = EvmDataWriter::new_with_selector(Function::BalanceOf)
				.write(Address::from(evm_address))
				.build();

			let mut handle = MockHandle {
				input: data,
				context: Context {
					address: evm_address,
					caller: evm_address,
					apparent_value: U256::from(0),
				},
				code_address: native_asset_ethereum_address(),
				is_static: true,
			};

			//Act
			let result = MultiCurrencyPrecompile::<Runtime>::execute(&mut handle);

			//Assert

			// 100 * UNITS, balance of truncated_address
			let expected_output = hex! {"
				00000000000000000000000000000000 000000000000000000005AF3107A4000
			"};

			assert_eq!(
				result,
				Ok(PrecompileOutput {
					exit_status: ExitSucceed::Returned,
					output: expected_output.to_vec()
				})
			);
		});
	}

	#[test]
	fn full_address_should_be_used_in_evm_precompile_when_bound() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			let evm_address = EVMAccounts::evm_address(&Into::<AccountId>::into(ALICE));

			let data = EvmDataWriter::new_with_selector(Function::BalanceOf)
				.write(Address::from(evm_address))
				.build();

			let mut handle = MockHandle {
				input: data,
				context: Context {
					address: evm_address,
					caller: evm_address,
					apparent_value: U256::from(0),
				},
				code_address: native_asset_ethereum_address(),
				is_static: true,
			};

			//Act
			assert_ok!(EVMAccounts::bind_evm_address(RuntimeOrigin::signed(ALICE.into())),);

			let result = MultiCurrencyPrecompile::<Runtime>::execute(&mut handle);

			//Assert

			// 1000 * UNITS, balance of ALICE
			let expected_output = hex! {"
				00000000000000000000000000000000 000000000000000000038D7EA4C68000
			"};
			assert_eq!(
				result,
				Ok(PrecompileOutput {
					exit_status: ExitSucceed::Returned,
					output: expected_output.to_vec()
				})
			);
		});
	}

	#[test]
	fn bind_evm_address_tx_cost_should_be_increased_by_fee_multiplier() {
		// the fee multiplier is in the pallet evm accounts config and the desired fee is 10 HDX
		use pallet_transaction_payment::{Multiplier, NextFeeMultiplier};
		use primitives::constants::currency::UNITS;
		use sp_runtime::FixedPointNumber;

		TestNet::reset();

		Hydra::execute_with(|| {
			let call = pallet_evm_accounts::Call::<Runtime>::bind_evm_address {};
			let info = call.get_dispatch_info();
			// convert to outer call
			let call = RuntimeCall::EVMAccounts(call);
			let len = call.using_encoded(|e| e.len()) as u32;

			NextFeeMultiplier::<Runtime>::put(Multiplier::saturating_from_integer(1));
			let fee_raw = hydradx_runtime::TransactionPayment::compute_fee_details(len, &info, 0);
			let fee = fee_raw.final_fee();

			// assert that the fee is within some range
			assert!(fee > 2 * UNITS);
			assert!(fee < 4 * UNITS);
		});
	}

	#[test]
	fn evm_call_from_runtime_rpc_should_be_accepted_from_unbound_addresses() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			let data =
				hex!["4d0045544800d1820d45118d78d091e685490c674d7596e62d1f0000000000000000140000000f0000c16ff28623"]
					.to_vec();

			//Act & Assert
			assert_ok!(hydradx_runtime::Runtime::call(
				evm_address(), // from
				DISPATCH_ADDR, // to
				data,          // data
				U256::from(1000u64),
				U256::from(100000u64),
				None,
				None,
				None,
				false,
				None,
				None,
			));
		});
	}

	#[test]
	fn evm_transaction_with_low_weight_should_work_having_no_out_of_gas_error() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			Balances::set_balance(&evm_account(), 1000 * UNITS);

			let data =
				hex!["4f003679d1d8e31d312a55f7ca994773b6a4fc7a92f07d898ae86bad4f3cab303c49000000000b00a0724e1809"]
					.to_vec();

			//Act & Assert
			let res = hydradx_runtime::Runtime::call(
				evm_address(), // from
				DISPATCH_ADDR, // to
				data,          // data
				U256::from(0u64),
				U256::from(60000u64),
				None,
				None,
				None,
				false,
				None,
				None,
			);

			assert_eq!(
				res.clone().unwrap().exit_reason,
				ExitReason::Succeed(ExitSucceed::Stopped)
			);

			println!("{res:?}");
		});
	}

	#[test]
	fn evm_rpc_call_should_be_accepted_from_bound_addresses() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			let data =
				hex!["4d0045544800d1820d45118d78d091e685490c674d7596e62d1f0000000000000000140000000f0000c16ff28623"]
					.to_vec();

			assert_ok!(EVMAccounts::bind_evm_address(RuntimeOrigin::signed(ALICE.into())),);

			let evm_address = EVMAccounts::evm_address(&Into::<AccountId>::into(ALICE));

			//Act & Assert - both estimate=false and estimate=true should work from RPC
			assert_ok!(hydradx_runtime::Runtime::call(
				evm_address,   // from
				DISPATCH_ADDR, // to
				data.clone(),  // data
				U256::from(1000u64),
				U256::from(100000u64),
				None,
				None,
				None,
				false,
				None,
				None,
			));

			assert_ok!(hydradx_runtime::Runtime::call(
				evm_address,   // from
				DISPATCH_ADDR, // to
				data,          // data
				U256::from(1000u64),
				U256::from(100000u64),
				None,
				None,
				None,
				true,
				None,
				None,
			));
		});
	}

	#[test]
	fn on_chain_evm_transaction_should_be_rejected_from_bound_address() {
		use crate::utils::accounts::{alith_evm_account, alith_evm_address, alith_secret_key};
		use ethereum::{
			eip2930::TransactionSignature, EIP1559Transaction, EIP1559TransactionMessage, TransactionAction,
			TransactionV2,
		};
		use libsecp256k1::{sign, Message, SecretKey};
		use sp_runtime::transaction_validity::{InvalidTransaction, TransactionValidityError};

		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			let account = MockAccount::new(alith_evm_account());
			let evm_address = alith_evm_address();

			// fund the account
			assert_ok!(hydradx_runtime::Currencies::update_balance(
				hydradx_runtime::RuntimeOrigin::root(),
				account.address(),
				WETH,
				1_000_000_000_000_000_000i128,
			));

			// simulate binding by inserting directly into storage
			// (alith is a truncated account so bind_evm_address would fail)
			let account_bytes: [u8; 32] = *account.address().as_ref();
			let mut last_12: [u8; 12] = [0u8; 12];
			last_12.copy_from_slice(&account_bytes[20..32]);
			pallet_evm_accounts::AccountExtension::<Runtime>::insert(evm_address, last_12);

			// verify binding works
			assert!(EVMAccounts::bound_account_id(evm_address).is_some());

			// build a simple evm transaction
			let chain_id = <hydradx_runtime::Runtime as pallet_evm::Config>::ChainId::get();
			let nonce = U256::zero();
			let (base_gas_price, _) = hydradx_runtime::DynamicEvmFee::min_gas_price();
			let max_fee_per_gas = base_gas_price * 10;
			let max_priority_fee_per_gas = base_gas_price;
			let gas_limit: u64 = 100_000;

			let tx_msg = EIP1559TransactionMessage {
				chain_id,
				nonce,
				max_priority_fee_per_gas,
				max_fee_per_gas,
				gas_limit: gas_limit.into(),
				action: TransactionAction::Call(DISPATCH_ADDR),
				value: U256::zero(),
				input: hex!("0107081337").to_vec(),
				access_list: vec![],
			};

			let secret_key = SecretKey::parse(&alith_secret_key()).expect("valid secret key");
			let hash = tx_msg.hash();
			let mut hash_bytes = [0u8; 32];
			hash_bytes.copy_from_slice(&hash.0);
			let message = Message::parse(&hash_bytes);
			let (rs, v) = sign(&message, &secret_key);
			let odd_y_parity = v.serialize() != 0;
			let signature = TransactionSignature::new(odd_y_parity, H256::from(rs.r.b32()), H256::from(rs.s.b32()))
				.expect("valid signature");

			let signed_tx = EIP1559Transaction {
				chain_id,
				nonce,
				max_priority_fee_per_gas,
				max_fee_per_gas,
				gas_limit: gas_limit.into(),
				action: TransactionAction::Call(DISPATCH_ADDR),
				value: U256::zero(),
				input: hex!("0107081337").to_vec(),
				access_list: vec![],
				signature,
			};

			let transaction = TransactionV2::EIP1559(signed_tx);

			//Act
			let call = hydradx_runtime::RuntimeCall::Ethereum(pallet_ethereum::Call::transact {
				transaction: transaction.into(),
			});
			let ue = hydradx_runtime::HydraUncheckedExtrinsic::new_bare(call);
			let result = hydradx_runtime::Executive::apply_extrinsic(ue);

			//Assert - transaction should be rejected with BadSigner
			assert!(result.is_err());
			assert_eq!(
				result.unwrap_err(),
				TransactionValidityError::Invalid(InvalidTransaction::BadSigner),
			);
		});
	}

	#[test]
	fn on_chain_evm_transaction_should_work_from_unbound_address() {
		use crate::utils::accounts::{alith_evm_account, alith_secret_key};
		use ethereum::{
			eip2930::TransactionSignature, EIP1559Transaction, EIP1559TransactionMessage, TransactionAction,
			TransactionV2,
		};
		use libsecp256k1::{sign, Message, SecretKey};

		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			let account = MockAccount::new(alith_evm_account());

			// fund the account but do NOT bind
			assert_ok!(hydradx_runtime::Currencies::update_balance(
				hydradx_runtime::RuntimeOrigin::root(),
				account.address(),
				WETH,
				1_000_000_000_000_000_000i128,
			));

			init_omnipool_with_oracle_for_block_10();

			// build a simple evm transaction
			let chain_id = <hydradx_runtime::Runtime as pallet_evm::Config>::ChainId::get();
			let nonce = U256::zero();
			let (base_gas_price, _) = hydradx_runtime::DynamicEvmFee::min_gas_price();
			let max_fee_per_gas = base_gas_price * 10;
			let max_priority_fee_per_gas = base_gas_price;
			let gas_limit: u64 = 1_000_000;

			let tx_msg = EIP1559TransactionMessage {
				chain_id,
				nonce,
				max_priority_fee_per_gas,
				max_fee_per_gas,
				gas_limit: gas_limit.into(),
				action: TransactionAction::Call(DISPATCH_ADDR),
				value: U256::zero(),
				input: hex!("0107081337").to_vec(),
				access_list: vec![],
			};

			let secret_key = SecretKey::parse(&alith_secret_key()).expect("valid secret key");
			let hash = tx_msg.hash();
			let mut hash_bytes = [0u8; 32];
			hash_bytes.copy_from_slice(&hash.0);
			let message = Message::parse(&hash_bytes);
			let (rs, v) = sign(&message, &secret_key);
			let odd_y_parity = v.serialize() != 0;
			let signature = TransactionSignature::new(odd_y_parity, H256::from(rs.r.b32()), H256::from(rs.s.b32()))
				.expect("valid signature");

			let signed_tx = EIP1559Transaction {
				chain_id,
				nonce,
				max_priority_fee_per_gas,
				max_fee_per_gas,
				gas_limit: gas_limit.into(),
				action: TransactionAction::Call(DISPATCH_ADDR),
				value: U256::zero(),
				input: hex!("0107081337").to_vec(),
				access_list: vec![],
				signature,
			};

			let transaction = TransactionV2::EIP1559(signed_tx);

			//Act & Assert - unbound address should pass pre_dispatch
			crate::utils::executive::assert_executive_apply_unsigned_extrinsic(hydradx_runtime::RuntimeCall::Ethereum(
				pallet_ethereum::Call::transact {
					transaction: transaction.into(),
				},
			));
		});
	}

	#[test]
	fn claim_account_should_work_for_account_with_erc20_balance() {
		TestNet::reset();
		Hydra::execute_with(|| {
			// Arrange
			let pair = sp_core::sr25519::Pair::from_seed_slice([1; 64].as_slice()).unwrap();
			let account = frame_support::sp_runtime::MultiSigner::from(pair.public()).into_account();
			let evm_address = EVMAccounts::evm_address(&account);

			let contract = deploy_token_contract();
			let asset = bind_erc20(contract);

			assert_ok!(hydradx_runtime::MultiTransactionPayment::add_currency(
				RuntimeOrigin::root(),
				asset,
				FixedU128::from_rational(1, 10),
			));

			assert_ok!(<Erc20Currency<Runtime> as ERC20>::transfer(
				CallContext {
					contract,
					sender: deployer(),
					origin: deployer()
				},
				evm_address,
				1_000_000_000_000_000_000
			));

			std::assert_eq!(
				Erc20Currency::<Runtime>::balance_of(CallContext::new_view(contract), evm_address),
				1_000_000_000_000_000_000
			);

			assert!(!System::account_exists(&account));
			assert_eq!(System::account_nonce(&account), 0);
			assert_eq!(System::sufficients(&account), 0);

			let signature = pallet_evm_accounts::sign_message::<Runtime>(pair, &account, asset);

			// Act
			assert_ok!(EVMAccounts::claim_account(
				RuntimeOrigin::none(),
				account.clone(),
				asset,
				signature
			),);

			// Assert
			assert_eq!(
				hydradx_runtime::MultiTransactionPayment::account_currency(&account),
				asset
			);

			assert_eq!(System::account_nonce(&account), 0);
			assert_eq!(System::sufficients(&account), 1);

			let evm_address = EVMAccounts::evm_address(&account);

			std::assert_eq!(EVMAccounts::bound_account_id(evm_address), Some(account.clone()));

			std::assert_eq!(EVMAccounts::account_id(evm_address), account);
		});
	}

	#[test]
	fn claim_account_should_enable_submitting_substrate_transactions_from_claimed_account() {
		TestNet::reset();
		Hydra::execute_with(|| {
			// Arrange
			let pair = sp_core::sr25519::Pair::from_seed_slice([1; 64].as_slice()).unwrap();
			let account = frame_support::sp_runtime::MultiSigner::from(pair.public()).into_account();
			let evm_address = EVMAccounts::evm_address(&account);

			let contract = deploy_token_contract();
			let asset = bind_erc20(contract);

			assert_ok!(hydradx_runtime::MultiTransactionPayment::add_currency(
				RuntimeOrigin::root(),
				asset,
				FixedU128::from_rational(1, 10),
			));

			assert_ok!(<Erc20Currency<Runtime> as ERC20>::transfer(
				CallContext {
					contract,
					sender: deployer(),
					origin: deployer()
				},
				evm_address,
				1_000_000_000_000_000_000
			));

			let call = RuntimeCall::MultiTransactionPayment(pallet_transaction_multi_payment::Call::set_currency {
				currency: asset,
			});

			let info = DispatchInfo {
				call_weight: Weight::from_parts(106_957_000, 0),
				..Default::default()
			};
			let len: usize = 10;

			// Before claiming, transaction payment should fail (no balance in Substrate account)
			let nonce = System::account_nonce(&account);
			let check_nonce_pre = frame_system::CheckNonce::<Runtime>::from(nonce).validate_and_prepare(
				Some(account.clone()).into(),
				&call,
				&info,
				len,
				0,
			);
			assert!(check_nonce_pre.is_err());

			let signature = pallet_evm_accounts::sign_message::<Runtime>(pair, &account, asset);

			// Act
			assert_ok!(EVMAccounts::claim_account(
				RuntimeOrigin::none(),
				account.clone(),
				asset,
				signature
			),);

			// Assert - after claiming, transaction should succeed
			let nonce = System::account_nonce(&account);
			let check_nonce_pre = frame_system::CheckNonce::<Runtime>::from(nonce).validate_and_prepare(
				Some(account.clone()).into(),
				&call,
				&info,
				len,
				0,
			);
			assert_ok!(&check_nonce_pre);

			let pre = pallet_transaction_payment::ChargeTransactionPayment::<Runtime>::from(0).validate_and_prepare(
				Some(account.clone()).into(),
				&call,
				&info,
				len,
				0,
			);
			assert_ok!(&pre);
			let (pre_data, _origin) = pre.unwrap();

			let result = call.clone().dispatch(RuntimeOrigin::signed(account.clone()));
			assert_ok!(result);

			assert_ok!(
				pallet_transaction_payment::ChargeTransactionPayment::<Runtime>::post_dispatch(
					pre_data,
					&info,
					&mut frame_support::dispatch::PostDispatchInfo::default(),
					len,
					&Ok(())
				)
			);
		});
	}

	#[test]
	fn claim_account_should_not_be_deleted_when_all_assets_removed() {
		TestNet::reset();
		Hydra::execute_with(|| {
			// Arrange
			let pair = sp_core::sr25519::Pair::from_seed_slice([1; 64].as_slice()).unwrap();
			let account = frame_support::sp_runtime::MultiSigner::from(pair.public()).into_account();
			let evm_address = EVMAccounts::evm_address(&account);

			let contract = deploy_token_contract();
			let asset = bind_erc20(contract);

			assert_ok!(hydradx_runtime::MultiTransactionPayment::add_currency(
				RuntimeOrigin::root(),
				asset,
				FixedU128::from_rational(1, 10),
			));

			assert_ok!(<Erc20Currency<Runtime> as ERC20>::transfer(
				CallContext {
					contract,
					sender: deployer(),
					origin: deployer()
				},
				evm_address,
				1_000_000_000_000_000_000
			));

			assert!(!System::account_exists(&account));
			assert_eq!(System::account_nonce(&account), 0);
			assert_eq!(System::sufficients(&account), 0);

			let signature = pallet_evm_accounts::sign_message::<Runtime>(pair, &account, asset);
			assert_ok!(EVMAccounts::claim_account(
				RuntimeOrigin::none(),
				account.clone(),
				asset,
				signature
			),);

			// Act
			assert_ok!(<Erc20Currency<Runtime> as MultiCurrency<AccountId>>::transfer(
				contract,
				&account,
				&AccountId::from(BOB),
				1_000_000_000_000_000_000,
				frame_support::traits::ExistenceRequirement::AllowDeath
			));

			std::assert_eq!(Erc20Currency::<Runtime>::free_balance(contract, &account), 0);

			// Assert
			assert!(System::account_exists(&account));
			assert_eq!(System::account_nonce(&account), 0);
			assert_eq!(System::sufficients(&account), 1);
		});
	}
}

mod standard_precompiles {
	use super::*;
	use frame_support::assert_ok;
	use pretty_assertions::assert_eq;
	use sp_runtime::traits::UniqueSaturatedInto;

	fn evm_runner_call(
		to: EvmAddress,
		data: Vec<u8>,
	) -> Result<CallInfo, RunnerError<Error<hydradx_runtime::Runtime>>> {
		assert_ok!(Tokens::set_balance(
			RawOrigin::Root.into(),
			evm_account(),
			WETH,
			to_ether(1_000),
			0,
		));
		<hydradx_runtime::Runtime as Config>::Runner::call(
			evm_address(),
			to,
			data,
			U256::from(1000u64),
			U256::from(1000000u64).unique_saturated_into(),
			None,
			None,
			None,
			Default::default(),
			Default::default(),
			false,
			true,
			None,
			None,
			<hydradx_runtime::Runtime as Config>::config(),
		)
	}

	#[test]
	fn ecrecover_precompile() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			let input = hex! {"
			18c547e4f7b0f325ad1e56f57e26c745b09a3e503d86e00e5255ff7f715d3d1c
			000000000000000000000000000000000000000000000000000000000000001c
			73b1693892219d736caba55bdb67216e485557ea6b6af75f37096c9aa6a5a75f
			eeb940b1d03b21e36b0e47e79769f095fe2ab855bd91e3a38756b7d75a9c4549
		"}
			.to_vec();
			let expected_output = hex!("000000000000000000000000a94f5374fce5edbc8e2a8697c15331677e6ebf0b").to_vec();

			//Act
			let execution_result = evm_runner_call(hydradx_runtime::evm::precompiles::ECRECOVER, input).unwrap();

			//Assert
			assert_eq!(execution_result.exit_reason, ExitReason::Succeed(ExitSucceed::Returned),);
			assert_eq!(execution_result.value, expected_output);
		});
	}

	#[test]
	fn sha256_precompile() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			let input = "HydraDX".as_bytes().to_vec();
			let expected_output = hex!("61e6380e10376b3479838d623b2b1faeaa2afafcfaff2840a6df2f41161488da").to_vec();

			//Act
			let execution_result = evm_runner_call(hydradx_runtime::evm::precompiles::SHA256, input).unwrap();

			//Assert
			assert_eq!(execution_result.exit_reason, ExitReason::Succeed(ExitSucceed::Returned),);
			assert_eq!(execution_result.value, expected_output);
		});
	}

	#[test]
	fn ripemd160_precompile() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			let input = "HydraDX".as_bytes().to_vec();
			let mut expected_output = [0u8; 32];
			expected_output[12..32].copy_from_slice(&hex!("8883ba5c203439408542b87526c113426ce94742"));

			//Act
			let execution_result = evm_runner_call(hydradx_runtime::evm::precompiles::RIPEMD, input).unwrap();

			//Assert
			assert_eq!(execution_result.exit_reason, ExitReason::Succeed(ExitSucceed::Returned),);
			assert_eq!(execution_result.value, expected_output);
		});
	}

	#[test]
	fn identity_precompile() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			let input = "HydraDX".as_bytes().to_vec();

			//Act
			let execution_result = evm_runner_call(hydradx_runtime::evm::precompiles::IDENTITY, input.clone()).unwrap();

			//Assert
			assert_eq!(execution_result.exit_reason, ExitReason::Succeed(ExitSucceed::Returned),);
			assert_eq!(execution_result.value, input);
		});
	}

	#[test]
	fn modexp_precompile() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			let input = hex!(
				"
				0000000000000000000000000000000000000000000000000000000000000001
				0000000000000000000000000000000000000000000000000000000000000001
				0000000000000000000000000000000000000000000000000000000000000001
				03
				05
				07
				"
			)
			.to_vec();
			let expected_output = vec![5];

			//Act
			let execution_result = evm_runner_call(hydradx_runtime::evm::precompiles::MODEXP, input).unwrap();

			//Assert
			assert_eq!(execution_result.exit_reason, ExitReason::Succeed(ExitSucceed::Returned),);
			assert_eq!(execution_result.value, expected_output);
		});
	}

	#[test]
	fn bn128add_precompile() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			let input = hex!("089142debb13c461f61523586a60732d8b69c5b38a3380a74da7b2961d867dbf2d5fc7bbc013c16d7945f190b232eacc25da675c0eb093fe6b9f1b4b4e107b3625f8c89ea3437f44f8fc8b6bfbb6312074dc6f983809a5e809ff4e1d076dd5850b38c7ced6e4daef9c4347f370d6d8b58f4b1d8dc61a3c59d651a0644a2a27cf").to_vec();
			let expected_output = hex!("0a6678fd675aa4d8f0d03a1feb921a27f38ebdcb860cc083653519655acd6d79172fd5b3b2bfdd44e43bcec3eace9347608f9f0a16f1e184cb3f52e6f259cbeb").to_vec();

			//Act
			let execution_result = evm_runner_call(hydradx_runtime::evm::precompiles::BN_ADD, input).unwrap();

			//Assert
			assert_eq!(execution_result.exit_reason, ExitReason::Succeed(ExitSucceed::Returned),);
			assert_eq!(execution_result.value, expected_output);
		});
	}

	#[test]
	fn bn128mul_precompile() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			let input = hex!("089142debb13c461f61523586a60732d8b69c5b38a3380a74da7b2961d867dbf2d5fc7bbc013c16d7945f190b232eacc25da675c0eb093fe6b9f1b4b4e107b36ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff").to_vec();
			let expected_output = hex!("0bf982b98a2757878c051bfe7eee228b12bc69274b918f08d9fcb21e9184ddc10b17c77cbf3c19d5d27e18cbd4a8c336afb488d0e92c18d56e64dd4ea5c437e6").to_vec();

			//Act
			let execution_result = evm_runner_call(hydradx_runtime::evm::precompiles::BN_MUL, input).unwrap();

			//Assert
			assert_eq!(execution_result.exit_reason, ExitReason::Succeed(ExitSucceed::Returned),);
			assert_eq!(execution_result.value, expected_output);
		});
	}

	#[test]
	fn bn128pairing_precompile() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			let input = hex!("089142debb13c461f61523586a60732d8b69c5b38a3380a74da7b2961d867dbf2d5fc7bbc013c16d7945f190b232eacc25da675c0eb093fe6b9f1b4b4e107b3629f2c1dbcc614745f242077001ec9edd475acdab9ab435770d456bd22bbd2abf268683f9b1be0bde4508e2e25e51f6b44da3546e87524337d506fd03c4ff7ce01851abe58ef4e08916bec8034ca62c04cd08340ab6cc525e61706340926221651b71422869c92e49465200ca19033a8aa425f955be3d8329c4475503e45c00e1").to_vec();
			let expected_output = hex!("0000000000000000000000000000000000000000000000000000000000000000").to_vec();

			//Act
			let execution_result = evm_runner_call(hydradx_runtime::evm::precompiles::BN_PAIRING, input).unwrap();

			//Assert
			assert_eq!(execution_result.exit_reason, ExitReason::Succeed(ExitSucceed::Returned),);
			assert_eq!(execution_result.value, expected_output);
		});
	}

	#[test]
	fn blake2f_precompile() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			let input = hex!("0000000c48c9bdf267e6096a3ba7ca8485ae67bb2bf894fe72f36e3cf1361d5f3af54fa5d182e6ad7f520e511f6c3e2b8c68059b6bbd41fbabd9831f79217e1319cde05b61626300000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000300000000000000000000000000000001").to_vec();
			let expected_output = hex!("ba80a53f981c4d0d6a2797b69f12f6e94c212f14685ac4b74b12bb6fdbffa2d17d87c5392aab792dc252d5de4533cc9518d38aa8dbf1925ab92386edd4009923").to_vec();

			//Act
			let execution_result = evm_runner_call(hydradx_runtime::evm::precompiles::BLAKE2F, input).unwrap();

			//Assert
			assert_eq!(execution_result.exit_reason, ExitReason::Succeed(ExitSucceed::Returned),);
			assert_eq!(execution_result.value, expected_output);
		});
	}
}

mod currency_precompile {
	use super::*;
	use fp_evm::ExitRevert::Reverted;
	use fp_evm::PrecompileFailure;
	use frame_support::assert_noop;
	use pretty_assertions::assert_eq;

	type AllHydraDXPrecompile = HydraDXPrecompiles<hydradx_runtime::Runtime>;
	type CurrencyPrecompile = MultiCurrencyPrecompile<hydradx_runtime::Runtime>;

	#[test]
	fn all_hydra_precompile_should_match_native_asset_address() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			let data = EvmDataWriter::new_with_selector(Function::Name).build();

			let mut handle = MockHandle {
				input: data,
				context: Context {
					address: native_asset_ethereum_address(),
					caller: evm_address(),
					apparent_value: U256::from(0),
				},
				code_address: native_asset_ethereum_address(),
				is_static: true,
			};

			//Act
			let result = AllHydraDXPrecompile::new().execute(&mut handle);

			//Assert
			assert!(result.is_some());
			let output = EvmDataWriter::new().write(Bytes::from("HDX".as_bytes())).build();

			assert_eq!(
				result,
				Some(Ok(PrecompileOutput {
					exit_status: ExitSucceed::Returned,
					output
				}))
			);
		});
	}

	#[test]
	fn all_hydra_precompile_should_match_asset_address_with_max_asset_value() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			let data = EvmDataWriter::new_with_selector(Function::Name).build();

			let mut handle = MockHandle {
				input: data,
				context: Context {
					address: H160::from(hex!("00000000000000000000000000000001ffffffff")),
					caller: evm_address(),
					apparent_value: U256::from(0),
				},
				code_address: H160::from(hex!("00000000000000000000000000000001ffffffff")),
				is_static: true,
			};

			//Act
			let result = AllHydraDXPrecompile::new().execute(&mut handle);

			//Assert
			assert!(result.is_some());
			assert_eq!(
				result,
				Some(Err(PrecompileFailure::Error {
					exit_status: ExitError::Other("Non-existing asset.".into()),
				}))
			);
		});
	}

	#[test]
	fn precompile_for_currency_name_should_work() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			let data = EvmDataWriter::new_with_selector(Function::Name).build();

			let mut handle = MockHandle {
				input: data,
				context: Context {
					address: evm_address(),
					caller: native_asset_ethereum_address(),
					apparent_value: U256::from(0),
				},
				code_address: native_asset_ethereum_address(),
				is_static: true,
			};

			//Act
			let result = CurrencyPrecompile::execute(&mut handle);

			//Assert
			let output = EvmDataWriter::new().write(Bytes::from("HDX".as_bytes())).build();
			assert_eq!(
				result,
				Ok(PrecompileOutput {
					exit_status: ExitSucceed::Returned,
					output
				})
			);
		});
	}

	#[test]
	fn precompile_for_currency_symbol_should_work() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			AssetRegistry::update(
				RuntimeOrigin::root(),
				HDX,
				Some(b"xHDX".to_vec().try_into().unwrap()),
				None,
				None,
				None,
				None,
				Some(b"xHDX".to_vec().try_into().unwrap()),
				Some(12u8),
				None,
			)
			.unwrap();

			let data = EvmDataWriter::new_with_selector(Function::Symbol).build();

			let mut handle = MockHandle {
				input: data,
				context: Context {
					address: evm_address(),
					caller: native_asset_ethereum_address(),
					apparent_value: U256::from(0),
				},
				code_address: native_asset_ethereum_address(),
				is_static: true,
			};

			//Act
			let result = CurrencyPrecompile::execute(&mut handle);

			//Assert
			let output = EvmDataWriter::new().write(Bytes::from("xHDX".as_bytes())).build();
			assert_eq!(
				result,
				Ok(PrecompileOutput {
					exit_status: ExitSucceed::Returned,
					output
				})
			);
		});
	}

	#[test]
	fn precompile_for_currency_decimal_should_work() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			AssetRegistry::update(
				RuntimeOrigin::root(),
				HDX,
				Some(b"xHDX".to_vec().try_into().unwrap()),
				None,
				None,
				None,
				None,
				None,
				Some(12u8),
				None,
			)
			.unwrap();

			let data = EvmDataWriter::new_with_selector(Function::Decimals).build();

			let mut handle = MockHandle {
				input: data,
				context: Context {
					address: evm_address(),
					caller: native_asset_ethereum_address(),
					apparent_value: U256::from(0),
				},
				code_address: native_asset_ethereum_address(),
				is_static: true,
			};

			//Act
			let result = CurrencyPrecompile::execute(&mut handle);

			//Assert

			// 12
			let expected_output = hex! {"
				00000000000000000000000000000000 0000000000000000000000000000000C
			"};

			assert_eq!(
				result,
				Ok(PrecompileOutput {
					exit_status: ExitSucceed::Returned,
					output: expected_output.to_vec()
				})
			);
		});
	}

	#[test]
	fn precompile_for_total_supply_should_work() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			let data = EvmDataWriter::new_with_selector(Function::TotalSupply).build();

			let mut handle = MockHandle {
				input: data,
				context: Context {
					address: evm_address(),
					caller: native_asset_ethereum_address(),
					apparent_value: U256::from(0),
				},
				code_address: native_asset_ethereum_address(),
				is_static: true,
			};

			//Act
			let result = CurrencyPrecompile::execute(&mut handle);

			//Assert

			// 950335588000000000
			let expected_output = hex! {"
				00000000000000000000000000000000 00000000000000000D30452EA426E800
			"};

			assert_eq!(
				result,
				Ok(PrecompileOutput {
					exit_status: ExitSucceed::Returned,
					output: expected_output.to_vec()
				})
			);
		});
	}

	#[test]
	fn precompile_for_balance_of_should_work() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			assert_ok!(Currencies::update_balance(
				RuntimeOrigin::root(),
				evm_account(),
				HDX,
				100 * UNITS as i128,
			));

			let data = EvmDataWriter::new_with_selector(Function::BalanceOf)
				.write(Address::from(evm_address()))
				.build();

			let mut handle = MockHandle {
				input: data,
				context: Context {
					address: alice_evm_addr(),
					caller: alice_evm_addr(),
					apparent_value: U256::from(0),
				},
				code_address: native_asset_ethereum_address(),
				is_static: true,
			};

			//Act
			let result = CurrencyPrecompile::execute(&mut handle);

			//Assert

			// 100 * UNITS
			let expected_output = hex! {"
				00000000000000000000000000000000 000000000000000000005AF3107A4000
			"};

			assert_eq!(
				result,
				Ok(PrecompileOutput {
					exit_status: ExitSucceed::Returned,
					output: expected_output.to_vec()
				})
			);
		});
	}

	#[test]
	fn precompile_for_transfer_should_work() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			assert_ok!(Currencies::update_balance(
				RuntimeOrigin::root(),
				evm_account(),
				HDX,
				100 * UNITS as i128,
			));

			let data = EvmDataWriter::new_with_selector(Function::Transfer)
				.write(Address::from(evm_address2()))
				.write(U256::from(86u128 * UNITS))
				.build();

			let mut handle = MockHandle {
				input: data,
				context: Context {
					address: evm_address(),
					caller: evm_address(),
					apparent_value: U256::from(0),
				},
				code_address: native_asset_ethereum_address(),
				is_static: false,
			};

			//Act
			let result = CurrencyPrecompile::execute(&mut handle);

			//Assert
			assert_eq!(result.unwrap().exit_status, ExitSucceed::Returned);
			assert_balance!(evm_account2(), HDX, 86u128 * UNITS);
		});
	}

	#[test]
	fn precompile_with_code_transfer_should_work() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			AccountCodes::<hydradx_runtime::Runtime>::insert(
				native_asset_ethereum_address(),
				&hex!["365f5f375f5f365f73bebebebebebebebebebebebebebebebebebebebe5af43d5f5f3e5f3d91602a57fd5bf3"][..],
			);

			assert_ok!(Currencies::update_balance(
				RuntimeOrigin::root(),
				evm_account(),
				HDX,
				100 * UNITS as i128,
			));

			let data = EvmDataWriter::new_with_selector(Function::Transfer)
				.write(Address::from(evm_address2()))
				.write(U256::from(86u128 * UNITS))
				.build();

			let mut handle = MockHandle {
				input: data,
				context: Context {
					address: evm_address(),
					caller: evm_address(),
					apparent_value: U256::from(0),
				},
				code_address: native_asset_ethereum_address(),
				is_static: false,
			};

			//Act
			let result = CurrencyPrecompile::execute(&mut handle);

			//Assert
			assert_eq!(result.unwrap().exit_status, ExitSucceed::Returned);
			assert_balance!(evm_account2(), HDX, 86u128 * UNITS);
		});
	}

	#[test]
	fn precompile_for_currency_approve_should_set_allowance() {
		TestNet::reset();

		Hydra::execute_with(|| {
			let owner = evm_address();
			let spender = evm_address2();
			let amount = 50u128 * UNITS;

			let data = EvmDataWriter::new_with_selector(Function::Approve)
				.write(Address::from(spender))
				.write(U256::from(amount))
				.build();

			let mut handle = MockHandle {
				input: data,
				context: Context {
					address: native_asset_ethereum_address(),
					caller: owner,
					apparent_value: U256::from(0),
				},
				code_address: native_asset_ethereum_address(), // HDX “ERC20 address”
				is_static: false,
			};

			let result = CurrencyPrecompile::execute(&mut handle);

			assert_eq!(
				result,
				Ok(PrecompileOutput {
					exit_status: ExitSucceed::Returned,
					output: hex!["0000000000000000000000000000000000000000000000000000000000000001"].to_vec()
				})
			);

			let stored = pallet_evm_accounts::Pallet::<Runtime>::get_allowance(HDX, owner, spender);
			assert_eq!(stored, amount);
		});
	}

	#[test]
	fn precompile_for_currency_allowance_should_reflect_approved_amount() {
		TestNet::reset();

		Hydra::execute_with(|| {
			let owner = evm_address();
			let spender = evm_address2();
			let amount = 50u128 * UNITS;

			let approve_data = EvmDataWriter::new_with_selector(Function::Approve)
				.write(Address::from(spender))
				.write(U256::from(amount))
				.build();

			let mut approve_handle = MockHandle {
				input: approve_data,
				context: Context {
					address: native_asset_ethereum_address(),
					caller: owner,
					apparent_value: U256::from(0),
				},
				code_address: native_asset_ethereum_address(),
				is_static: false,
			};

			assert_ok!(CurrencyPrecompile::execute(&mut approve_handle));

			let allowance_data = EvmDataWriter::new_with_selector(Function::Allowance)
				.write(Address::from(owner))
				.write(Address::from(spender))
				.build();

			let mut allowance_handle = MockHandle {
				input: allowance_data,
				context: Context {
					address: native_asset_ethereum_address(),
					caller: evm_address(),
					apparent_value: U256::from(0),
				},
				code_address: native_asset_ethereum_address(),
				is_static: true,
			};

			let result = CurrencyPrecompile::execute(&mut allowance_handle);

			assert_eq!(
				result,
				Ok(PrecompileOutput {
					exit_status: ExitSucceed::Returned,
					output: hex!["00000000000000000000000000000000000000000000000000002d79883d2000"].to_vec()
				})
			);
		});
	}

	#[test]
	fn precompile_for_currency_approve_should_overwrite_and_clear() {
		TestNet::reset();

		Hydra::execute_with(|| {
			let owner = evm_address();
			let spender = evm_address2();

			let approve = |amt: u128| {
				let data = EvmDataWriter::new_with_selector(Function::Approve)
					.write(Address::from(spender))
					.write(U256::from(amt))
					.build();

				let mut handle = MockHandle {
					input: data,
					context: Context {
						address: native_asset_ethereum_address(),
						caller: owner,
						apparent_value: U256::from(0),
					},
					code_address: native_asset_ethereum_address(),
					is_static: false,
				};

				CurrencyPrecompile::execute(&mut handle).unwrap();
			};

			approve(80u128 * UNITS);
			assert_eq!(
				pallet_evm_accounts::Pallet::<Runtime>::get_allowance(HDX, owner, spender),
				80u128 * UNITS
			);

			approve(0);
			assert_eq!(
				pallet_evm_accounts::Pallet::<Runtime>::get_allowance(HDX, owner, spender),
				0
			);
		});
	}

	#[test]
	fn precompile_for_transfer_from_approved_contract_should_have_max_allowance_and_not_require_approve() {
		TestNet::reset();

		Hydra::execute_with(|| {
			let owner = evm_address();
			let to = evm_address2();
			let spender = native_asset_ethereum_address();
			let amount = 50u128 * UNITS;

			assert_ok!(Currencies::update_balance(
				RuntimeOrigin::root(),
				evm_account(),
				HDX,
				100 * UNITS as i128,
			));

			assert_ok!(EVMAccounts::approve_contract(RuntimeOrigin::root(), spender));

			let allowance_data = EvmDataWriter::new_with_selector(Function::Allowance)
				.write(Address::from(owner))
				.write(Address::from(spender))
				.build();

			let mut allowance_handle = MockHandle {
				input: allowance_data,
				context: Context {
					address: native_asset_ethereum_address(),
					caller: evm_address(),
					apparent_value: U256::from(0),
				},
				code_address: native_asset_ethereum_address(),
				is_static: true,
			};

			let allowance_res = CurrencyPrecompile::execute(&mut allowance_handle);
			assert_eq!(
				allowance_res,
				Ok(PrecompileOutput {
					exit_status: ExitSucceed::Returned,
					output: hex!["00000000000000000000000000000000FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF"].to_vec()
				})
			);

			let tf_data = EvmDataWriter::new_with_selector(Function::TransferFrom)
				.write(Address::from(owner))
				.write(Address::from(to))
				.write(U256::from(amount))
				.build();

			let mut tf_handle = MockHandle {
				input: tf_data,
				context: Context {
					address: native_asset_ethereum_address(),
					caller: spender,
					apparent_value: U256::from(0),
				},
				code_address: native_asset_ethereum_address(),
				is_static: false,
			};

			let tf_res = CurrencyPrecompile::execute(&mut tf_handle);
			assert_eq!(
				tf_res,
				Ok(PrecompileOutput {
					exit_status: ExitSucceed::Returned,
					output: hex!["0000000000000000000000000000000000000000000000000000000000000001"].to_vec(),
				})
			);

			assert_balance!(evm_account2(), HDX, amount);

			let allowance_data2 = EvmDataWriter::new_with_selector(Function::Allowance)
				.write(Address::from(owner))
				.write(Address::from(spender))
				.build();

			let mut allowance_handle2 = MockHandle {
				input: allowance_data2,
				context: Context {
					address: native_asset_ethereum_address(),
					caller: evm_address(),
					apparent_value: U256::from(0),
				},
				code_address: native_asset_ethereum_address(),
				is_static: true,
			};

			let allowance_res2 = CurrencyPrecompile::execute(&mut allowance_handle2);
			assert_eq!(
				allowance_res2,
				Ok(PrecompileOutput {
					exit_status: ExitSucceed::Returned,
					output: hex!["00000000000000000000000000000000FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF"].to_vec()
				})
			);
		});
	}

	#[test]
	fn precompile_for_transfer_from_should_deduct_allowance_for_non_approved_spender() {
		TestNet::reset();

		Hydra::execute_with(|| {
			let owner = evm_address();
			let to = evm_address2();
			let spender = evm_address3();

			let approve_amt = 80u128 * UNITS;
			let spend_amt = 50u128 * UNITS;

			assert_ok!(Currencies::update_balance(
				RuntimeOrigin::root(),
				evm_account(),
				HDX,
				100 * UNITS as i128,
			));

			let approve_data = EvmDataWriter::new_with_selector(Function::Approve)
				.write(Address::from(spender))
				.write(U256::from(approve_amt))
				.build();

			let mut approve_handle = MockHandle {
				input: approve_data,
				context: Context {
					address: native_asset_ethereum_address(),
					caller: owner,
					apparent_value: U256::from(0),
				},
				code_address: native_asset_ethereum_address(),
				is_static: false,
			};

			let approve_res = CurrencyPrecompile::execute(&mut approve_handle);
			assert_eq!(approve_res.unwrap().exit_status, ExitSucceed::Returned);

			let tf_data = EvmDataWriter::new_with_selector(Function::TransferFrom)
				.write(Address::from(owner))
				.write(Address::from(to))
				.write(U256::from(spend_amt))
				.build();

			let mut tf_handle = MockHandle {
				input: tf_data,
				context: Context {
					address: native_asset_ethereum_address(),
					caller: spender,
					apparent_value: U256::from(0),
				},
				code_address: native_asset_ethereum_address(),
				is_static: false,
			};

			let tf_res = CurrencyPrecompile::execute(&mut tf_handle);
			assert_eq!(
				tf_res,
				Ok(PrecompileOutput {
					exit_status: ExitSucceed::Returned,
					output: hex!["0000000000000000000000000000000000000000000000000000000000000001"].to_vec(),
				})
			);

			assert_balance!(evm_account2(), HDX, spend_amt);

			let allowance_data = EvmDataWriter::new_with_selector(Function::Allowance)
				.write(Address::from(owner))
				.write(Address::from(spender))
				.build();

			let mut allowance_handle = MockHandle {
				input: allowance_data,
				context: Context {
					address: native_asset_ethereum_address(),
					caller: evm_address(),
					apparent_value: U256::from(0),
				},
				code_address: native_asset_ethereum_address(),
				is_static: true,
			};

			let allowance_res = CurrencyPrecompile::execute(&mut allowance_handle).unwrap();

			let expected_leftover = approve_amt - spend_amt;
			let expected_output = U256::from(expected_leftover).to_big_endian().to_vec();

			assert_eq!(allowance_res.exit_status, ExitSucceed::Returned);
			assert_eq!(allowance_res.output, expected_output);
		});
	}

	#[test]
	fn precompile_for_currency_allowance_should_return_zero_for_not_approved_contract() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			let data = EvmDataWriter::new_with_selector(Function::Allowance)
				.write(Address::from(evm_address2()))
				.write(Address::from(evm_address()))
				.build();

			let mut handle = MockHandle {
				input: data,
				context: Context {
					address: native_asset_ethereum_address(),
					caller: evm_address(),
					apparent_value: U256::from(0),
				},
				code_address: native_asset_ethereum_address(),
				is_static: true,
			};

			//Act
			let result = CurrencyPrecompile::execute(&mut handle);

			//Assert
			assert_eq!(
				result,
				Ok(PrecompileOutput {
					exit_status: ExitSucceed::Returned,
					output: hex!["0000000000000000000000000000000000000000000000000000000000000000"].to_vec()
				})
			);
		});
	}

	#[test]
	fn precompile_for_currency_allowance_should_return_max_for_approved_contract() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			assert_ok!(EVMAccounts::approve_contract(RuntimeOrigin::root(), evm_address(),));

			let data = EvmDataWriter::new_with_selector(Function::Allowance)
				.write(Address::from(evm_address2()))
				.write(Address::from(evm_address()))
				.build();

			let mut handle = MockHandle {
				input: data,
				context: Context {
					address: native_asset_ethereum_address(),
					caller: evm_address(),
					apparent_value: U256::from(0),
				},
				code_address: native_asset_ethereum_address(),
				is_static: true,
			};

			//Act
			let result = CurrencyPrecompile::execute(&mut handle);

			//Assert
			assert_eq!(
				result,
				Ok(PrecompileOutput {
					exit_status: ExitSucceed::Returned,
					output: hex!["00000000000000000000000000000000FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF"].to_vec()
				})
			);
		});
	}

	#[test]
	fn precompile_for_currency_allowance_should_return_zero_for_disapproved_contract() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			assert_ok!(EVMAccounts::approve_contract(RuntimeOrigin::root(), evm_address(),));
			let data = EvmDataWriter::new_with_selector(Function::Allowance)
				.write(Address::from(evm_address2()))
				.write(Address::from(evm_address()))
				.build();

			let mut handle = MockHandle {
				input: data,
				context: Context {
					address: native_asset_ethereum_address(),
					caller: evm_address(),
					apparent_value: U256::from(0),
				},
				code_address: native_asset_ethereum_address(),
				is_static: true,
			};

			//Act
			assert_ok!(EVMAccounts::disapprove_contract(RuntimeOrigin::root(), evm_address(),));
			let result = CurrencyPrecompile::execute(&mut handle);

			//Assert
			assert_eq!(
				result,
				Ok(PrecompileOutput {
					exit_status: ExitSucceed::Returned,
					output: hex!["0000000000000000000000000000000000000000000000000000000000000000"].to_vec()
				})
			);
		});
	}

	#[test]
	fn precompile_for_transfer_from_should_fail_for_not_approved_contract() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			assert_ok!(Currencies::update_balance(
				RuntimeOrigin::root(),
				evm_account(),
				HDX,
				100 * UNITS as i128,
			));

			let data = EvmDataWriter::new_with_selector(Function::TransferFrom)
				.write(Address::from(evm_address()))
				.write(Address::from(evm_address2()))
				.write(U256::from(50u128 * UNITS))
				.build();

			let mut handle = MockHandle {
				input: data,
				context: Context {
					address: native_asset_ethereum_address(),
					caller: native_asset_ethereum_address(),
					apparent_value: U256::from(0),
				},
				code_address: native_asset_ethereum_address(),
				is_static: false,
			};

			assert_noop!(
				CurrencyPrecompile::execute(&mut handle),
				PrecompileFailure::Revert {
					exit_status: Reverted,
					output: "ERC20: insufficient allowance".as_bytes().to_vec()
				}
			);
			assert_balance!(evm_account2(), HDX, 0);
		});
	}

	#[test]
	fn precompile_for_transfer_from_is_allowed_for_approved_contract() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			assert_ok!(EVMAccounts::approve_contract(
				RuntimeOrigin::root(),
				native_asset_ethereum_address(),
			));

			assert_ok!(Currencies::update_balance(
				RuntimeOrigin::root(),
				evm_account(),
				HDX,
				100 * UNITS as i128,
			));

			let data = EvmDataWriter::new_with_selector(Function::TransferFrom)
				.write(Address::from(evm_address()))
				.write(Address::from(evm_address2()))
				.write(U256::from(50u128 * UNITS))
				.build();

			let mut handle = MockHandle {
				input: data,
				context: Context {
					address: native_asset_ethereum_address(),
					caller: native_asset_ethereum_address(),
					apparent_value: U256::from(0),
				},
				code_address: native_asset_ethereum_address(),
				is_static: false,
			};

			//Act
			let result = CurrencyPrecompile::execute(&mut handle);
			// Assert
			assert_ok!(result.clone());
			assert_eq!(
				result,
				Ok(PrecompileOutput {
					exit_status: ExitSucceed::Returned,
					output: hex!["0000000000000000000000000000000000000000000000000000000000000001"].to_vec(),
				})
			);
			assert_balance!(evm_account2(), HDX, 50u128 * UNITS);
		});
	}

	fn account_to_default_evm_address(account_id: &impl Encode) -> EvmAddress {
		let payload = (b"evm:", account_id);
		EvmAddress::from_slice(&payload.using_encoded(blake2_256)[0..20])
	}

	pub fn alice_evm_addr() -> H160 {
		account_to_default_evm_address(&ALICE)
	}

	pub fn alice_substrate_evm_addr() -> AccountId {
		ExtendedAddressMapping::into_account_id(alice_evm_addr())
	}
}

mod currency_precompile_ntt {
	use super::*;
	use fp_evm::ExitRevert::Reverted;
	use fp_evm::PrecompileFailure;
	use hydradx_runtime::{AssetRegistry, CircuitBreaker, EVMAccounts};
	use orml_traits::MultiReservableCurrency;
	use pallet_asset_registry::AssetType;
	use pretty_assertions::assert_eq;

	type CurrencyPrecompile = MultiCurrencyPrecompile<hydradx_runtime::Runtime>;

	// spec: wormhole INttToken; the minter is the NTT spoke manager
	fn minter() -> H160 {
		evm_address()
	}

	fn minter_account() -> AccountId {
		hydradx_runtime::EVMAccounts::truncated_account_id(minter())
	}

	fn set_minter() {
		assert_ok!(EVMAccounts::set_ntt_minter(
			hydradx_runtime::RuntimeOrigin::root(),
			DAI,
			minter()
		));
	}

	fn mint_handle(caller: H160, to: H160, amount: u128) -> MockHandle {
		let data = EvmDataWriter::new_with_selector(Function::Mint)
			.write(Address::from(to))
			.write(U256::from(amount))
			.build();
		MockHandle {
			input: data,
			context: Context {
				address: dai_ethereum_address(),
				caller,
				apparent_value: U256::from(0),
			},
			code_address: dai_ethereum_address(),
			is_static: false,
		}
	}

	fn burn_handle_for(token: H160, caller: H160, amount: u128) -> MockHandle {
		let data = EvmDataWriter::new_with_selector(Function::Burn)
			.write(U256::from(amount))
			.build();
		MockHandle {
			input: data,
			context: Context {
				address: token,
				caller,
				apparent_value: U256::from(0),
			},
			code_address: token,
			is_static: false,
		}
	}

	fn burn_handle(caller: H160, amount: u128) -> MockHandle {
		burn_handle_for(dai_ethereum_address(), caller, amount)
	}

	fn custom_error(signature: &[u8], args: &[ethabi::Token]) -> Vec<u8> {
		let mut output = sp_io::hashing::keccak_256(signature)[..4].to_vec();
		output.extend(ethabi::encode(args));
		output
	}

	fn total_issuance(asset: AssetId) -> Balance {
		<hydradx_runtime::Currencies as MultiCurrency<AccountId>>::total_issuance(asset)
	}

	fn empty_output() -> Result<PrecompileOutput, PrecompileFailure> {
		Ok(PrecompileOutput {
			exit_status: ExitSucceed::Returned,
			output: vec![],
		})
	}

	#[test]
	fn mint_and_burn_selectors_should_match_ntt_token_abi() {
		// well-known ERC20 selectors expected by wormhole's INttToken
		assert_eq!(Into::<u32>::into(Function::Mint), 0x40c10f19);
		assert_eq!(Into::<u32>::into(Function::Burn), 0x42966c68);
	}

	#[test]
	fn mint_should_fail_when_no_minter_is_set() {
		TestNet::reset();

		Hydra::execute_with(|| {
			let mut handle = mint_handle(minter(), evm_address2(), UNITS);

			let result = CurrencyPrecompile::execute(&mut handle);

			assert_eq!(
				result,
				Err(PrecompileFailure::Revert {
					exit_status: Reverted,
					output: custom_error(b"CallerNotMinter(address)", &[ethabi::Token::Address(minter())]),
				})
			);
		});
	}

	#[test]
	fn mint_should_fail_when_caller_is_not_the_minter() {
		TestNet::reset();

		Hydra::execute_with(|| {
			set_minter();

			let intruder = evm_address3();
			let mut handle = mint_handle(intruder, evm_address2(), UNITS);

			let result = CurrencyPrecompile::execute(&mut handle);

			assert_eq!(
				result,
				Err(PrecompileFailure::Revert {
					exit_status: Reverted,
					output: custom_error(b"CallerNotMinter(address)", &[ethabi::Token::Address(intruder)]),
				})
			);
		});
	}

	#[test]
	fn mint_should_credit_recipient_and_increase_issuance() {
		TestNet::reset();

		Hydra::execute_with(|| {
			set_minter();
			let amount = 100 * UNITS;
			let issuance_before = total_issuance(DAI);

			let mut handle = mint_handle(minter(), evm_address2(), amount);

			let result = CurrencyPrecompile::execute(&mut handle);

			assert_eq!(result, empty_output());
			// unbound recipient H160 is credited on its truncated account (spec §5)
			assert_balance!(evm_account2(), DAI, amount);
			assert_eq!(total_issuance(DAI), issuance_before + amount);
		});
	}

	#[test]
	fn burn_should_burn_callers_balance_and_decrease_issuance() {
		TestNet::reset();

		Hydra::execute_with(|| {
			set_minter();
			// fund the manager as if it pulled tokens via transferFrom (outbound flow)
			assert_ok!(Currencies::update_balance(
				hydradx_runtime::RuntimeOrigin::root(),
				minter_account(),
				DAI,
				(100 * UNITS) as i128,
			));
			let issuance_before = total_issuance(DAI);

			let mut handle = burn_handle(minter(), 60 * UNITS);

			let result = CurrencyPrecompile::execute(&mut handle);

			assert_eq!(result, empty_output());
			assert_balance!(minter_account(), DAI, 40 * UNITS);
			assert_eq!(total_issuance(DAI), issuance_before - 60 * UNITS);
		});
	}

	#[test]
	fn burn_should_fail_when_caller_is_not_the_minter() {
		TestNet::reset();

		Hydra::execute_with(|| {
			set_minter();

			let intruder = evm_address3();
			let mut handle = burn_handle(intruder, UNITS);

			let result = CurrencyPrecompile::execute(&mut handle);

			assert_eq!(
				result,
				Err(PrecompileFailure::Revert {
					exit_status: Reverted,
					output: custom_error(b"CallerNotMinter(address)", &[ethabi::Token::Address(intruder)]),
				})
			);
		});
	}

	#[test]
	fn burn_should_fail_when_balance_is_insufficient() {
		TestNet::reset();

		Hydra::execute_with(|| {
			set_minter();
			assert_ok!(Currencies::update_balance(
				hydradx_runtime::RuntimeOrigin::root(),
				minter_account(),
				DAI,
				(10 * UNITS) as i128,
			));

			let mut handle = burn_handle(minter(), 11 * UNITS);

			let result = CurrencyPrecompile::execute(&mut handle);

			assert_eq!(
				result,
				Err(PrecompileFailure::Revert {
					exit_status: Reverted,
					output: custom_error(
						b"InsufficientBalance(uint256,uint256)",
						&[
							ethabi::Token::Uint(U256::from(10 * UNITS)),
							ethabi::Token::Uint(U256::from(11 * UNITS)),
						],
					),
				})
			);
		});
	}

	#[test]
	fn mint_should_fail_in_static_context() {
		TestNet::reset();

		Hydra::execute_with(|| {
			set_minter();

			let mut handle = mint_handle(minter(), evm_address2(), UNITS);
			handle.is_static = true;

			let result = CurrencyPrecompile::execute(&mut handle);

			assert_eq!(
				result,
				Err(PrecompileFailure::Revert {
					exit_status: Reverted,
					output: "can't call non-static function in static context".into(),
				})
			);
		});
	}

	#[test]
	fn set_minter_selector_should_not_be_served() {
		TestNet::reset();

		Hydra::execute_with(|| {
			set_minter();

			// setMinter is deliberately not part of the precompile; the minter is
			// governance-managed via the evm-accounts extrinsics (spec §3.4)
			let mut data = sp_io::hashing::keccak_256(b"setMinter(address)")[..4].to_vec();
			data.extend(ethabi::encode(&[ethabi::Token::Address(evm_address3())]));

			let mut handle = MockHandle {
				input: data,
				context: Context {
					address: dai_ethereum_address(),
					caller: minter(),
					apparent_value: U256::from(0),
				},
				code_address: dai_ethereum_address(),
				is_static: false,
			};

			let result = CurrencyPrecompile::execute(&mut handle);

			assert_eq!(
				result,
				Err(PrecompileFailure::Revert {
					exit_status: Reverted,
					output: "unknown selector".into(),
				})
			);
		});
	}

	#[test]
	fn mint_should_fail_after_minter_is_cleared() {
		TestNet::reset();

		Hydra::execute_with(|| {
			set_minter();
			assert_eq!(
				CurrencyPrecompile::execute(&mut mint_handle(minter(), evm_address2(), UNITS)),
				empty_output()
			);

			// emergency stop
			assert_ok!(EVMAccounts::clear_ntt_minter(
				hydradx_runtime::RuntimeOrigin::root(),
				DAI
			));

			let result = CurrencyPrecompile::execute(&mut mint_handle(minter(), evm_address2(), UNITS));

			assert_eq!(
				result,
				Err(PrecompileFailure::Revert {
					exit_status: Reverted,
					output: custom_error(b"CallerNotMinter(address)", &[ethabi::Token::Address(minter())]),
				})
			);
		});
	}

	fn set_dai_mint_limit(limit: Balance) {
		assert_ok!(AssetRegistry::update(
			hydradx_runtime::RuntimeOrigin::root(),
			DAI,
			None,
			None,
			None,
			Some(limit),
			None,
			None,
			None,
			None,
		));
	}

	#[test]
	fn mint_over_the_limit_should_reserve_excess_and_lock_down_the_asset() {
		TestNet::reset();

		Hydra::execute_with(|| {
			set_minter();
			let limit = 1_000 * UNITS;
			set_dai_mint_limit(limit);
			let issuance_before = total_issuance(DAI);

			// within budget: clean mint
			assert_eq!(
				CurrencyPrecompile::execute(&mut mint_handle(minter(), evm_address2(), 600 * UNITS)),
				empty_output()
			);
			assert_balance!(evm_account2(), DAI, 600 * UNITS);
			assert_reserved_balance!(evm_account2(), DAI, 0);

			// over budget: mint lands, excess reserved, asset locked down
			assert_eq!(
				CurrencyPrecompile::execute(&mut mint_handle(minter(), evm_address2(), 500 * UNITS)),
				empty_output()
			);
			assert_eq!(total_issuance(DAI), issuance_before + 1_100 * UNITS);
			assert_balance!(evm_account2(), DAI, 1_000 * UNITS);
			assert_reserved_balance!(evm_account2(), DAI, 100 * UNITS);
			assert!(matches!(
				pallet_circuit_breaker::AssetLockdownState::<hydradx_runtime::Runtime>::get(DAI),
				Some(pallet_circuit_breaker::types::LockdownStatus::Locked(_))
			));
		});
	}

	#[test]
	fn burn_should_refill_mint_budget_within_period() {
		TestNet::reset();

		Hydra::execute_with(|| {
			set_minter();
			let limit = 1_000 * UNITS;
			set_dai_mint_limit(limit);

			assert_eq!(
				CurrencyPrecompile::execute(&mut mint_handle(minter(), minter(), 600 * UNITS)),
				empty_output()
			);

			// the fuse measures NET issuance increase per period, so burning refills the budget
			assert_eq!(
				CurrencyPrecompile::execute(&mut burn_handle(minter(), 400 * UNITS)),
				empty_output()
			);

			// net increase 600 - 400 + 700 = 900 <= 1000, so no reserve/lockdown
			assert_eq!(
				CurrencyPrecompile::execute(&mut mint_handle(minter(), minter(), 700 * UNITS)),
				empty_output()
			);
			assert_reserved_balance!(minter_account(), DAI, 0);
			assert!(matches!(
				pallet_circuit_breaker::AssetLockdownState::<hydradx_runtime::Runtime>::get(DAI),
				None | Some(pallet_circuit_breaker::types::LockdownStatus::Unlocked(_))
			));
		});
	}

	#[test]
	fn mint_into_a_locked_down_asset_reserves_the_full_amount() {
		TestNet::reset();

		Hydra::execute_with(|| {
			set_minter();
			set_dai_mint_limit(1_000 * UNITS);

			assert_ok!(CircuitBreaker::lockdown_asset(
				hydradx_runtime::RuntimeOrigin::root(),
				DAI,
				hydradx_runtime::System::block_number() + 1_000,
			));

			// mint into a locked-down asset lands but is fully reserved, rather than reverting
			assert_eq!(
				CurrencyPrecompile::execute(&mut mint_handle(minter(), evm_address2(), UNITS)),
				empty_output()
			);
			assert_balance!(evm_account2(), DAI, 0);
			assert_reserved_balance!(evm_account2(), DAI, UNITS);
			assert!(matches!(
				pallet_circuit_breaker::AssetLockdownState::<hydradx_runtime::Runtime>::get(DAI),
				Some(pallet_circuit_breaker::types::LockdownStatus::Locked(_))
			));
		});
	}

	#[test]
	fn burn_should_be_throttled_by_global_withdraw_limit() {
		TestNet::reset();

		Hydra::execute_with(|| {
			use hydradx_runtime::circuit_breaker::WithdrawCircuitBreaker;

			// use HDX so no price fixture is needed (it is the limiter's reference currency).
			assert_eq!(WithdrawCircuitBreaker::global_asset_category(HDX), None);
			assert_ok!(EVMAccounts::set_ntt_minter(
				hydradx_runtime::RuntimeOrigin::root(),
				HDX,
				minter()
			));
			assert_eq!(WithdrawCircuitBreaker::global_asset_category(HDX), None);
			assert_ok!(AssetRegistry::update(
				hydradx_runtime::RuntimeOrigin::root(),
				HDX,
				None,
				Some(AssetType::External),
				None,
				None,
				None,
				None,
				None,
				None,
			));
			assert_eq!(
				WithdrawCircuitBreaker::global_asset_category(HDX),
				Some(pallet_circuit_breaker::GlobalAssetCategory::External)
			);
			assert_ok!(Currencies::update_balance(
				hydradx_runtime::RuntimeOrigin::root(),
				minter_account(),
				HDX,
				(2_000 * UNITS) as i128,
			));
			assert_ok!(CircuitBreaker::set_global_withdraw_limit_params(
				hydradx_runtime::RuntimeOrigin::root(),
				pallet_circuit_breaker::types::GlobalWithdrawLimitParameters {
					limit: 1_000 * UNITS,
					window: primitives::constants::time::unix_time::DAY,
				},
			));
			let hdx_token = native_asset_ethereum_address();
			let balance_before = Currencies::free_balance(HDX, &minter_account());

			// within the egress budget
			assert_eq!(
				CurrencyPrecompile::execute(&mut burn_handle_for(hdx_token, minter(), 600 * UNITS)),
				empty_output()
			);

			// exceeding the budget: note_egress errors, the withdraw fails, the burn reverts.
			// Executed through the real runner (not MockHandle) because the revert relies on
			// the EVM call-frame storage transaction to roll the withdraw back.
			let burn_data = EvmDataWriter::new_with_selector(Function::Burn)
				.write(U256::from(500 * UNITS))
				.build();
			let info = <hydradx_runtime::Runtime as pallet_evm::Config>::Runner::call(
				minter(),
				hdx_token,
				burn_data,
				U256::zero(),
				1_000_000u64,
				None,
				None,
				None,
				Default::default(),
				Default::default(),
				false,
				true,
				None,
				None,
				<hydradx_runtime::Runtime as pallet_evm::Config>::config(),
			)
			.expect("runner call should execute");
			assert!(matches!(info.exit_reason, fp_evm::ExitReason::Revert(_)));
			assert_balance!(minter_account(), HDX, balance_before - 600 * UNITS);

			// smaller burn still fits under the remaining budget
			assert_eq!(
				CurrencyPrecompile::execute(&mut burn_handle_for(hdx_token, minter(), 300 * UNITS)),
				empty_output()
			);

			assert_ok!(EVMAccounts::clear_ntt_minter(
				hydradx_runtime::RuntimeOrigin::root(),
				HDX
			));
			assert_eq!(
				WithdrawCircuitBreaker::global_asset_category(HDX),
				Some(pallet_circuit_breaker::GlobalAssetCategory::External)
			);
		});
	}
}

mod chainlink_precompile {
	use super::*;
	use ethabi::ethereum_types::{U128, U256};
	use fp_evm::PrecompileFailure;
	use frame_support::assert_ok;
	use frame_support::sp_runtime::{FixedPointNumber, FixedU128};
	use hex_literal::hex;
	use hydra_dx_math::support::rational::{round_to_rational, Rounding};
	use hydradx_runtime::evm::precompiles::chainlink_adapter;
	use hydradx_runtime::evm::Executor;
	use hydradx_runtime::{
		evm::precompiles::chainlink_adapter::{encode_oracle_address, AggregatorInterface, ChainlinkOraclePrecompile},
		EmaOracle, Inspect, Router, Runtime,
	};
	use hydradx_traits::evm::CallContext;
	use hydradx_traits::evm::EVM;
	use hydradx_traits::router::{PoolType, Trade};
	use hydradx_traits::{router::AssetPair, AggregatedPriceOracle, OraclePeriod};
	use pallet_ema_oracle::Price;
	use pallet_lbp::AssetId;
	use primitives::constants::chain::{GIGAHDX_SOURCE, OMNIPOOL_SOURCE, XYK_SOURCE};
	use primitives::EvmAddress;

	fn assert_prices_are_same(ema_price: Price, precompile_price: U256, asset_a_decimals: u8, asset_b_decimals: u8) {
		// EMA price does not take into account decimals of the asset. Adjust the price accordingly.
		let decimals_diff = U128::from(asset_a_decimals.abs_diff(asset_b_decimals));
		let adjusted_price = match asset_a_decimals.cmp(&asset_b_decimals) {
			Ordering::Greater => {
				let nominator = U256::from(ema_price.n);
				let denominator = U128::full_mul(ema_price.d.into(), U128::from(10u128).pow(decimals_diff));

				round_to_rational((nominator, denominator), Rounding::Nearest).into()
			}
			Ordering::Less => {
				let nominator = U128::full_mul(ema_price.n.into(), U128::from(10u128).pow(decimals_diff));
				let denominator = U256::from(ema_price.d);

				round_to_rational((nominator, denominator), Rounding::Nearest).into()
			}
			Ordering::Equal => ema_price,
		};

		let decimals = 8u32;
		let fixed_price_int = FixedU128::checked_from_rational(adjusted_price.n, adjusted_price.d)
			.unwrap()
			.checked_mul_int(10_u128.pow(decimals))
			.unwrap();

		pretty_assertions::assert_eq!(fixed_price_int, precompile_price.as_u128());
	}

	#[test]
	fn chainlink_precompile_get_answer_should_work_with_omnipool_source() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			hydradx_run_to_next_block();

			init_omnipool();

			let token_price = FixedU128::from_inner(25_650_000_000_000_000_000);

			assert_ok!(Omnipool::add_token(
				RuntimeOrigin::root(),
				DOT,
				token_price,
				Permill::from_percent(100),
				AccountId::from(BOB),
			));

			assert_ok!(Omnipool::sell(
				RuntimeOrigin::signed(ALICE.into()),
				HDX,
				DOT,
				5 * UNITS,
				0,
			));

			hydradx_run_to_next_block();

			let hdx_price = EmaOracle::get_price(HDX, LRNA, OraclePeriod::Short, OMNIPOOL_SOURCE)
				.unwrap()
				.0;
			let dot_price = EmaOracle::get_price(DOT, LRNA, OraclePeriod::Short, OMNIPOOL_SOURCE)
				.unwrap()
				.0;
			let ema_price = Price {
				n: hdx_price.n.checked_mul(dot_price.d).unwrap(),
				d: hdx_price.d.checked_mul(dot_price.n).unwrap(),
			};

			let data = EvmDataWriter::new_with_selector(AggregatorInterface::GetAnswer).build();

			let oracle_ethereum_address = encode_oracle_address(HDX, DOT, OraclePeriod::Short, OMNIPOOL_SOURCE);

			let mut handle = MockHandle {
				input: data,
				context: Context {
					address: evm_address(),
					caller: oracle_ethereum_address,
					apparent_value: U256::from(0),
				},
				code_address: oracle_ethereum_address,
				is_static: true,
			};

			//Act
			let PrecompileOutput { output, exit_status } =
				ChainlinkOraclePrecompile::<Runtime>::execute(&mut handle).unwrap();

			//Assert
			pretty_assertions::assert_eq!(exit_status, ExitSucceed::Returned,);

			let asset_a_decimals = AssetRegistry::decimals(HDX).unwrap();
			let asset_b_decimals = AssetRegistry::decimals(DOT).unwrap();
			assert_prices_are_same(
				ema_price,
				U256::from_big_endian(&output),
				asset_a_decimals,
				asset_b_decimals,
			);
		});
	}

	#[test]
	fn chainlink_precompile_latest_answer_should_work_with_omnipool_source() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			hydradx_run_to_next_block();

			init_omnipool();

			let token_price = FixedU128::from_inner(25_650_000_000_000_000_000);

			assert_ok!(Omnipool::add_token(
				RuntimeOrigin::root(),
				DOT,
				token_price,
				Permill::from_percent(100),
				AccountId::from(BOB),
			));

			assert_ok!(Omnipool::sell(
				RuntimeOrigin::signed(ALICE.into()),
				HDX,
				DOT,
				5 * UNITS,
				0,
			));

			hydradx_run_to_next_block();

			let hdx_price = EmaOracle::get_price(HDX, LRNA, OraclePeriod::Short, OMNIPOOL_SOURCE)
				.unwrap()
				.0;
			let dot_price = EmaOracle::get_price(DOT, LRNA, OraclePeriod::Short, OMNIPOOL_SOURCE)
				.unwrap()
				.0;
			let ema_price = Price {
				n: hdx_price.n.checked_mul(dot_price.d).unwrap(),
				d: hdx_price.d.checked_mul(dot_price.n).unwrap(),
			};

			let data = EvmDataWriter::new_with_selector(AggregatorInterface::LatestAnswer).build();

			let oracle_ethereum_address = encode_oracle_address(HDX, DOT, OraclePeriod::Short, OMNIPOOL_SOURCE);

			let mut handle = MockHandle {
				input: data,
				context: Context {
					address: evm_address(),
					caller: oracle_ethereum_address,
					apparent_value: U256::from(0),
				},
				code_address: oracle_ethereum_address,
				is_static: true,
			};

			//Act
			let PrecompileOutput { output, exit_status } =
				ChainlinkOraclePrecompile::<Runtime>::execute(&mut handle).unwrap();

			//Assert
			pretty_assertions::assert_eq!(exit_status, ExitSucceed::Returned,);

			let asset_a_decimals = AssetRegistry::decimals(HDX).unwrap();
			let asset_b_decimals = AssetRegistry::decimals(DOT).unwrap();
			assert_prices_are_same(
				ema_price,
				U256::from_big_endian(&output),
				asset_a_decimals,
				asset_b_decimals,
			);
		});
	}

	#[test]
	fn chainlink_precompile_get_answer_should_work_with_xyk_source() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			hydradx_run_to_next_block();

			assert_ok!(Currencies::update_balance(
				RuntimeOrigin::root(),
				ALICE.into(),
				DOT,
				200 * UNITS as i128,
			));

			assert_ok!(XYK::create_pool(
				RuntimeOrigin::signed(ALICE.into()),
				HDX,
				100 * UNITS,
				DOT,
				200 * UNITS,
			));

			assert_ok!(EmaOracle::add_oracle(RuntimeOrigin::root(), XYK_SOURCE, (HDX, DOT)));

			assert_ok!(XYK::buy(
				RuntimeOrigin::signed(ALICE.into()),
				HDX,
				DOT,
				2 * UNITS,
				200 * UNITS,
				false,
			));

			hydradx_run_to_next_block();

			let ema_price = EmaOracle::get_price(HDX, DOT, OraclePeriod::Short, XYK_SOURCE)
				.unwrap()
				.0;

			let data = EvmDataWriter::new_with_selector(AggregatorInterface::GetAnswer).build();

			let oracle_ethereum_address = encode_oracle_address(HDX, DOT, OraclePeriod::Short, XYK_SOURCE);

			let mut handle = MockHandle {
				input: data,
				context: Context {
					address: evm_address(),
					caller: oracle_ethereum_address,
					apparent_value: U256::from(0),
				},
				code_address: oracle_ethereum_address,
				is_static: true,
			};

			//Act
			let PrecompileOutput { output, exit_status } =
				ChainlinkOraclePrecompile::<Runtime>::execute(&mut handle).unwrap();

			//Assert
			pretty_assertions::assert_eq!(exit_status, ExitSucceed::Returned,);

			let asset_a_decimals = AssetRegistry::decimals(HDX).unwrap();
			let asset_b_decimals = AssetRegistry::decimals(DOT).unwrap();
			assert_prices_are_same(
				ema_price,
				U256::from_big_endian(&output),
				asset_a_decimals,
				asset_b_decimals,
			);
		});
	}

	#[test]
	fn chainlink_precompile_latest_answer_should_work_with_xyk_source() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			hydradx_run_to_next_block();

			assert_ok!(Currencies::update_balance(
				RuntimeOrigin::root(),
				ALICE.into(),
				DOT,
				200 * UNITS as i128,
			));

			assert_ok!(XYK::create_pool(
				RuntimeOrigin::signed(ALICE.into()),
				HDX,
				100 * UNITS,
				DOT,
				200 * UNITS,
			));

			assert_ok!(EmaOracle::add_oracle(RuntimeOrigin::root(), XYK_SOURCE, (HDX, DOT)));

			assert_ok!(XYK::buy(
				RuntimeOrigin::signed(ALICE.into()),
				HDX,
				DOT,
				2 * UNITS,
				200 * UNITS,
				false,
			));

			hydradx_run_to_next_block();

			let ema_price = EmaOracle::get_price(HDX, DOT, OraclePeriod::Short, XYK_SOURCE)
				.unwrap()
				.0;

			let data = EvmDataWriter::new_with_selector(AggregatorInterface::LatestAnswer).build();

			let oracle_ethereum_address = encode_oracle_address(HDX, DOT, OraclePeriod::Short, XYK_SOURCE);

			let mut handle = MockHandle {
				input: data,
				context: Context {
					address: evm_address(),
					caller: oracle_ethereum_address,
					apparent_value: U256::from(0),
				},
				code_address: oracle_ethereum_address,
				is_static: true,
			};

			//Act
			let PrecompileOutput { output, exit_status } =
				ChainlinkOraclePrecompile::<Runtime>::execute(&mut handle).unwrap();

			//Assert
			pretty_assertions::assert_eq!(exit_status, ExitSucceed::Returned,);

			let asset_a_decimals = AssetRegistry::decimals(HDX).unwrap();
			let asset_b_decimals = AssetRegistry::decimals(DOT).unwrap();
			assert_prices_are_same(
				ema_price,
				U256::from_big_endian(&output),
				asset_a_decimals,
				asset_b_decimals,
			);
		});
	}

	#[test]
	fn chainlink_precompile_get_answer_should_work_with_routed_pair() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			hydradx_run_to_next_block();

			assert_ok!(Currencies::update_balance(
				RuntimeOrigin::root(),
				ALICE.into(),
				DOT,
				200 * UNITS as i128,
			));

			assert_ok!(Currencies::update_balance(
				RuntimeOrigin::root(),
				ALICE.into(),
				DAI,
				200 * UNITS as i128,
			));

			assert_ok!(XYK::create_pool(
				RuntimeOrigin::signed(ALICE.into()),
				HDX,
				100 * UNITS,
				DAI,
				200 * UNITS,
			));

			assert_ok!(XYK::create_pool(
				RuntimeOrigin::signed(ALICE.into()),
				DAI,
				100 * UNITS,
				DOT,
				300 * UNITS,
			));

			assert_ok!(EmaOracle::add_oracle(RuntimeOrigin::root(), XYK_SOURCE, (HDX, DAI)));
			assert_ok!(EmaOracle::add_oracle(RuntimeOrigin::root(), XYK_SOURCE, (DAI, DOT)));

			assert_ok!(XYK::buy(
				RuntimeOrigin::signed(ALICE.into()),
				HDX,
				DAI,
				2 * UNITS,
				200 * UNITS,
				false,
			));
			assert_ok!(XYK::buy(
				RuntimeOrigin::signed(ALICE.into()),
				DAI,
				DOT,
				2 * UNITS,
				200 * UNITS,
				false,
			));

			// set route
			let route = vec![
				Trade {
					pool: PoolType::XYK,
					asset_in: HDX,
					asset_out: DAI,
				},
				Trade {
					pool: PoolType::XYK,
					asset_in: DAI,
					asset_out: DOT,
				},
			];

			hydradx_run_to_next_block();

			assert_ok!(Router::set_route(
				RuntimeOrigin::signed(ALICE.into()),
				AssetPair::new(HDX, DOT),
				route.try_into().unwrap()
			));

			let dai_price = EmaOracle::get_price(HDX, DAI, OraclePeriod::Short, XYK_SOURCE)
				.unwrap()
				.0;
			let dot_price = EmaOracle::get_price(DAI, DOT, OraclePeriod::Short, XYK_SOURCE)
				.unwrap()
				.0;
			let ema_price = Price {
				n: dai_price.n.checked_mul(dot_price.n).unwrap(),
				d: dai_price.d.checked_mul(dot_price.d).unwrap(),
			};

			let data = EvmDataWriter::new_with_selector(AggregatorInterface::GetAnswer).build();

			let oracle_ethereum_address = encode_oracle_address(HDX, DOT, OraclePeriod::Short, [0; 8]);

			let mut handle = MockHandle {
				input: data,
				context: Context {
					address: evm_address(),
					caller: oracle_ethereum_address,
					apparent_value: U256::from(0),
				},
				code_address: oracle_ethereum_address,
				is_static: true,
			};

			//Act
			let PrecompileOutput { output, exit_status } =
				ChainlinkOraclePrecompile::<Runtime>::execute(&mut handle).unwrap();

			//Assert
			pretty_assertions::assert_eq!(exit_status, ExitSucceed::Returned,);

			let asset_a_decimals = AssetRegistry::decimals(HDX).unwrap();
			let asset_b_decimals = AssetRegistry::decimals(DOT).unwrap();
			assert_prices_are_same(
				ema_price,
				U256::from_big_endian(&output),
				asset_a_decimals,
				asset_b_decimals,
			);
		});
	}

	#[test]
	fn chainlink_precompile_latest_answer_should_work_with_routed_pair() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			hydradx_run_to_next_block();

			assert_ok!(Currencies::update_balance(
				RuntimeOrigin::root(),
				ALICE.into(),
				DOT,
				200 * UNITS as i128,
			));

			assert_ok!(Currencies::update_balance(
				RuntimeOrigin::root(),
				ALICE.into(),
				DAI,
				200 * UNITS as i128,
			));

			assert_ok!(XYK::create_pool(
				RuntimeOrigin::signed(ALICE.into()),
				HDX,
				100 * UNITS,
				DAI,
				200 * UNITS,
			));

			assert_ok!(XYK::create_pool(
				RuntimeOrigin::signed(ALICE.into()),
				DAI,
				100 * UNITS,
				DOT,
				300 * UNITS,
			));

			assert_ok!(EmaOracle::add_oracle(RuntimeOrigin::root(), XYK_SOURCE, (HDX, DAI)));
			assert_ok!(EmaOracle::add_oracle(RuntimeOrigin::root(), XYK_SOURCE, (DAI, DOT)));

			assert_ok!(XYK::buy(
				RuntimeOrigin::signed(ALICE.into()),
				HDX,
				DAI,
				2 * UNITS,
				200 * UNITS,
				false,
			));
			assert_ok!(XYK::buy(
				RuntimeOrigin::signed(ALICE.into()),
				DAI,
				DOT,
				2 * UNITS,
				200 * UNITS,
				false,
			));

			// set route
			let route = vec![
				Trade {
					pool: PoolType::XYK,
					asset_in: HDX,
					asset_out: DAI,
				},
				Trade {
					pool: PoolType::XYK,
					asset_in: DAI,
					asset_out: DOT,
				},
			];

			hydradx_run_to_next_block();

			assert_ok!(Router::set_route(
				RuntimeOrigin::signed(ALICE.into()),
				AssetPair::new(HDX, DOT),
				route.try_into().unwrap()
			));

			let dai_price = EmaOracle::get_price(HDX, DAI, OraclePeriod::Short, XYK_SOURCE)
				.unwrap()
				.0;
			let dot_price = EmaOracle::get_price(DAI, DOT, OraclePeriod::Short, XYK_SOURCE)
				.unwrap()
				.0;
			let ema_price = Price {
				n: dai_price.n.checked_mul(dot_price.n).unwrap(),
				d: dai_price.d.checked_mul(dot_price.d).unwrap(),
			};

			let data = EvmDataWriter::new_with_selector(AggregatorInterface::LatestAnswer).build();

			let oracle_ethereum_address = encode_oracle_address(HDX, DOT, OraclePeriod::Short, [0; 8]);

			let mut handle = MockHandle {
				input: data,
				context: Context {
					address: evm_address(),
					caller: oracle_ethereum_address,
					apparent_value: U256::from(0),
				},
				code_address: oracle_ethereum_address,
				is_static: true,
			};

			//Act
			let PrecompileOutput { output, exit_status } =
				ChainlinkOraclePrecompile::<Runtime>::execute(&mut handle).unwrap();

			//Assert
			pretty_assertions::assert_eq!(exit_status, ExitSucceed::Returned,);

			let asset_a_decimals = AssetRegistry::decimals(HDX).unwrap();
			let asset_b_decimals = AssetRegistry::decimals(DOT).unwrap();
			assert_prices_are_same(
				ema_price,
				U256::from_big_endian(&output),
				asset_a_decimals,
				asset_b_decimals,
			);
		});
	}

	#[test]
	fn chainlink_precompile_should_return_error_when_oracle_not_available() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			assert!(EmaOracle::get_price(HDX, DOT, OraclePeriod::Short, XYK_SOURCE).is_err());

			let data = EvmDataWriter::new_with_selector(AggregatorInterface::GetAnswer).build();

			let oracle_ethereum_address = encode_oracle_address(HDX, DOT, OraclePeriod::Short, XYK_SOURCE);

			let mut handle = MockHandle {
				input: data,
				context: Context {
					address: evm_address(),
					caller: oracle_ethereum_address,
					apparent_value: U256::from(0),
				},
				code_address: oracle_ethereum_address,
				is_static: true,
			};

			//Act
			let result = ChainlinkOraclePrecompile::<Runtime>::execute(&mut handle);

			//Assert
			pretty_assertions::assert_eq!(
				result,
				Err(PrecompileFailure::Error {
					exit_status: ExitError::Other("Price not available".into()),
				})
			);
		});
	}

	#[test]
	fn chainlink_runtime_rpc_should_work() {
		use hydradx_runtime::evm::precompiles::chainlink_adapter::runtime_api::runtime_decl_for_chainlink_adapter_api::ChainlinkAdapterApiV1;

		TestNet::reset();

		Hydra::execute_with(|| {
			pretty_assertions::assert_eq!(
				Runtime::encode_oracle_address(4, 5, OraclePeriod::TenMinutes, OMNIPOOL_SOURCE),
				encode_oracle_address(4, 5, OraclePeriod::TenMinutes, OMNIPOOL_SOURCE)
			);

			pretty_assertions::assert_eq!(
				Runtime::decode_oracle_address(H160::from(hex!("000001026f6d6e69706f6f6c0000000400000005"))),
				chainlink_adapter::decode_oracle_address(H160::from(hex!("000001026f6d6e69706f6f6c0000000400000005")))
			);
		});
	}

	fn prices_should_be_comparable_with_dia(asset: AssetId, reference_oracle: EvmAddress) {
		TestNet::reset();
		// ./target/release/scraper save-storage --pallet AssetRegistry EmaOracle Router EVM --uri wss://rpc.hydradx.cloud --at 0x8c5aaf89eb976d1b1f9c12e517bf33bbc1f34c05b76811a288fd6e7912ff2bbc
		hydra_live_ext("evm-snapshot/router").execute_with(|| {
			let base = 10;
			let route = vec![
				Trade {
					pool: PoolType::Omnipool,
					asset_in: asset,
					asset_out: 102,
				},
				Trade {
					pool: PoolType::Stableswap(102),
					asset_in: 102,
					asset_out: base,
				},
			];
			assert_ok!(Router::force_insert_route(
				RuntimeOrigin::root(),
				AssetPair {
					asset_in: asset,
					asset_out: base
				},
				BoundedVec::truncate_from(route)
			));

			let input = EvmDataWriter::new_with_selector(AggregatorInterface::LatestAnswer).build();

			// kinda weird that asset order is reversed, would expect WBTC/USDT instead
			let address = encode_oracle_address(base, asset, OraclePeriod::TenMinutes, [0; 8]);
			let mut handle = MockHandle {
				input: input.clone(),
				context: Context {
					address,
					caller: Default::default(),
					apparent_value: Default::default(),
				},
				code_address: address,
				is_static: true,
			};
			let PrecompileOutput { output, .. } =
				ChainlinkOraclePrecompile::<hydradx_runtime::Runtime>::execute(&mut handle).unwrap();
			let precompile_price = U256::from_big_endian(output.as_slice());

			let call_result = Executor::<Runtime>::view(
				CallContext {
					contract: reference_oracle,
					sender: Default::default(),
					origin: Default::default(),
				},
				input,
				100_000,
			);
			let dia_price = U256::from_big_endian(call_result.value.as_slice());

			// Prices doesn't need to be exactly same, but comparable within 5%
			let tolerance = dia_price
				.checked_mul(5.into())
				.unwrap()
				.checked_div(100.into())
				.unwrap();
			let price_diff = dia_price.abs_diff(precompile_price);
			assert!(price_diff < tolerance);
		});
	}

	#[test]
	fn dot_price_should_be_comparable() {
		prices_should_be_comparable_with_dia(5, hex!["FBCa0A6dC5B74C042DF23025D99ef0F1fcAC6702"].into())
		// 336479050
	}

	#[test]
	fn bitcoin_price_should_be_comparable() {
		prices_should_be_comparable_with_dia(19, hex!["eDD9A7C47A9F91a0F2db93978A88844167B4a04f"].into())
	}

	#[test]
	fn chainlink_decimasl_should_return_8() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			let data = EvmDataWriter::new_with_selector(AggregatorInterface::Decimals).build();

			let oracle_ethereum_address = encode_oracle_address(HDX, DOT, OraclePeriod::Short, OMNIPOOL_SOURCE);

			let mut handle = MockHandle {
				input: data,
				context: Context {
					address: evm_address(),
					caller: oracle_ethereum_address,
					apparent_value: U256::from(0),
				},
				code_address: oracle_ethereum_address,
				is_static: true,
			};

			//Act
			let PrecompileOutput { output, exit_status } =
				ChainlinkOraclePrecompile::<Runtime>::execute(&mut handle).unwrap();

			//Assert
			pretty_assertions::assert_eq!(exit_status, ExitSucceed::Returned,);

			let expected_decimals: u8 = 8;
			let r: u8 = U256::from_big_endian(output.as_slice()).try_into().unwrap();
			pretty_assertions::assert_eq!(r, expected_decimals);
		});
	}

	const STHDX: AssetId = 670;
	const HDX_ID: AssetId = 0;

	fn register_st_hdx() {
		if hydradx_runtime::AssetRegistry::decimals(STHDX).is_some() {
			return;
		}
		assert_ok!(hydradx_runtime::AssetRegistry::register(
			RuntimeOrigin::root(),
			Some(STHDX),
			Some(b"stHDX".to_vec().try_into().unwrap()),
			pallet_asset_registry::AssetType::Token,
			Some(1u128),
			Some(b"stHDX".to_vec().try_into().unwrap()),
			Some(12u8),
			None,
			None,
			true,
		));
	}

	fn seed_gigapot_and_supply(gigapot_hdx: Balance, st_hdx_supply: Balance) {
		// `total_gigahdx_supply` reads orml-tokens issuance directly.
		orml_tokens::TotalIssuance::<Runtime>::set(STHDX, st_hdx_supply);
		let gigapot = pallet_gigahdx::Pallet::<Runtime>::gigapot_account_id();
		assert_ok!(Balances::force_set_balance(RuntimeOrigin::root(), gigapot, gigapot_hdx,));
	}

	fn chainlink_latest_answer(address: EvmAddress) -> U256 {
		let data = EvmDataWriter::new_with_selector(AggregatorInterface::LatestAnswer).build();
		let mut handle = MockHandle {
			input: data,
			context: Context {
				address: evm_address(),
				caller: address,
				apparent_value: U256::from(0),
			},
			code_address: address,
			is_static: true,
		};
		let PrecompileOutput { output, exit_status } =
			ChainlinkOraclePrecompile::<Runtime>::execute(&mut handle).unwrap();
		pretty_assertions::assert_eq!(exit_status, ExitSucceed::Returned);
		U256::from_big_endian(&output)
	}

	#[test]
	fn chainlink_precompile_should_return_gigahdx_exchange_rate_when_source_is_gigahdx() {
		TestNet::reset();

		Hydra::execute_with(|| {
			register_st_hdx();
			// 110 HDX in gigapot, 100 stHDX issued ⇒ rate = 1.1.
			seed_gigapot_and_supply(110 * UNITS, 100 * UNITS);

			pretty_assertions::assert_eq!(
				pallet_gigahdx::Pallet::<Runtime>::exchange_rate().cmp(&hydra_dx_math::ratio::Ratio::new(11, 10)),
				std::cmp::Ordering::Equal
			);

			let address = encode_oracle_address(STHDX, HDX_ID, OraclePeriod::TenMinutes, GIGAHDX_SOURCE);

			// Pin the canonical mainnet feed address.
			pretty_assertions::assert_eq!(
				address,
				EvmAddress::from(hex!("0000010267696761686478730000029e00000000"))
			);

			pretty_assertions::assert_eq!(chainlink_latest_answer(address), U256::from(110_000_000u128));
		});
	}

	#[test]
	fn chainlink_precompile_should_floor_at_one_when_gigahdx_reserves_drained() {
		TestNet::reset();

		Hydra::execute_with(|| {
			register_st_hdx();
			// Full drain: native rate would be 0 — pallet floor must clamp to 1.0.
			seed_gigapot_and_supply(0, 100 * UNITS);

			pretty_assertions::assert_eq!(
				pallet_gigahdx::Pallet::<Runtime>::exchange_rate().cmp(&hydra_dx_math::ratio::Ratio::one()),
				std::cmp::Ordering::Equal
			);

			let address = encode_oracle_address(STHDX, HDX_ID, OraclePeriod::TenMinutes, GIGAHDX_SOURCE);

			pretty_assertions::assert_eq!(chainlink_latest_answer(address), U256::from(100_000_000u128));
		});
	}

	#[test]
	fn chainlink_precompile_should_floor_at_one_when_gigahdx_partially_drained() {
		TestNet::reset();

		Hydra::execute_with(|| {
			register_st_hdx();
			// Partial drain: native rate would be 0.5 — clamp must hit 1.0, not 50_000_000.
			seed_gigapot_and_supply(50 * UNITS, 100 * UNITS);

			pretty_assertions::assert_eq!(
				pallet_gigahdx::Pallet::<Runtime>::exchange_rate().cmp(&hydra_dx_math::ratio::Ratio::one()),
				std::cmp::Ordering::Equal
			);

			let address = encode_oracle_address(STHDX, HDX_ID, OraclePeriod::TenMinutes, GIGAHDX_SOURCE);

			pretty_assertions::assert_eq!(chainlink_latest_answer(address), U256::from(100_000_000u128));
		});
	}
}

mod contract_deployment {
	use super::*;
	use frame_support::assert_noop;
	use pretty_assertions::assert_eq;

	#[test]
	fn create_contract_from_runtime_rpc_should_be_rejected_if_address_is_not_whitelisted() {
		TestNet::reset();

		Hydra::execute_with(|| {
			assert_noop!(
				hydradx_runtime::Runtime::create(
					evm_address(),
					vec![0, 1, 1, 0],
					U256::zero(),
					U256::from(100000u64),
					None,
					None,
					None,
					false,
					None,
					None,
				),
				pallet_evm_accounts::Error::<hydradx_runtime::Runtime>::AddressNotWhitelisted
			);
		});
	}

	#[test]
	fn create_contract_from_runtime_rpc_should_be_accepted_if_address_is_whitelisted() {
		TestNet::reset();

		Hydra::execute_with(|| {
			let evm_address = EVMAccounts::evm_address(&Into::<AccountId>::into(ALICE));
			assert_ok!(EVMAccounts::add_contract_deployer(RuntimeOrigin::root(), evm_address));

			assert_ok!(hydradx_runtime::Runtime::create(
				evm_address,
				vec![0, 1, 1, 0],
				U256::zero(),
				U256::from(100000u64),
				None,
				None,
				None,
				false,
				None,
				None,
			));
		});
	}

	use crate::erc20::deployer;
	use crate::utils::accounts::{alith_evm_address, alith_secret_key};
	use crate::utils::contracts::{deploy_contract, get_contract_bytecode};
	use ethereum::{
		eip2930::TransactionSignature, EIP1559Transaction, EIP1559TransactionMessage, TransactionAction, TransactionV2,
	};
	use sp_runtime::transaction_validity::{InvalidTransaction, TransactionValidityError};

	fn fund_alith() {
		assert_ok!(hydradx_runtime::Currencies::update_balance(
			RuntimeOrigin::root(),
			crate::utils::accounts::alith_evm_account(),
			WETH,
			to_ether(100) as i128,
		));
	}

	fn submit_raw_eth_tx(
		action: TransactionAction,
		input: Vec<u8>,
		gas_limit: u64,
	) -> sp_runtime::ApplyExtrinsicResult {
		let nonce = hydradx_runtime::evm::EvmNonceProvider::get_nonce(alith_evm_address());
		let (base_gas_price, _) = hydradx_runtime::DynamicEvmFee::min_gas_price();
		let chain_id = <hydradx_runtime::Runtime as pallet_evm::Config>::ChainId::get();

		let tx_msg = EIP1559TransactionMessage {
			chain_id,
			nonce,
			max_priority_fee_per_gas: base_gas_price,
			max_fee_per_gas: base_gas_price * 10,
			gas_limit: gas_limit.into(),
			action,
			value: U256::zero(),
			input: input.clone(),
			access_list: vec![],
		};

		let secret_key = SecretKey::parse(&alith_secret_key()).expect("valid secret key");
		let mut hash_bytes = [0u8; 32];
		hash_bytes.copy_from_slice(&tx_msg.hash().0);
		let (rs, v) = sign(&Message::parse(&hash_bytes), &secret_key);
		let signature = TransactionSignature::new(v.serialize() != 0, H256::from(rs.r.b32()), H256::from(rs.s.b32()))
			.expect("valid signature");

		let transaction = TransactionV2::EIP1559(EIP1559Transaction {
			chain_id,
			nonce,
			max_priority_fee_per_gas: base_gas_price,
			max_fee_per_gas: base_gas_price * 10,
			gas_limit: gas_limit.into(),
			action,
			value: U256::zero(),
			input,
			access_list: vec![],
			signature,
		});

		let call = RuntimeCall::Ethereum(pallet_ethereum::Call::transact {
			transaction: transaction.into(),
		});
		hydradx_runtime::Executive::apply_extrinsic(hydradx_runtime::HydraUncheckedExtrinsic::new_bare(call))
	}

	/// address emitted by the last `Deployed(address)` log of the given contract
	fn last_deployed_log(from: EvmAddress) -> Option<EvmAddress> {
		System::events().iter().rev().find_map(|r| match &r.event {
			hydradx_runtime::RuntimeEvent::EVM(pallet_evm::Event::Log { log })
				if log.address == from && log.data.len() == 32 =>
			{
				Some(EvmAddress::from_slice(&log.data[12..32]))
			}
			_ => None,
		})
	}

	fn executed_ok() -> bool {
		System::events().iter().rev().any(|r| {
			matches!(
				&r.event,
				hydradx_runtime::RuntimeEvent::Ethereum(pallet_ethereum::Event::Executed {
					exit_reason: pallet_evm::ExitReason::Succeed(_),
					..
				})
			)
		})
	}

	// the whitelist must hold on the path a real wallet uses
	#[test]
	fn create_contract_from_ethereum_transact_should_be_rejected_if_address_is_not_whitelisted() {
		TestNet::reset();

		Hydra::execute_with(|| {
			init_omnipool_with_oracle_for_block_10();
			fund_alith();
			assert!(!EVMAccounts::can_deploy_contracts(alith_evm_address()));

			let res = submit_raw_eth_tx(
				TransactionAction::Create,
				get_contract_bytecode("ContractFactory"),
				5_000_000,
			);

			assert_eq!(
				res,
				Err(TransactionValidityError::Invalid(InvalidTransaction::BadSigner))
			);
			assert!(!executed_ok());
		});
	}

	#[test]
	fn create_contract_from_ethereum_transact_should_be_accepted_if_address_is_whitelisted() {
		TestNet::reset();

		Hydra::execute_with(|| {
			init_omnipool_with_oracle_for_block_10();
			fund_alith();
			assert_ok!(EVMAccounts::add_contract_deployer(
				RuntimeOrigin::root(),
				alith_evm_address()
			));

			let res = submit_raw_eth_tx(
				TransactionAction::Create,
				get_contract_bytecode("ContractFactory"),
				5_000_000,
			);

			assert_ok!(res.unwrap());
			assert!(executed_ok());
		});
	}

	// only top-level creates are gated; inner CREATE/CREATE2 stays open
	#[test]
	fn factory_should_still_deploy_contracts_when_caller_is_not_whitelisted() {
		TestNet::reset();

		Hydra::execute_with(|| {
			init_omnipool_with_oracle_for_block_10();
			fund_alith();

			let factory = deploy_contract("ContractFactory", deployer());
			// neither the factory nor the caller may deploy at the top level
			assert!(!EVMAccounts::can_deploy_contracts(factory));
			assert!(!EVMAccounts::can_deploy_contracts(alith_evm_address()));

			let mut input = ethabi::short_signature("create", &[ethabi::ParamType::Uint(256)]).to_vec();
			input.extend(ethabi::encode(&[ethabi::Token::Uint(42u64.into())]));

			assert_ok!(submit_raw_eth_tx(TransactionAction::Call(factory), input, 3_000_000).unwrap());
			assert!(executed_ok());

			let child = last_deployed_log(factory).expect("factory should have emitted Deployed");
			assert!(!hydradx_runtime::Runtime::account_code_at(child).is_empty());
		});
	}

	#[test]
	fn factory_should_still_deploy_contracts_via_create2_when_caller_is_not_whitelisted() {
		TestNet::reset();

		Hydra::execute_with(|| {
			init_omnipool_with_oracle_for_block_10();
			fund_alith();

			let factory = deploy_contract("ContractFactory", deployer());
			assert!(!EVMAccounts::can_deploy_contracts(factory));
			assert!(!EVMAccounts::can_deploy_contracts(alith_evm_address()));

			let mut input = ethabi::short_signature(
				"create2",
				&[ethabi::ParamType::Uint(256), ethabi::ParamType::FixedBytes(32)],
			)
			.to_vec();
			input.extend(ethabi::encode(&[
				ethabi::Token::Uint(42u64.into()),
				ethabi::Token::FixedBytes([7u8; 32].to_vec()),
			]));

			assert_ok!(submit_raw_eth_tx(TransactionAction::Call(factory), input, 3_000_000).unwrap());
			assert!(executed_ok());

			let child = last_deployed_log(factory).expect("factory should have emitted Deployed");
			assert!(!hydradx_runtime::Runtime::account_code_at(child).is_empty());
		});
	}
}

// real EVM call, not MockHandle: only that path unwinds storage on revert
mod currency_precompile_overdraw {
	use super::*;
	use pretty_assertions::assert_eq;

	fn call_precompile(from: EvmAddress, data: Vec<u8>) -> pallet_evm::ExitReason {
		hydradx_runtime::Runtime::call(
			from,
			native_asset_ethereum_address(),
			data,
			U256::zero(),
			U256::from(500_000u64),
			None,
			None,
			None,
			false,
			None,
			None,
		)
		.unwrap()
		.exit_reason
	}

	fn allowance_of(owner: EvmAddress, spender: EvmAddress) -> Balance {
		pallet_evm_accounts::Pallet::<hydradx_runtime::Runtime>::get_allowance(HDX, owner, spender)
	}

	fn fund(who: AccountId, amount: Balance) {
		assert_ok!(Currencies::update_balance(
			RuntimeOrigin::root(),
			who,
			HDX,
			amount as i128,
		));
	}

	#[test]
	fn transfer_should_not_overdraw() {
		TestNet::reset();

		Hydra::execute_with(|| {
			fund(evm_account(), 100 * UNITS);
			let before = Currencies::free_balance(HDX, &evm_account());
			let recipient_before = Currencies::free_balance(HDX, &evm_account2());

			let data = EvmDataWriter::new_with_selector(Function::Transfer)
				.write(Address::from(evm_address2()))
				.write(U256::from(1_000u128 * UNITS))
				.build();

			assert!(matches!(
				call_precompile(evm_address(), data),
				pallet_evm::ExitReason::Revert(_)
			));

			assert_eq!(Currencies::free_balance(HDX, &evm_account()), before);
			assert_eq!(Currencies::free_balance(HDX, &evm_account2()), recipient_before);
		});
	}

	// allowance is decremented before the transfer, so a revert must give it back
	#[test]
	fn failed_transfer_from_should_not_consume_allowance() {
		TestNet::reset();

		Hydra::execute_with(|| {
			let owner = evm_address();
			let spender = evm_address2();
			fund(evm_account(), 100 * UNITS);

			let approve = EvmDataWriter::new_with_selector(Function::Approve)
				.write(Address::from(spender))
				.write(U256::from(1_000u128 * UNITS))
				.build();
			assert!(matches!(
				call_precompile(owner, approve),
				pallet_evm::ExitReason::Succeed(_)
			));
			assert_eq!(allowance_of(owner, spender), 1_000 * UNITS);

			let owner_before = Currencies::free_balance(HDX, &evm_account());

			// allowance is sufficient, the balance is not
			let data = EvmDataWriter::new_with_selector(Function::TransferFrom)
				.write(Address::from(owner))
				.write(Address::from(spender))
				.write(U256::from(1_000u128 * UNITS))
				.build();

			assert!(matches!(
				call_precompile(spender, data),
				pallet_evm::ExitReason::Revert(_)
			));

			assert_eq!(Currencies::free_balance(HDX, &evm_account()), owner_before);
			assert_eq!(
				allowance_of(owner, spender),
				1_000 * UNITS,
				"allowance must survive a reverted transferFrom"
			);
		});
	}

	#[test]
	fn transfer_from_should_reject_amount_above_allowance() {
		TestNet::reset();

		Hydra::execute_with(|| {
			let owner = evm_address();
			let spender = evm_address2();
			fund(evm_account(), 100 * UNITS);

			let approve = EvmDataWriter::new_with_selector(Function::Approve)
				.write(Address::from(spender))
				.write(U256::from(10u128 * UNITS))
				.build();
			assert!(matches!(
				call_precompile(owner, approve),
				pallet_evm::ExitReason::Succeed(_)
			));

			let data = EvmDataWriter::new_with_selector(Function::TransferFrom)
				.write(Address::from(owner))
				.write(Address::from(spender))
				.write(U256::from(50u128 * UNITS))
				.build();

			assert!(matches!(
				call_precompile(spender, data),
				pallet_evm::ExitReason::Revert(_)
			));
			assert_eq!(allowance_of(owner, spender), 10 * UNITS);
		});
	}

	// control: proves the test above isn't passing vacuously
	#[test]
	fn successful_transfer_from_should_consume_allowance() {
		TestNet::reset();

		Hydra::execute_with(|| {
			let owner = evm_address();
			let spender = evm_address2();
			fund(evm_account(), 100 * UNITS);

			let approve = EvmDataWriter::new_with_selector(Function::Approve)
				.write(Address::from(spender))
				.write(U256::from(50u128 * UNITS))
				.build();
			assert!(matches!(
				call_precompile(owner, approve),
				pallet_evm::ExitReason::Succeed(_)
			));

			let data = EvmDataWriter::new_with_selector(Function::TransferFrom)
				.write(Address::from(owner))
				.write(Address::from(spender))
				.write(U256::from(20u128 * UNITS))
				.build();

			assert!(matches!(
				call_precompile(spender, data),
				pallet_evm::ExitReason::Succeed(_)
			));
			assert_eq!(allowance_of(owner, spender), 30 * UNITS);
		});
	}
}

// `is_precompile` must agree with `execute`, or the guard skips what it omits
mod precompile_delegatecall {
	use super::*;
	use crate::erc20::deployer;
	use crate::utils::contracts::deploy_contract;
	use hydradx_runtime::evm::precompiles::FLASH_LOAN_RECEIVER;

	// chainlink oracle range
	fn oracle_address() -> EvmAddress {
		EvmAddress::from(hex!("0000010000000000000000000000000000000001"))
	}

	fn probe(probe_contract: EvmAddress, method: &str, target: EvmAddress) -> (bool, Vec<u8>) {
		let mut data =
			ethabi::short_signature(method, &[ethabi::ParamType::Address, ethabi::ParamType::Bytes]).to_vec();
		data.extend(ethabi::encode(&[
			ethabi::Token::Address(target),
			ethabi::Token::Bytes(vec![0u8; 4]),
		]));

		let info = hydradx_runtime::Runtime::call(
			deployer(),
			probe_contract,
			data,
			U256::zero(),
			U256::from(1_000_000u64),
			None,
			None,
			None,
			false,
			None,
			None,
		)
		.unwrap();

		let decoded = ethabi::decode(&[ethabi::ParamType::Bool, ethabi::ParamType::Bytes], &info.value)
			.expect("probe should return (bool,bytes)");
		let ok = decoded[0].clone().into_bool().unwrap();
		let ret = decoded[1].clone().into_bytes().unwrap();
		(ok, ret)
	}

	fn assert_delegatecall_blocked(target: EvmAddress, label: &str) {
		Hydra::execute_with(|| {
			let probe_contract = deploy_contract("DelegateProbe", deployer());
			let (ok, ret) = probe(probe_contract, "probeDelegate", target);

			assert!(!ok, "{label}: delegatecall should have reverted");
			assert!(
				String::from_utf8_lossy(&ret).contains("DELEGATECALL"),
				"{label}: expected the delegatecall guard, got {:?}",
				String::from_utf8_lossy(&ret)
			);
		});
	}

	#[test]
	fn dispatch_precompile_should_reject_delegatecall() {
		TestNet::reset();
		assert_delegatecall_blocked(DISPATCH_ADDR, "dispatch");
	}

	#[test]
	fn call_permit_precompile_should_reject_delegatecall() {
		TestNet::reset();
		assert_delegatecall_blocked(CALLPERMIT, "call-permit");
	}

	#[test]
	fn flash_loan_precompile_should_reject_delegatecall() {
		TestNet::reset();
		assert_delegatecall_blocked(FLASH_LOAN_RECEIVER, "flash-loan");
	}

	#[test]
	fn oracle_precompile_should_reject_delegatecall() {
		TestNet::reset();
		assert_delegatecall_blocked(oracle_address(), "oracle");
	}

	// ordinary CALLs must stay unaffected
	#[test]
	fn plain_call_to_precompile_should_not_hit_the_delegatecall_guard() {
		TestNet::reset();

		Hydra::execute_with(|| {
			let probe_contract = deploy_contract("DelegateProbe", deployer());
			for (target, label) in [
				(CALLPERMIT, "call-permit"),
				(FLASH_LOAN_RECEIVER, "flash-loan"),
				(oracle_address(), "oracle"),
			] {
				let (_, ret) = probe(probe_contract, "probeCall", target);
				assert!(
					!String::from_utf8_lossy(&ret).contains("DELEGATECALL"),
					"{label}: plain CALL must not be blocked by the delegatecall guard"
				);
			}
		});
	}
}

mod account_marking {
	use super::*;
	use frame_support::assert_ok;
	use pretty_assertions::assert_eq;

	#[test]
	fn account_should_be_marked_and_sufficients_inreased_on_first_evm_transaction() {
		TestNet::reset();

		Hydra::execute_with(|| {
			// Arrange
			let evm_address = EVMAccounts::evm_address(&Into::<AccountId>::into(ALICE));
			let account_id = EVMAccounts::account_id(evm_address);

			let initial_sufficients = frame_system::Pallet::<hydradx_runtime::Runtime>::sufficients(&account_id);

			assert_eq!(hydradx_runtime::EVMAccounts::marked_evm_accounts(&account_id), None);

			assert_ok!(hydradx_runtime::Currencies::update_balance(
				hydradx_runtime::RuntimeOrigin::root(),
				account_id.clone(),
				WETH,
				100000000 * UNITS as i128,
			));

			let data =
				hex!["4d0045544800d1820d45118d78d091e685490c674d7596e62d1f0000000000000000140000000f0000c16ff28623"]
					.to_vec();

			// Act
			assert_ok!(EVM::call(
				evm_signed_origin(evm_address),
				evm_address,
				DISPATCH_ADDR,
				data,
				U256::from(0),
				1000000,
				gas_price(),
				None,
				Some(U256::zero()),
				[].into(),
				vec![],
			));

			assert!(hydradx_runtime::EVMAccounts::marked_evm_accounts(&account_id).is_some());

			let final_sufficients = frame_system::Pallet::<hydradx_runtime::Runtime>::sufficients(&account_id);
			assert_eq!(final_sufficients, initial_sufficients + 1);
		});
	}

	#[test]
	fn marking_should_be_idempotent_across_multiple_transactions() {
		TestNet::reset();

		Hydra::execute_with(|| {
			// Arrange
			let evm_address = EVMAccounts::evm_address(&Into::<AccountId>::into(ALICE));
			let account_id = EVMAccounts::account_id(evm_address);

			assert_ok!(hydradx_runtime::Currencies::update_balance(
				hydradx_runtime::RuntimeOrigin::root(),
				account_id.clone(),
				WETH,
				1000 * UNITS as i128,
			));

			let data =
				hex!["4d0045544800d1820d45118d78d091e685490c674d7596e62d1f0000000000000000140000000f0000c16ff28623"]
					.to_vec();

			// Act - Execute first EVM transaction
			assert_ok!(EVM::call(
				evm_signed_origin(evm_address),
				evm_address,
				DISPATCH_ADDR,
				data.clone(),
				U256::from(0),
				1000000,
				gas_price(),
				None,
				Some(U256::zero()),
				[].into(),
				vec![],
			));

			let sufficients_after_first = frame_system::Pallet::<hydradx_runtime::Runtime>::sufficients(&account_id);

			// Execute second EVM transaction
			assert_ok!(EVM::call(
				evm_signed_origin(evm_address),
				evm_address,
				DISPATCH_ADDR,
				data.clone(),
				U256::from(0),
				1000000,
				gas_price(),
				None,
				Some(U256::from(1)),
				[].into(),
				vec![],
			));

			let sufficients_after_second = frame_system::Pallet::<hydradx_runtime::Runtime>::sufficients(&account_id);

			// Execute third EVM transaction
			assert_ok!(EVM::call(
				evm_signed_origin(evm_address),
				evm_address,
				DISPATCH_ADDR,
				data,
				U256::from(0),
				1000000,
				gas_price(),
				None,
				Some(U256::from(2)),
				[].into(),
				vec![],
			));

			let sufficients_after_third = frame_system::Pallet::<hydradx_runtime::Runtime>::sufficients(&account_id);

			// Assert - Sufficients should only increment once, not for each transaction
			assert_eq!(sufficients_after_first, sufficients_after_second);
			assert_eq!(sufficients_after_second, sufficients_after_third);

			// Account should still be marked
			assert!(hydradx_runtime::EVMAccounts::marked_evm_accounts(&account_id).is_some());
		});
	}

	#[test]
	fn multiple_different_accounts_can_be_marked_independently() {
		TestNet::reset();

		Hydra::execute_with(|| {
			// Arrange - Set up two different accounts
			let alice_evm_address = EVMAccounts::evm_address(&Into::<AccountId>::into(ALICE));
			let alice_account_id: AccountId = EVMAccounts::account_id(alice_evm_address);

			let bob_evm_address = EVMAccounts::evm_address(&Into::<AccountId>::into(BOB));
			let bob_account_id: AccountId = EVMAccounts::account_id(bob_evm_address);

			assert!(hydradx_runtime::EVMAccounts::marked_evm_accounts(&alice_account_id).is_none());
			assert!(hydradx_runtime::EVMAccounts::marked_evm_accounts(&bob_account_id).is_none());

			assert_ok!(hydradx_runtime::Currencies::update_balance(
				hydradx_runtime::RuntimeOrigin::root(),
				alice_account_id.clone(),
				WETH,
				100 * UNITS as i128,
			));

			assert_ok!(hydradx_runtime::Currencies::update_balance(
				hydradx_runtime::RuntimeOrigin::root(),
				bob_account_id.clone(),
				WETH,
				100 * UNITS as i128,
			));

			let data =
				hex!["4d0045544800d1820d45118d78d091e685490c674d7596e62d1f0000000000000000140000000f0000c16ff28623"]
					.to_vec();

			let alice_initial_sufficients =
				frame_system::Pallet::<hydradx_runtime::Runtime>::sufficients(&alice_account_id);
			let bob_initial_sufficients =
				frame_system::Pallet::<hydradx_runtime::Runtime>::sufficients(&bob_account_id);

			// Act
			assert_ok!(EVM::call(
				evm_signed_origin(alice_evm_address),
				alice_evm_address,
				DISPATCH_ADDR,
				data.clone(),
				U256::from(0),
				1000000,
				gas_price(),
				None,
				Some(U256::zero()),
				[].into(),
				vec![],
			));

			// Assert
			assert!(hydradx_runtime::EVMAccounts::marked_evm_accounts(&alice_account_id).is_some());
			assert!(hydradx_runtime::EVMAccounts::marked_evm_accounts(&bob_account_id).is_none());

			let alice_sufficients_after =
				frame_system::Pallet::<hydradx_runtime::Runtime>::sufficients(&alice_account_id);
			assert_eq!(alice_sufficients_after, alice_initial_sufficients + 1);

			// Act - Bob makes an EVM transaction
			assert_ok!(EVM::call(
				evm_signed_origin(bob_evm_address),
				bob_evm_address,
				DISPATCH_ADDR,
				data,
				U256::from(0),
				1000000,
				gas_price(),
				None,
				Some(U256::zero()),
				[].into(),
				vec![],
			));

			// Assert
			assert!(hydradx_runtime::EVMAccounts::marked_evm_accounts(&alice_account_id).is_some());
			assert!(hydradx_runtime::EVMAccounts::marked_evm_accounts(&bob_account_id).is_some());

			let bob_sufficients_after = frame_system::Pallet::<hydradx_runtime::Runtime>::sufficients(&bob_account_id);
			assert_eq!(bob_sufficients_after, bob_initial_sufficients + 1);

			let alice_sufficients_final =
				frame_system::Pallet::<hydradx_runtime::Runtime>::sufficients(&alice_account_id);
			assert_eq!(alice_sufficients_final, alice_sufficients_after);
		});
	}

	#[test]
	fn bound_account_should_not_be_marked_on_evm_transaction_because_only_truncated_evm_accounts_marked() {
		TestNet::reset();

		Hydra::execute_with(|| {
			// Arrange
			init_omnipool_with_oracle_for_block_10();
			let account_id: AccountId = Into::<AccountId>::into(ALICE);

			assert_ok!(EVMAccounts::bind_evm_address(hydradx_runtime::RuntimeOrigin::signed(
				account_id.clone()
			)));

			let evm_address = EVMAccounts::evm_address(&account_id);

			assert!(hydradx_runtime::EVMAccounts::marked_evm_accounts(&account_id).is_none());

			assert_ok!(hydradx_runtime::Currencies::update_balance(
				hydradx_runtime::RuntimeOrigin::root(),
				account_id.clone(),
				WETH,
				100000 * UNITS as i128,
			));

			let data =
				hex!["4d0045544800d1820d45118d78d091e685490c674d7596e62d1f0000000000000000140000000f0000c16ff28623"]
					.to_vec();

			let initial_sufficients = frame_system::Pallet::<hydradx_runtime::Runtime>::sufficients(&account_id);
			let (gas_price, _) = hydradx_runtime::DynamicEvmFee::min_gas_price();

			// Act
			assert_ok!(EVM::call(
				evm_signed_origin(evm_address),
				evm_address,
				DISPATCH_ADDR,
				data,
				U256::from(0),
				1000000,
				gas_price * 10,
				None,
				Some(U256::zero()),
				[].into(),
				vec![],
			));

			// Assert
			assert!(hydradx_runtime::EVMAccounts::marked_evm_accounts(&account_id).is_none());

			let final_sufficients = frame_system::Pallet::<hydradx_runtime::Runtime>::sufficients(&account_id);
			assert_eq!(final_sufficients, initial_sufficients);
		});
	}

	#[test]
	fn evm_should_not_be_reaped_when_only_erc20_left() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			init_omnipool_with_oracle_for_block_10();

			let user_evm_address = alith_evm_address();
			let user_secret_key = alith_secret_key();
			let user_acc = MockAccount::new(alith_truncated_account());

			// Execute multiple EVM transactions to increase the nonce
			let data =
				hex!["4d0045544800d1820d45118d78d091e685490c674d7596e62d1f0000000000000000140000000f0000c16ff28623"]
					.to_vec();

			// Fund account with WETH for EVM gas fees
			assert_ok!(Currencies::update_balance(
				RuntimeOrigin::root(),
				user_acc.address(),
				WETH,
				10000 * UNITS as i128,
			));

			let state = frame_system::Pallet::<Runtime>::account(user_acc.address());
			assert_eq!(state.providers, 1);
			assert_eq!(state.sufficients, 0);
			assert_eq!(state.nonce, 0);

			let (gas_price, _) = hydradx_runtime::DynamicEvmFee::min_gas_price();

			// Execute first EVM transaction (nonce 0)
			assert_ok!(EVM::call(
				evm_signed_origin(user_evm_address),
				user_evm_address,
				DISPATCH_ADDR,
				data.clone(),
				U256::from(0),
				1000000,
				gas_price * 10,
				None,
				Some(U256::zero()),
				[].into(),
				vec![],
			));

			// Execute second EVM transaction (nonce 1)
			assert_ok!(EVM::call(
				evm_signed_origin(user_evm_address),
				user_evm_address,
				DISPATCH_ADDR,
				data.clone(),
				U256::from(0),
				1000000,
				gas_price * 10,
				None,
				Some(U256::from(1)),
				[].into(),
				vec![],
			));

			// Execute third EVM transaction (nonce 2)
			assert_ok!(EVM::call(
				evm_signed_origin(user_evm_address),
				user_evm_address,
				DISPATCH_ADDR,
				data,
				U256::from(0),
				1000000,
				gas_price * 10,
				None,
				Some(U256::from(2)),
				[].into(),
				vec![],
			));

			// Verify the nonce and sufficients were incremented through EVM transactions
			let state = frame_system::Pallet::<Runtime>::account(user_acc.address());
			assert_eq!(state.providers, 1);
			assert_eq!(state.sufficients, 1);
			assert_eq!(state.nonce, 3,);

			//Deploy and use erc20

			let contract = crate::erc20::deploy_token_contract();
			let erc20 = crate::erc20::bind_erc20(contract);
			let _balance = Currencies::free_balance(erc20, &ALICE.into());
			let erc20_balance = 2000000000000000;
			assert_eq!(erc20_balance, 2000000000000000);
			assert_ok!(<Erc20Currency<Runtime> as ERC20>::transfer(
				CallContext {
					contract,
					sender: crate::erc20::deployer(),
					origin: crate::erc20::deployer()
				},
				user_evm_address,
				erc20_balance
			));

			assert_ok!(Currencies::transfer(
				hydradx_runtime::RuntimeOrigin::signed(alith_evm_account()),
				hydradx_runtime::Omnipool::protocol_account(),
				erc20,
				erc20_balance / 2
			));
			assert_ok!(hydradx_runtime::Omnipool::add_token(
				hydradx_runtime::RuntimeOrigin::root(),
				erc20,
				FixedU128::from_rational(1, 2),
				Permill::from_percent(100),
				AccountId::from(alith_evm_account()),
			));
			assert_ok!(Omnipool::sell(
				RuntimeOrigin::signed(alith_evm_account()),
				erc20,
				0,
				erc20_balance / 100,
				Balance::MIN
			));
			hydradx_run_to_next_block();

			// Ensure Alith starts clean-ish
			// Remove WETH if any (to ensure account can die)
			let weth_balance = user_acc.balance(WETH);
			if weth_balance > 0 {
				assert_ok!(Currencies::update_balance(
					RuntimeOrigin::root(),
					user_acc.address(),
					WETH,
					-(weth_balance as i128),
				));
			}

			// Fund with HDX
			let initial_amount = 1000 * UNITS;
			assert_ok!(Currencies::update_balance(
				RuntimeOrigin::root(),
				user_acc.address(),
				HDX,
				initial_amount as i128,
			));

			let state = frame_system::Pallet::<Runtime>::account(user_acc.address());
			assert_eq!(state.providers, 1);

			assert_ok!(Omnipool::sell(
				RuntimeOrigin::signed(alith_evm_account()),
				0,
				erc20,
				UNITS,
				Balance::MIN
			));

			// Construct transfer_all call
			let transfer_all = RuntimeCall::Balances(pallet_balances::Call::transfer_all {
				dest: BOB.into(),
				keep_alive: false,
			});

			let gas_limit = 1_000_000;
			let deadline = U256::from(u64::MAX);

			assert_ok!(MultiTransactionPayment::add_currency(
				RuntimeOrigin::root(),
				erc20,
				FixedU128::from_rational(1, 4)
			));

			assert_ok!(MultiTransactionPayment::set_currency(
				RuntimeOrigin::signed(user_acc.address().clone()),
				erc20,
			));
			let permit =
				pallet_evm_precompile_call_permit::CallPermitPrecompile::<hydradx_runtime::Runtime>::generate_permit(
					CALLPERMIT,
					user_evm_address,
					DISPATCH_ADDR,
					U256::from(0),
					transfer_all.encode(),
					gas_limit,
					U256::zero(),
					deadline,
				);

			let secret_key = SecretKey::parse(&user_secret_key).unwrap();
			let message = Message::parse(&permit);
			let (rs, v) = sign(&message, &secret_key);

			// Dispatch permit
			assert_ok!(MultiTransactionPayment::dispatch_permit(
				hydradx_runtime::RuntimeOrigin::none(),
				user_evm_address,
				DISPATCH_ADDR,
				U256::from(0),
				transfer_all.encode(),
				gas_limit,
				deadline,
				v.serialize(),
				H256::from(rs.r.b32()),
				H256::from(rs.s.b32()),
			));

			let free_hdx = Currencies::free_balance(HDX, &user_acc.address());
			assert_eq!(free_hdx, 0);

			let state = frame_system::Pallet::<Runtime>::account(user_acc.address());
			assert_eq!(state.providers, 0);
			assert_eq!(state.sufficients, 1);
			assert_eq!(state.nonce, 3);
		});
	}

	#[test]
	fn evm_should_not_be_reaped_when_only_native_left() {
		TestNet::reset();

		Hydra::execute_with(|| {
			//Arrange
			init_omnipool_with_oracle_for_block_10();

			let user_evm_address = alith_evm_address();
			let user_secret_key = alith_secret_key();
			let user_acc = MockAccount::new(alith_truncated_account());

			//Deploy and use erc20
			let contract = crate::erc20::deploy_token_contract();
			let erc20 = crate::erc20::bind_erc20(contract);
			let _balance = Currencies::free_balance(erc20, &ALICE.into());
			let erc20_balance = 2000000000000000;
			assert_eq!(erc20_balance, 2000000000000000);
			assert_ok!(<Erc20Currency<Runtime> as ERC20>::transfer(
				CallContext {
					contract,
					sender: crate::erc20::deployer(),
					origin: crate::erc20::deployer()
				},
				user_evm_address,
				erc20_balance
			));

			assert_ok!(Currencies::transfer(
				hydradx_runtime::RuntimeOrigin::signed(alith_evm_account()),
				hydradx_runtime::Omnipool::protocol_account(),
				erc20,
				erc20_balance / 2
			));
			assert_ok!(hydradx_runtime::Omnipool::add_token(
				hydradx_runtime::RuntimeOrigin::root(),
				erc20,
				FixedU128::from_rational(1, 2),
				Permill::from_percent(100),
				AccountId::from(alith_evm_account()),
			));
			assert_ok!(Omnipool::sell(
				RuntimeOrigin::signed(alith_evm_account()),
				erc20,
				0,
				erc20_balance / 100,
				Balance::MIN
			));
			hydradx_run_to_next_block();

			// Ensure Alith starts clean-ish
			// Remove WETH if any (to ensure account can die)
			let weth_balance = user_acc.balance(WETH);
			if weth_balance > 0 {
				assert_ok!(Currencies::update_balance(
					RuntimeOrigin::root(),
					user_acc.address(),
					WETH,
					-(weth_balance as i128),
				));
			}

			// Fund with HDX
			let initial_amount = 1000 * UNITS;
			assert_ok!(Currencies::update_balance(
				RuntimeOrigin::root(),
				user_acc.address(),
				HDX,
				initial_amount as i128,
			));

			let state = frame_system::Pallet::<Runtime>::account(user_acc.address());
			assert_eq!(state.providers, 1);

			assert_ok!(Omnipool::sell(
				RuntimeOrigin::signed(alith_evm_account()),
				0,
				erc20,
				UNITS,
				Balance::MIN
			));

			let erc20_balance = Currencies::free_balance(erc20, &user_acc.address());
			// Construct transfer_all call
			let transfer_all = RuntimeCall::Currencies(pallet_currencies::Call::transfer {
				dest: BOB.into(),
				currency_id: erc20,
				amount: erc20_balance,
			});

			let gas_limit = 1_000_000;
			let deadline = U256::from(u64::MAX);

			assert_ok!(MultiTransactionPayment::add_currency(
				RuntimeOrigin::root(),
				erc20,
				FixedU128::from_rational(1, 4)
			));

			assert_ok!(MultiTransactionPayment::set_currency(
				RuntimeOrigin::signed(user_acc.address().clone()),
				erc20,
			));
			let permit =
				pallet_evm_precompile_call_permit::CallPermitPrecompile::<hydradx_runtime::Runtime>::generate_permit(
					CALLPERMIT,
					user_evm_address,
					DISPATCH_ADDR,
					U256::from(0),
					transfer_all.encode(),
					gas_limit,
					U256::zero(),
					deadline,
				);

			let secret_key = SecretKey::parse(&user_secret_key).unwrap();
			let message = Message::parse(&permit);
			let (rs, v) = sign(&message, &secret_key);

			// Dispatch permit
			assert_ok!(MultiTransactionPayment::dispatch_permit(
				hydradx_runtime::RuntimeOrigin::none(),
				user_evm_address,
				DISPATCH_ADDR,
				U256::from(0),
				transfer_all.encode(),
				gas_limit,
				deadline,
				v.serialize(),
				H256::from(rs.r.b32()),
				H256::from(rs.s.b32()),
			));

			let free_hdx = Currencies::free_balance(HDX, &user_acc.address());
			assert!(free_hdx > 0);

			let state = frame_system::Pallet::<Runtime>::account(user_acc.address());
			assert_eq!(state.providers, 1);
			assert_eq!(state.sufficients, 1);
			assert_eq!(state.nonce, 0);
		});
	}
}

#[test]
fn dispatch_should_work_with_remark() {
	TestNet::reset();

	Hydra::execute_with(|| {
		//Arrange
		let mut handle = create_dispatch_handle(hex!["0107081337"].to_vec());

		//Act
		let prec = HydraDXPrecompiles::<hydradx_runtime::Runtime>::new();
		let result = prec.execute(&mut handle);

		//Assert
		assert_eq!(
			result.unwrap(),
			Ok(PrecompileOutput {
				exit_status: ExitSucceed::Stopped,
				output: Default::default(),
			})
		)
	});
}

#[test]
fn dispatch_should_work_with_transfer() {
	TestNet::reset();

	Hydra::execute_with(|| {
		//Set up to idle state where the chain is not utilized at all
		pallet_transaction_payment::pallet::NextFeeMultiplier::<hydradx_runtime::Runtime>::put(
			hydradx_runtime::MinimumMultiplier::get(),
		);
		assert_ok!(EVMAccounts::bind_evm_address(RuntimeOrigin::signed(ALICE.into())));

		let evm_address = EVMAccounts::evm_address(&Into::<AccountId>::into(ALICE));
		init_omnipool_with_oracle_for_block_10();
		assert_ok!(Currencies::update_balance(
			RuntimeOrigin::root(),
			ALICE.into(),
			WETH,
			(100 * UNITS * 1_000_000) as i128,
		));
		assert_ok!(hydradx_runtime::MultiTransactionPayment::set_currency(
			RuntimeOrigin::signed(ALICE.into()),
			WETH,
		));

		//Arrange
		let data = hex!["4d0045544800d1820d45118d78d091e685490c674d7596e62d1f0000000000000000140000000f0000c16ff28623"]
			.to_vec();
		let balance = Tokens::free_balance(WETH, &AccountId::from(ALICE));

		let (gas_price, _) = hydradx_runtime::DynamicEvmFee::min_gas_price();

		//Act
		assert_ok!(EVM::call(
			RuntimeOrigin::signed(ALICE.into()),
			evm_address,
			DISPATCH_ADDR,
			data,
			U256::from(0),
			1000000,
			gas_price * 10,
			None,
			Some(U256::zero()),
			[].into(),
			vec![],
		));

		//Assert
		assert!(Tokens::free_balance(WETH, &AccountId::from(ALICE)) < balance - 10u128.pow(16));
	});
}

#[test]
fn evm_gas_should_be_paid_in_weth_after_registry_location_repoint() {
	// the mrl->ntt migration repoints asset 20 from the moonbeam erc20 to hydration's own one;
	// gas payment must not depend on where the registry location points
	TestNet::reset();

	Hydra::execute_with(|| {
		pallet_transaction_payment::pallet::NextFeeMultiplier::<hydradx_runtime::Runtime>::put(
			hydradx_runtime::MinimumMultiplier::get(),
		);
		assert_ok!(EVMAccounts::bind_evm_address(RuntimeOrigin::signed(ALICE.into())));

		let evm_address = EVMAccounts::evm_address(&Into::<AccountId>::into(ALICE));
		init_omnipool_with_oracle_for_block_10();
		assert_ok!(Currencies::update_balance(
			RuntimeOrigin::root(),
			ALICE.into(),
			WETH,
			(100 * UNITS * 1_000_000) as i128,
		));
		assert_ok!(hydradx_runtime::MultiTransactionPayment::set_currency(
			RuntimeOrigin::signed(ALICE.into()),
			WETH,
		));

		// point asset 20 at the local erc20 view (currencies precompile prefix + u32be(20))
		assert_ok!(AssetRegistry::update(
			RuntimeOrigin::root(),
			WETH,
			None,
			None,
			None,
			None,
			None,
			None,
			None,
			Some(hydradx_runtime::AssetLocation(polkadot_xcm::v5::Location::new(
				0,
				[polkadot_xcm::v5::Junction::AccountKey20 {
					network: None,
					key: hex!["0000000000000000000000000000000100000014"],
				}],
			))),
		));
		assert_eq!(<hydradx_runtime::evm::WethAssetId as Get<AssetId>>::get(), WETH);

		let data = hex!["4d0045544800d1820d45118d78d091e685490c674d7596e62d1f0000000000000000140000000f0000c16ff28623"]
			.to_vec();
		let balance = Tokens::free_balance(WETH, &AccountId::from(ALICE));

		let (gas_price, _) = hydradx_runtime::DynamicEvmFee::min_gas_price();

		assert_ok!(EVM::call(
			RuntimeOrigin::signed(ALICE.into()),
			evm_address,
			DISPATCH_ADDR,
			data,
			U256::from(0),
			1000000,
			gas_price * 10,
			None,
			Some(U256::zero()),
			[].into(),
			vec![],
		));

		assert!(Tokens::free_balance(WETH, &AccountId::from(ALICE)) < balance - 10u128.pow(16));
	});
}

#[test]
fn dispatch_should_work_with_buying_insufficient_asset() {
	TestNet::reset();

	Hydra::execute_with(|| {
		//Set up to idle state where the chain is not utilized at all
		pallet_transaction_payment::pallet::NextFeeMultiplier::<hydradx_runtime::Runtime>::put(
			hydradx_runtime::MinimumMultiplier::get(),
		);
		assert_ok!(EVMAccounts::bind_evm_address(RuntimeOrigin::signed(ALICE.into())));

		//Create inssufficient asset
		let altcoin = with_transaction::<u32, DispatchError, _>(|| {
			let name = b"ALTTKN".to_vec();
			let altcoin = AssetRegistry::register_insufficient_asset(
				None,
				Some(name.try_into().unwrap()),
				AssetKind::External,
				Some(1_000),
				None,
				None,
				None,
				None,
			)
			.unwrap();

			TransactionOutcome::Commit(Ok(altcoin))
		})
		.unwrap();

		create_xyk_pool_with_amounts(altcoin, 1000000 * UNITS, HDX, 1000000 * UNITS);
		init_omnipool_with_oracle_for_block_10();

		assert_ok!(Currencies::update_balance(
			RuntimeOrigin::root(),
			currency_precompile::alice_substrate_evm_addr(),
			WETH,
			(100 * UNITS * 1_000_000) as i128,
		));
		assert_ok!(hydradx_runtime::MultiTransactionPayment::set_currency(
			RuntimeOrigin::signed(ALICE.into()),
			WETH,
		));

		let swap_route = vec![
			Trade {
				pool: PoolType::Omnipool,
				asset_in: WETH,
				asset_out: HDX,
			},
			Trade {
				pool: PoolType::XYK,
				asset_in: HDX,
				asset_out: altcoin,
			},
		];
		let router_swap = RuntimeCall::Router(pallet_route_executor::Call::buy {
			asset_in: WETH,
			asset_out: altcoin,
			amount_out: UNITS,
			max_amount_in: u128::MAX,
			route: BoundedVec::truncate_from(swap_route),
		});

		//Arrange
		let data = router_swap.encode();
		let (gas_price, _) = hydradx_runtime::DynamicEvmFee::min_gas_price();

		hydradx_finalize_block(); //We do this to simulate that we don't have any prices in multi-payment-pallet, but the prices can be still calculated based on onchain route

		let init_balance = Tokens::free_balance(altcoin, &currency_precompile::alice_substrate_evm_addr());
		assert_eq!(init_balance, 0);

		// Act
		assert_ok!(EVM::call(
			evm_signed_origin(currency_precompile::alice_evm_addr()),
			currency_precompile::alice_evm_addr(),
			DISPATCH_ADDR,
			data,
			U256::from(0),
			1000000,
			gas_price * 10,
			None,
			Some(U256::zero()),
			[].into(),
			vec![],
		));

		//EVM call passes even when the substrate tx fails, so we need to check if the tx is executed
		expect_hydra_last_events(vec![pallet_evm::Event::Executed { address: DISPATCH_ADDR }.into()]);
		let new_balance = Tokens::free_balance(altcoin, &currency_precompile::alice_substrate_evm_addr());
		assert_eq!(new_balance, UNITS);
	});
}

#[test]
fn dispatch_transfer_should_not_work_with_insufficient_fees() {
	TestNet::reset();

	Hydra::execute_with(|| {
		//Arrange
		let data = hex!["4d0045544800d1820d45118d78d091e685490c674d7596e62d1f0000000000000000140000000f0000c16ff28623"]
			.to_vec();
		let insufficient_gas_price = gas_price() - U256::one();

		//Act
		let call = EVM::call(
			evm_signed_origin(evm_address()),
			evm_address(),
			DISPATCH_ADDR,
			data,
			U256::from(0),
			1000000,
			insufficient_gas_price,
			None,
			Some(U256::zero()),
			[].into(),
			vec![],
		);

		//Assert
		call.expect_err("Expected GasPriceTooLow error");
	});
}

#[test]
fn dispatch_should_respect_call_filter() {
	TestNet::reset();

	Hydra::execute_with(|| {
		init_omnipool_with_oracle_for_block_10();
		//Arrange
		let amount = 10u128.pow(16);
		let gas_limit = 1000000;
		let transfer_call = RuntimeCall::Tokens(orml_tokens::Call::transfer {
			dest: ALICE.into(),
			currency_id: WETH,
			amount,
		});
		assert!(CallFilter::contains(&transfer_call));
		assert_ok!(TransactionPause::pause_transaction(
			RuntimeOrigin::root(),
			b"Tokens".to_vec(),
			b"transfer".to_vec()
		));
		assert!(!CallFilter::contains(&transfer_call));

		assert_ok!(Currencies::update_balance(
			RuntimeOrigin::root(),
			currency_precompile::alice_substrate_evm_addr(),
			WETH,
			(100 * UNITS * 1_000_000) as i128,
		));
		assert_ok!(hydradx_runtime::MultiTransactionPayment::set_currency(
			evm_signed_origin(currency_precompile::alice_evm_addr()),
			WETH,
		));
		let balance = Tokens::free_balance(WETH, &currency_precompile::alice_substrate_evm_addr());

		let (gas_price, _) = hydradx_runtime::DynamicEvmFee::min_gas_price();
		//Act
		assert_ok!(EVM::call(
			evm_signed_origin(currency_precompile::alice_evm_addr()),
			currency_precompile::alice_evm_addr(),
			DISPATCH_ADDR,
			transfer_call.encode(),
			U256::from(0),
			gas_limit,
			gas_price * 10,
			None,
			Some(U256::zero()),
			[].into(),
			vec![],
		));

		//Assert
		let new_balance = Tokens::free_balance(WETH, &currency_precompile::alice_substrate_evm_addr());
		assert!(new_balance < balance, "fee wasn't charged");
		assert!(new_balance > balance - amount, "more than fee was taken from account");
		assert_eq!(
			new_balance,
			balance - (U256::from(gas_limit) * gas_price).as_u128(),
			"gas limit was not charged"
		);
		assert_eq!(
			HydraDXPrecompiles::<hydradx_runtime::Runtime>::new()
				.execute(&mut create_dispatch_handle(transfer_call.encode()))
				.unwrap(),
			Err(PrecompileFailure::Error {
				exit_status: ExitError::Other(Cow::from("dispatch execution failed: CallFiltered"))
			})
		);
	});
}

#[test]
fn compare_fee_in_eth_between_evm_and_native_omnipool_calls() {
	TestNet::reset();
	Hydra::execute_with(|| {
		let fee_currency = WETH;
		let evm_address = EVMAccounts::evm_address(&Into::<AccountId>::into(ALICE));
		assert_ok!(EVMAccounts::bind_evm_address(RuntimeOrigin::signed(ALICE.into())));

		init_omnipool_with_oracle_for_block_10();

		assert_ok!(Currencies::update_balance(
			RuntimeOrigin::root(),
			ALICE.into(),
			WETH,
			(10_000_000 * UNITS) as i128,
		));
		assert_ok!(hydradx_runtime::MultiTransactionPayment::set_currency(
			RuntimeOrigin::signed(ALICE.into()),
			fee_currency,
		));

		// give alice evm addr some DOT to sell in omnipool
		assert_ok!(Currencies::update_balance(
			RuntimeOrigin::root(),
			ALICE.into(),
			DOT,
			(10 * UNITS) as i128,
		));

		let treasury_currency_balance = Currencies::free_balance(fee_currency, &Treasury::account_id());
		let alice_currency_balance = Currencies::free_balance(fee_currency, &AccountId::from(ALICE));

		//Act
		let omni_sell = RuntimeCall::Omnipool(pallet_omnipool::Call::<hydradx_runtime::Runtime>::sell {
			asset_in: DOT,
			asset_out: HDX,
			amount: 10_000_000_000,
			min_buy_amount: 0,
		});

		let gas_limit = 1_000_000;
		let (gas_price, _) = hydradx_runtime::DynamicEvmFee::min_gas_price();

		//Execute omnipool sell via EVM
		assert_ok!(EVM::call(
			RuntimeOrigin::signed(ALICE.into()),
			evm_address,
			DISPATCH_ADDR,
			omni_sell.encode(),
			U256::from(0),
			gas_limit,
			gas_price * 10,
			None,
			Some(U256::zero()),
			[].into(),
			vec![],
		));

		let new_treasury_currency_balance = Currencies::free_balance(fee_currency, &Treasury::account_id());
		let new_alice_currency_balance = Currencies::free_balance(fee_currency, &AccountId::from(ALICE));
		let evm_fee = alice_currency_balance - new_alice_currency_balance;
		let treasury_evm_fee = new_treasury_currency_balance - treasury_currency_balance;
		assert_eq!(treasury_evm_fee, evm_fee);

		//Pre dispatch the native omnipool call - so withdrawing only the fees for the execution
		let info = omni_sell.get_dispatch_info();
		let len: usize = 146;
		let pre = pallet_transaction_payment::ChargeTransactionPayment::<hydradx_runtime::Runtime>::from(0)
			.validate_and_prepare(Some(AccountId::from(ALICE)).into(), &omni_sell, &info, len, 0);
		assert_ok!(&pre);

		let alice_currency_balance_pre_dispatch = Currencies::free_balance(fee_currency, &AccountId::from(ALICE));
		let native_fee = new_alice_currency_balance - alice_currency_balance_pre_dispatch;
		assert!(
			evm_fee > native_fee,
			"assertion failed evm_fee > native fee. Evm fee: {evm_fee:?} Native fee: {native_fee:?}"
		);

		let fee_difference = evm_fee - native_fee;
		assert!(fee_difference > 0);

		let relative_fee_difference = FixedU128::from_rational(fee_difference, native_fee);
		let tolerated_fee_difference = FixedU128::from_rational(50, 100);
		// EVM fees should be not higher than 20%
		assert!(
			relative_fee_difference < tolerated_fee_difference,
			"relative_fee_difference: {relative_fee_difference:?} is bigger than tolerated {tolerated_fee_difference:?}"
		);
	})
}

#[test]
fn substrate_account_should_pay_gas_with_payment_currency() {
	TestNet::reset();
	Hydra::execute_with(|| {
		init_omnipool_with_oracle_for_block_10();
		// Arrange
		let evm_address = EVMAccounts::evm_address(&Into::<AccountId>::into(ALICE));
		assert_ok!(EVMAccounts::bind_evm_address(RuntimeOrigin::signed(ALICE.into())));
		assert_eq!(EVMAccounts::bound_account_id(evm_address), Some(ALICE.into()));
		assert_eq!(
			hydradx_runtime::MultiTransactionPayment::account_currency(&AccountId::from(ALICE)),
			0
		);
		assert_ok!(Tokens::set_balance(
			RawOrigin::Root.into(),
			ALICE.into(),
			WETH,
			to_ether(1),
			0,
		));
		assert_ok!(Currencies::update_balance(
			RuntimeOrigin::root(),
			ALICE.into(),
			HDX,
			100_000_000_000_000,
		));

		let initial_alice_hdx_balance = Currencies::free_balance(HDX, &AccountId::from(ALICE));

		// Act
		assert_ok!(EVM::call(
			RuntimeOrigin::signed(ALICE.into()),
			evm_address,
			hydradx_runtime::evm::precompiles::IDENTITY,
			vec![],
			U256::zero(),
			1000000,
			U256::from(1000000000),
			None,
			Some(U256::zero()),
			[].into(),
			vec![],
		));

		// Assert
		assert_eq!(
			Tokens::free_balance(WETH, &AccountId::from(ALICE)),
			to_ether(1),
			"ether balance shouldn't be touched"
		);

		let alice_hdx_balance = Currencies::free_balance(HDX, &AccountId::from(ALICE));
		let diff = initial_alice_hdx_balance - alice_hdx_balance;
		assert!(diff > 0);
	});
}

#[test]
fn evm_account_pays_with_weth_for_evm_call_if_payment_currency_not_set() {
	TestNet::reset();
	Hydra::execute_with(|| {
		init_omnipool_with_oracle_for_block_10();
		// Arrange
		let evm_address = EVMAccounts::evm_address(&evm_account());
		assert!(EVMAccounts::is_evm_account(evm_account()));
		assert_eq!(
			hydradx_runtime::MultiTransactionPayment::account_currency(&evm_account()),
			WETH
		);
		assert_ok!(Tokens::set_balance(
			RawOrigin::Root.into(),
			evm_account(),
			WETH,
			to_ether(1),
			0,
		));
		assert_ok!(Currencies::update_balance(RuntimeOrigin::root(), evm_account(), HDX, 0,));
		let mut padded_evm_address = [0u8; 32];
		padded_evm_address[..20].copy_from_slice(evm_address.as_bytes());

		// Act
		assert_ok!(EVM::call(
			RuntimeOrigin::signed(padded_evm_address.into()),
			evm_address,
			hydradx_runtime::evm::precompiles::IDENTITY,
			vec![],
			U256::zero(),
			1000000,
			U256::from(1000000000),
			None,
			Some(U256::zero()),
			[].into(),
			vec![],
		));

		// Assert
		assert_ne!(
			Tokens::free_balance(WETH, &evm_account()),
			to_ether(1),
			"ether balance should be touched"
		);
	});
}

#[test]
fn evm_account_should_pay_gas_with_payment_currency_for_evm_call() {
	TestNet::reset();
	Hydra::execute_with(|| {
		init_omnipool_with_oracle_for_block_10();
		// Arrange
		assert!(EVMAccounts::is_evm_account(evm_account()));
		assert_eq!(
			hydradx_runtime::MultiTransactionPayment::account_currency(&evm_account()),
			WETH
		);

		assert_ok!(Tokens::set_balance(
			RawOrigin::Root.into(),
			evm_account(),
			WETH,
			to_ether(1),
			0,
		));
		assert_ok!(Currencies::update_balance(
			RuntimeOrigin::root(),
			evm_account(),
			HDX,
			1000 * UNITS as i128,
		));

		set_evm_account_currency(HDX);

		assert_eq!(
			hydradx_runtime::MultiTransactionPayment::account_currency(&evm_account()),
			HDX
		);

		let initial_hdx_balance = Currencies::free_balance(HDX, &evm_account());

		// Act
		assert_ok!(EVM::call(
			evm_signed_origin(evm_address()),
			evm_address(),
			hydradx_runtime::evm::precompiles::IDENTITY,
			vec![],
			U256::zero(),
			1000000,
			U256::from(1000000000),
			None,
			Some(U256::zero()),
			[].into(),
			vec![],
		));

		let hdx_balance = Currencies::free_balance(HDX, &evm_account());

		// Assert
		assert_eq!(
			Tokens::free_balance(WETH, &evm_account()),
			to_ether(1),
			"ether balance shouldn't be touched"
		);

		assert_ne!(initial_hdx_balance, hdx_balance, "payment asset should be touched");
	});
}

// Nonce tests

fn dispatch_permit_with_params(is_batch: bool, max_priority_fee_per_gas: Option<U256>, nonce: Option<U256>) {
	// Set up to idle state where the chain is not utilized at all
	pallet_transaction_payment::pallet::NextFeeMultiplier::<hydradx_runtime::Runtime>::put(
		hydradx_runtime::MinimumMultiplier::get(),
	);

	let account = MockAccount::new(alith_evm_account());
	let evm_address = alith_evm_address();
	assert_ok!(hydradx_runtime::Currencies::update_balance(
		hydradx_runtime::RuntimeOrigin::root(),
		account.address(),
		WETH,
		to_ether(1) as i128,
	));

	// Arrange
	let (gas_price, _) = hydradx_runtime::DynamicEvmFee::min_gas_price();
	let inner_call = RuntimeCall::EVM(pallet_evm::Call::call {
		source: evm_address,
		target: DISPATCH_ADDR,
		input: hex!["0107081337"].to_vec(),
		value: U256::from(0),
		gas_limit: 1000000,
		max_fee_per_gas: gas_price,
		max_priority_fee_per_gas,
		nonce,
		access_list: vec![],
		authorization_list: vec![],
	});
	let mut call = inner_call.clone();
	if is_batch {
		call = RuntimeCall::Utility(pallet_utility::Call::batch_all {
			calls: vec![inner_call.clone(), inner_call],
		});
	}

	// Build & sign permit on EXACT same fields
	let user_secret_key = alith_secret_key();
	let gas_limit = 1_000_000u64;
	let deadline = U256::from(1_000_000_000_000u128);
	let permit_message =
		pallet_evm_precompile_call_permit::CallPermitPrecompile::<hydradx_runtime::Runtime>::generate_permit(
			hydradx_runtime::evm::precompiles::CALLPERMIT,
			evm_address,
			DISPATCH_ADDR,
			U256::zero(),
			call.encode(),
			gas_limit * 10,
			nonce.unwrap_or_default(),
			deadline,
		);
	let secret_key = SecretKey::parse(&user_secret_key).expect("valid secret key");
	let message = Message::parse(&permit_message);
	let (rs, v) = sign(&message, &secret_key);

	// Act (unsigned permit path)
	assert_ok!(hydradx_runtime::MultiTransactionPayment::dispatch_permit(
		hydradx_runtime::RuntimeOrigin::none(),
		evm_address,
		DISPATCH_ADDR,
		U256::zero(),
		call.encode(),
		gas_limit * 10,
		deadline,
		v.serialize(),
		sp_core::H256::from(rs.r.b32()),
		sp_core::H256::from(rs.s.b32()),
	));
}

#[test]
fn dispatch_permit_without_batch_should_increase_permit_nonce_correctly() {
	TestNet::reset();
	Hydra::execute_with(|| {
		init_omnipool_with_oracle_for_block_10();

		// Arrange
		let account = MockAccount::new(alith_evm_account());
		let evm_address = alith_evm_address();

		let get_permit_nonce = || {
			<hydradx_runtime::Runtime as pallet_transaction_multi_payment::Config>::EvmPermit::permit_nonce(evm_address)
		};

		let nonce_before = account.nonce();
		let evm_nonce_before = hydradx_runtime::evm::EvmNonceProvider::get_nonce(evm_address);
		let permit_nonce_before = get_permit_nonce();

		// Act. Each should increment once
		dispatch_permit_with_params(false, None, Some(get_permit_nonce()));
		assert_eq!(get_permit_nonce(), permit_nonce_before + 1);

		dispatch_permit_with_params(false, Some(15_000.into()), Some(get_permit_nonce()));
		assert_eq!(get_permit_nonce(), permit_nonce_before + 2);

		// Assert
		assert_eq!(
			account.nonce(),
			nonce_before,
			"system nonce must not change on unsigned permit"
		);
		assert_eq!(
			hydradx_runtime::evm::EvmNonceProvider::get_nonce(evm_address),
			evm_nonce_before,
			"EVM nonce must not change on permit path"
		);
	});
}

#[test]
fn dispatch_permit_with_batch_should_increase_permit_nonce_correctly() {
	TestNet::reset();
	Hydra::execute_with(|| {
		init_omnipool_with_oracle_for_block_10();

		// Arrange
		let account = MockAccount::new(alith_evm_account());
		let evm_address = alith_evm_address();

		let get_permit_nonce = || {
			<hydradx_runtime::Runtime as pallet_transaction_multi_payment::Config>::EvmPermit::permit_nonce(evm_address)
		};

		let nonce_before = account.nonce();
		let evm_nonce_before = hydradx_runtime::evm::EvmNonceProvider::get_nonce(evm_address);
		let permit_nonce_before = get_permit_nonce();

		// Act. Each should increment once
		dispatch_permit_with_params(true, None, Some(get_permit_nonce()));
		assert_eq!(get_permit_nonce(), permit_nonce_before + 1);

		dispatch_permit_with_params(true, Some(15_000.into()), Some(get_permit_nonce()));
		assert_eq!(get_permit_nonce(), permit_nonce_before + 2);

		// Assert
		assert_eq!(
			account.nonce(),
			nonce_before,
			"system nonce must not change on unsigned permit"
		);
		assert_eq!(
			hydradx_runtime::evm::EvmNonceProvider::get_nonce(evm_address),
			evm_nonce_before,
			"EVM nonce must not change on permit path"
		);
	});
}

fn raw_eip1559_eth_call_with_params(is_batch: bool, nonce: U256, input: Vec<u8>) {
	use ethereum::{
		eip2930::TransactionSignature, EIP1559Transaction, EIP1559TransactionMessage, TransactionAction, TransactionV2,
	};

	let account = MockAccount::new(alith_evm_account());
	let evm_address = alith_evm_address();

	// Ensure sufficient WETH balance and use WETH as payment currency for EVM account
	assert_ok!(hydradx_runtime::Currencies::update_balance(
		hydradx_runtime::RuntimeOrigin::root(),
		account.address(),
		WETH,
		to_ether(1) as i128,
	));

	// Arrange
	let (base_gas_price, _) = hydradx_runtime::DynamicEvmFee::min_gas_price();
	let gas_limit: u64 = 1_000_000;
	let max_fee_per_gas = base_gas_price * 10; // generous cap to avoid underpricing
	let max_priority_fee_per_gas = base_gas_price; // simple tip

	// Build batch of three identical calls executed through the Dispatch precompile
	let inner_evm_call = RuntimeCall::EVM(pallet_evm::Call::call {
		source: evm_address,
		target: DISPATCH_ADDR,
		input: hex!("0107081337").to_vec(),
		value: U256::zero(),
		gas_limit,
		max_fee_per_gas: base_gas_price,
		max_priority_fee_per_gas: Some(max_priority_fee_per_gas),
		nonce: Some(nonce),
		access_list: vec![],
		authorization_list: vec![],
	});
	let mut call_data = inner_evm_call.clone();
	if is_batch {
		call_data = RuntimeCall::Utility(pallet_utility::Call::batch_all {
			calls: vec![inner_evm_call.clone(), inner_evm_call.clone(), inner_evm_call],
		});
	}
	let input_data = if input.is_empty() { call_data.encode() } else { input };

	// Construct and sign an EIP-1559 raw Ethereum transaction
	let chain_id = <hydradx_runtime::Runtime as pallet_evm::Config>::ChainId::get();
	let tx_msg = EIP1559TransactionMessage {
		chain_id,
		nonce,
		max_priority_fee_per_gas,
		max_fee_per_gas,
		gas_limit: gas_limit.into(),
		action: TransactionAction::Call(DISPATCH_ADDR),
		value: U256::zero(),
		input: input_data.clone(),
		access_list: vec![],
	};

	// Sign message using Alith's secret key
	let user_secret_key = alith_secret_key();
	let secret_key = SecretKey::parse(&user_secret_key).expect("valid secret key");
	let hash = tx_msg.hash();
	let mut hash_bytes = [0u8; 32];
	hash_bytes.copy_from_slice(&hash.0);
	let message = Message::parse(&hash_bytes);
	let (rs, v) = sign(&message, &secret_key);
	let odd_y_parity = v.serialize() != 0;
	let signature = TransactionSignature::new(odd_y_parity, H256::from(rs.r.b32()), H256::from(rs.s.b32()))
		.expect("valid signature");

	let signed_tx = EIP1559Transaction {
		chain_id,
		nonce,
		max_priority_fee_per_gas,
		max_fee_per_gas,
		gas_limit: gas_limit.into(),
		action: TransactionAction::Call(DISPATCH_ADDR),
		value: U256::zero(),
		input: input_data,
		access_list: vec![],
		signature,
	};

	let transaction = TransactionV2::EIP1559(signed_tx);

	// Act: submit the raw Ethereum transaction via Executive unsigned self-contained extrinsic
	crate::utils::executive::assert_executive_apply_unsigned_extrinsic(hydradx_runtime::RuntimeCall::Ethereum(
		pallet_ethereum::Call::transact {
			transaction: transaction.into(),
		},
	));
}

#[test]
fn raw_eip1559_eth_should_increment_nonce_correctly() {
	TestNet::reset();
	Hydra::execute_with(|| {
		// Arrange
		// Set up to idle state where the chain is not utilized at all
		pallet_transaction_payment::pallet::NextFeeMultiplier::<hydradx_runtime::Runtime>::put(
			hydradx_runtime::MinimumMultiplier::get(),
		);

		init_omnipool_with_oracle_for_block_10();

		let account = MockAccount::new(alith_evm_account());
		let evm_address = alith_evm_address();

		let get_evm_nonce = || hydradx_runtime::evm::EvmNonceProvider::get_nonce(evm_address);
		let initial_evm_nonce = get_evm_nonce();

		// Act
		raw_eip1559_eth_call_with_params(false, get_evm_nonce(), Vec::new()); // Without batch
		assert_eq!(get_evm_nonce(), initial_evm_nonce + 1);

		raw_eip1559_eth_call_with_params(true, get_evm_nonce(), Vec::new()); // Witch batch
		assert_eq!(get_evm_nonce(), initial_evm_nonce + 2);

		// Assert
		// Permit nonce should stay unchanged
		assert_eq!(
			<hydradx_runtime::Runtime as pallet_transaction_multi_payment::Config>::EvmPermit::permit_nonce(
				evm_address
			),
			U256::zero(),
		);

		assert_eq!(
			U256::from(account.nonce()),
			get_evm_nonce(),
			"system nonce should be the same as evm nonce" // Until they share the same storage
		);
	});
}

fn raw_legacy_eth_call_with_params(is_batch: bool, nonce: U256, input: Vec<u8>) {
	use ethereum::{
		legacy::TransactionSignature, LegacyTransaction, LegacyTransactionMessage, TransactionAction, TransactionV2,
	};

	let account = MockAccount::new(alith_evm_account());
	let evm_address = alith_evm_address();

	// Ensure sufficient WETH balance and use WETH as payment currency for EVM account
	assert_ok!(hydradx_runtime::Currencies::update_balance(
		hydradx_runtime::RuntimeOrigin::root(),
		account.address(),
		WETH,
		to_ether(1) as i128,
	));

	// Arrange
	let (base_gas_price, _) = hydradx_runtime::DynamicEvmFee::min_gas_price();
	let gas_limit: u64 = 1_000_000;
	// For legacy tx we use a single gas_price. Ensure it's >= min gas price
	let gas_price = base_gas_price;

	// Build batch of three identical calls executed through the Dispatch precompile
	let inner_evm_call = RuntimeCall::EVM(pallet_evm::Call::call {
		source: evm_address,
		target: DISPATCH_ADDR,
		input: hex!("0107081337").to_vec(),
		value: U256::zero(),
		gas_limit,
		max_fee_per_gas: gas_price,
		max_priority_fee_per_gas: None,
		nonce: Some(nonce),
		access_list: vec![],
		authorization_list: vec![],
	});
	let mut call_data = inner_evm_call.clone();
	if is_batch {
		call_data = RuntimeCall::Utility(pallet_utility::Call::batch_all {
			calls: vec![inner_evm_call.clone(), inner_evm_call.clone(), inner_evm_call],
		});
	}
	let input_data = if input.is_empty() { call_data.encode() } else { input };

	// Construct and sign a Legacy raw Ethereum transaction
	let tx_msg = LegacyTransactionMessage {
		nonce,
		gas_price,
		gas_limit: gas_limit.into(),
		action: TransactionAction::Call(DISPATCH_ADDR),
		value: U256::zero(),
		input: input_data.clone(),
		chain_id: None,
	};

	// Sign message using Alith's secret key
	let user_secret_key = alith_secret_key();
	let secret_key = SecretKey::parse(&user_secret_key).expect("valid secret key");
	let hash = tx_msg.hash();
	let mut hash_bytes = [0u8; 32];
	hash_bytes.copy_from_slice(&hash.0);
	let message = Message::parse(&hash_bytes);
	let (rs, rec_id) = sign(&message, &secret_key);

	let v = rec_id.serialize() as u64 + 27;
	let r: H256 = rs.r.b32().into();
	let s: H256 = rs.s.b32().into();
	let signature = TransactionSignature::new(v, r, s).expect("valid legacy signature");

	let signed_tx = LegacyTransaction {
		nonce,
		gas_price,
		gas_limit: gas_limit.into(),
		action: TransactionAction::Call(DISPATCH_ADDR),
		value: U256::zero(),
		input: input_data,
		signature,
	};

	let transaction = TransactionV2::Legacy(signed_tx);

	// Act: submit the raw Ethereum transaction via Executive unsigned self-contained extrinsic
	crate::utils::executive::assert_executive_apply_unsigned_extrinsic(hydradx_runtime::RuntimeCall::Ethereum(
		pallet_ethereum::Call::transact {
			transaction: transaction.into(),
		},
	));
}

#[test]
fn raw_legacy_eth_should_increment_nonce_correctly() {
	TestNet::reset();
	Hydra::execute_with(|| {
		// Arrange
		// Set up to idle state where the chain is not utilized at all
		pallet_transaction_payment::pallet::NextFeeMultiplier::<hydradx_runtime::Runtime>::put(
			hydradx_runtime::MinimumMultiplier::get(),
		);

		init_omnipool_with_oracle_for_block_10();

		let account = MockAccount::new(alith_evm_account());
		let evm_address = alith_evm_address();

		let get_evm_nonce = || hydradx_runtime::evm::EvmNonceProvider::get_nonce(evm_address);
		let initial_evm_nonce = get_evm_nonce();

		// Act
		raw_legacy_eth_call_with_params(false, get_evm_nonce(), Vec::new()); // Without batch
		assert_eq!(get_evm_nonce(), initial_evm_nonce + 1);

		raw_legacy_eth_call_with_params(true, get_evm_nonce(), Vec::new()); // With batch
		assert_eq!(get_evm_nonce(), initial_evm_nonce + 2);

		// Assert
		// Permit nonce should stay unchanged
		assert_eq!(
			<hydradx_runtime::Runtime as pallet_transaction_multi_payment::Config>::EvmPermit::permit_nonce(
				evm_address
			),
			U256::zero(),
		);

		assert_eq!(
			U256::from(account.nonce()),
			get_evm_nonce(),
			"system nonce should be the same as evm nonce" // Until they share the same storage
		);
	});
}

#[test]
fn raw_eth_revert_should_increment_nonce() {
	TestNet::reset();
	Hydra::execute_with(|| {
		// Arrange
		// Keep fees predictable for the test environment
		pallet_transaction_payment::pallet::NextFeeMultiplier::<hydradx_runtime::Runtime>::put(
			hydradx_runtime::MinimumMultiplier::get(),
		);

		init_omnipool_with_oracle_for_block_10();

		let account = MockAccount::new(alith_evm_account());
		let evm_address = alith_evm_address();

		// Fund WETH so raw ETH tx has gas currency to pay with
		assert_ok!(hydradx_runtime::Currencies::update_balance(
			hydradx_runtime::RuntimeOrigin::root(),
			account.address(),
			WETH,
			to_ether(1) as i128,
		));

		let get_evm_nonce = || hydradx_runtime::evm::EvmNonceProvider::get_nonce(evm_address);
		let initial_evm_nonce = get_evm_nonce();

		// Act

		raw_eip1559_eth_call_with_params(true, initial_evm_nonce, hex!("12345678").to_vec());
		raw_legacy_eth_call_with_params(true, initial_evm_nonce + 1, hex!("12345678").to_vec());

		// Assert
		// Permit nonce should stay unchanged
		assert_eq!(
			<hydradx_runtime::Runtime as pallet_transaction_multi_payment::Config>::EvmPermit::permit_nonce(
				evm_address
			),
			U256::zero(),
		);

		assert_eq!(
			U256::from(account.nonce()),
			get_evm_nonce(),
			"system nonce should be the same as evm nonce" // Until they share the same storage
		);

		// Even on EVM revert, the EVM account nonce must increase by 2 (one for each tx)
		assert_eq!(
			hydradx_runtime::evm::EvmNonceProvider::get_nonce(evm_address),
			initial_evm_nonce + 2,
			"EVM nonce must increment by exactly 1 for each ETH tx even when it reverts",
		);
	});
}

#[test]
fn substrate_signed_evm_with_batch_should_increment_nonce_once() {
	TestNet::reset();
	Hydra::execute_with(|| {
		init_omnipool_with_oracle_for_block_10();
		pallet_transaction_payment::pallet::NextFeeMultiplier::<hydradx_runtime::Runtime>::put(
			hydradx_runtime::MinimumMultiplier::get(),
		);

		// Arrange
		let (pair, _) = sp_core::sr25519::Pair::generate();
		let account = MockAccount::new(sp_runtime::MultiSigner::from(pair.public()).into_account());

		Balances::set_balance(&account.address(), 1_000 * UNITS);

		// Bind an EVM address to this Substrate account simple call dispatch
		assert_ok!(EVMAccounts::bind_evm_address(RuntimeOrigin::signed(account.address())));

		// Prepare a simple nested Substrate call (frame_system::remark) via DISPATCH precompile
		let evm_address = EVMAccounts::evm_address(&account.address());

		let nonce_before = account.nonce();
		let evm_nonce_before = hydradx_runtime::evm::EvmNonceProvider::get_nonce(evm_address);

		let (gas_price, _) = hydradx_runtime::DynamicEvmFee::min_gas_price();

		let inner_evm_call = RuntimeCall::EVM(pallet_evm::Call::call {
			source: evm_address,
			target: DISPATCH_ADDR,
			input: hex!("0107081337").to_vec(),
			value: U256::zero(),
			gas_limit: 1_000_000,
			max_fee_per_gas: gas_price,
			max_priority_fee_per_gas: None,
			nonce: None,
			access_list: vec![],
			authorization_list: vec![],
		});
		let batch_data = RuntimeCall::Utility(pallet_utility::Call::batch_all {
			calls: vec![inner_evm_call.clone(), inner_evm_call.clone(), inner_evm_call],
		});

		let evm_call = RuntimeCall::EVM(pallet_evm::Call::call {
			source: evm_address,
			target: DISPATCH_ADDR,
			input: batch_data.encode(),
			value: U256::zero(),
			gas_limit: 1_000_000,
			max_fee_per_gas: gas_price,
			max_priority_fee_per_gas: None,
			nonce: None,
			access_list: vec![],
			authorization_list: vec![],
		});

		// Dispatch the EVM call as a signed extrinsic from the bound Substrate account
		assert_executive_apply_signed_extrinsic(evm_call, pair);

		// Assert the system nonce increased exactly once for this EVM call
		assert_eq!(account.nonce(), nonce_before + 1);

		// With the current implementation it should be the same as `account.nonce()`
		assert_eq!(
			hydradx_runtime::evm::EvmNonceProvider::get_nonce(evm_address),
			evm_nonce_before + 1,
		);
	});
}

#[test]
fn evm_input_through_precompile_should_increase_nonce_correctly() {
	TestNet::reset();
	Hydra::execute_with(|| {
		assert_ok!(hydradx_runtime::Currencies::update_balance(
			hydradx_runtime::RuntimeOrigin::root(),
			alith_evm_account(),
			WETH,
			to_ether(1).try_into().unwrap(),
		));

		//Arrange
		let evm_call = RuntimeCall::EVM(pallet_evm::Call::call {
			source: alith_evm_address(),
			target: DISPATCH_ADDR,
			input: hex!["0107081337"].to_vec(),
			value: U256::zero(),
			gas_limit: 1_000_000,
			max_fee_per_gas: gas_price(),
			max_priority_fee_per_gas: Some(15_000.into()),
			nonce: None,
			access_list: vec![],
			authorization_list: vec![],
		});
		let mut handle = create_dispatch_handle(evm_call.encode());

		let get_evm_nonce = || hydradx_runtime::evm::EvmNonceProvider::get_nonce(evm_address());
		let initial_nonce = get_evm_nonce();

		//Act
		let prec = HydraDXPrecompiles::<hydradx_runtime::Runtime>::new();
		let result = prec.execute(&mut handle);

		//Assert
		assert_eq!(
			result.unwrap(),
			Ok(PrecompileOutput {
				exit_status: ExitSucceed::Stopped,
				output: Default::default(),
			})
		);

		assert_eq!(get_evm_nonce(), initial_nonce + 1);
	});
}

#[test]
fn batched_evm_input_through_precompile_should_increase_nonce_correctly() {
	TestNet::reset();
	Hydra::execute_with(|| {
		assert_ok!(hydradx_runtime::Currencies::update_balance(
			hydradx_runtime::RuntimeOrigin::root(),
			alith_evm_account(),
			WETH,
			to_ether(1).try_into().unwrap(),
		));

		//Arrange
		let evm_call = RuntimeCall::EVM(pallet_evm::Call::call {
			source: alith_evm_address(),
			target: DISPATCH_ADDR,
			input: hex!["0107081337"].to_vec(),
			value: U256::zero(),
			gas_limit: 1_000_000,
			max_fee_per_gas: gas_price(),
			max_priority_fee_per_gas: None,
			nonce: None,
			access_list: vec![],
			authorization_list: vec![],
		});
		let batch_call = RuntimeCall::Utility(pallet_utility::Call::batch_all {
			calls: vec![evm_call.clone(), evm_call],
		});

		let get_evm_nonce = || hydradx_runtime::evm::EvmNonceProvider::get_nonce(evm_address());
		let initial_nonce = get_evm_nonce();

		//Act
		assert_ok!(EVM::call(
			evm_signed_origin(alith_evm_address()),
			alith_evm_address(),
			DISPATCH_ADDR,
			batch_call.encode(),
			U256::from(0),
			1000000,
			gas_price(),
			None,
			Some(U256::zero()),
			[].into(),
			vec![],
		));

		//Assert
		assert_eq!(get_evm_nonce(), initial_nonce + 1);
	});
}

pub fn init_omnipool_with_oracle_for_block_10() {
	init_omnipol();
	hydradx_run_to_next_block();
	do_trade_to_populate_oracle(WETH, DOT, 1_000_000_000_000);
	let to = 20;
	let from = 11;
	for _ in from..=to {
		hydradx_run_to_next_block();
		do_trade_to_populate_oracle(DOT, HDX, 1_000_000_000_000);
		do_trade_to_populate_oracle(DAI, HDX, 1_000_000_000_000);
		do_trade_to_populate_oracle(WETH, DOT, 1_000_000_000_000);
	}
}

fn do_trade_to_populate_oracle(asset_1: AssetId, asset_2: AssetId, amount: Balance) {
	assert_ok!(Tokens::set_balance(
		RawOrigin::Root.into(),
		CHARLIE.into(),
		LRNA,
		1000000000000 * UNITS,
		0,
	));

	assert_ok!(Omnipool::sell(
		RuntimeOrigin::signed(CHARLIE.into()),
		LRNA,
		asset_1,
		amount,
		Balance::MIN
	));

	assert_ok!(Omnipool::sell(
		RuntimeOrigin::signed(CHARLIE.into()),
		LRNA,
		asset_2,
		amount,
		Balance::MIN
	));
}

pub fn init_omnipol() {
	let native_price = FixedU128::from_rational(29903049701668757, 73927734532192294158);
	let dot_price = FixedU128::from_rational(103158291366950047, 4566210555614178);
	let stable_price = FixedU128::from_inner(45_000_000_000);
	let acc = Omnipool::protocol_account();

	let stable_amount = 50_000_000 * UNITS * 1_000_000;
	let dot_amount: Balance = 4566210555614178u128;
	let native_amount: Balance = 73927734532192294158u128;
	let weth_amount: Balance = 1074271742496220564487u128;
	let weth_price = FixedU128::from_rational(67852651072676287, 1074271742496220564487);
	assert_ok!(Tokens::set_balance(
		RawOrigin::Root.into(),
		acc.clone(),
		DOT,
		dot_amount,
		0
	));
	Balances::set_balance(&acc, native_amount);
	assert_ok!(Tokens::set_balance(
		RawOrigin::Root.into(),
		acc.clone(),
		WETH,
		weth_amount,
		0
	));
	assert_ok!(Omnipool::add_token(
		RuntimeOrigin::root(),
		HDX,
		native_price,
		Permill::from_percent(60),
		AccountId::from(ALICE),
	));

	assert_ok!(Omnipool::add_token(
		RuntimeOrigin::root(),
		DOT,
		dot_price,
		Permill::from_percent(60),
		AccountId::from(ALICE),
	));
	assert_ok!(Omnipool::add_token(
		RuntimeOrigin::root(),
		WETH,
		weth_price,
		Permill::from_percent(60),
		AccountId::from(ALICE),
	));

	assert_ok!(Tokens::set_balance(RawOrigin::Root.into(), acc, DAI, stable_amount, 0));
	assert_ok!(Omnipool::add_token(
		RuntimeOrigin::root(),
		DAI,
		stable_price,
		Permill::from_percent(100),
		AccountId::from(ALICE),
	));

	assert_ok!(Balances::force_set_balance(
		RawOrigin::Root.into(),
		Treasury::account_id(),
		TREASURY_ACCOUNT_INIT_BALANCE,
	));
}

// TODO: test that we charge approximatelly same fee on evm as with extrinsics directly
pub fn gas_price() -> U256 {
	// Fetch current base evm fee from storage
	hydradx_runtime::DynamicEvmFee::base_evm_fee()
}

impl MockHandle {
	pub fn new_dispatch(sender: H160, data: Vec<u8>) -> Self {
		Self {
			input: data,
			context: Context {
				address: DISPATCH_ADDR,
				caller: sender,
				apparent_value: U256::zero(),
			},
			code_address: DISPATCH_ADDR,
			is_static: true,
		}
	}
}

pub fn create_dispatch_handle(data: Vec<u8>) -> MockHandle {
	MockHandle::new_dispatch(evm_address(), data)
}

pub fn native_asset_ethereum_address() -> H160 {
	H160::from(hex!("0000000000000000000000000000000100000000"))
}

pub fn dai_ethereum_address() -> H160 {
	H160::from(hex!("0000000000000000000000000000000100000002"))
}

pub fn set_evm_account_currency(currency: AssetId) {
	let set_currency_call =
		RuntimeCall::MultiTransactionPayment(pallet_transaction_multi_payment::Call::set_currency { currency })
			.encode();

	let mut handle = create_dispatch_handle(set_currency_call);
	let precompiles = HydraDXPrecompiles::<hydradx_runtime::Runtime>::new();
	let result = precompiles.execute(&mut handle).unwrap();
	assert_eq!(
		result,
		Ok(PrecompileOutput {
			exit_status: ExitSucceed::Stopped,
			output: Default::default()
		})
	);
}

pub struct MockHandle {
	pub input: Vec<u8>,
	pub context: Context,
	pub code_address: H160,
	pub is_static: bool,
}

impl PrecompileHandle for MockHandle {
	fn call(
		&mut self,
		_: H160,
		_: Option<Transfer>,
		_: Vec<u8>,
		_: Option<u64>,
		_: bool,
		_: &Context,
	) -> (ExitReason, Vec<u8>) {
		unimplemented!()
	}

	fn record_cost(&mut self, _: u64) -> Result<(), ExitError> {
		Ok(())
	}

	fn record_external_cost(
		&mut self,
		_ref_time: Option<u64>,
		_proof_size: Option<u64>,
		_storage_growth: Option<u64>,
	) -> Result<(), ExitError> {
		Ok(())
	}

	fn refund_external_cost(&mut self, _ref_time: Option<u64>, _proof_size: Option<u64>) {}

	fn remaining_gas(&self) -> u64 {
		u64::MAX
	}

	fn log(&mut self, _: H160, _: Vec<H256>, _: Vec<u8>) -> Result<(), ExitError> {
		// no-op: tests using this mock handle don't inspect emitted logs;
		// the precompile (e.g. multicurrency) calls `handle.log(...)` to emit
		// the ERC-20 Transfer event inline, which we accept silently here.
		Ok(())
	}

	fn code_address(&self) -> H160 {
		self.code_address
	}

	fn input(&self) -> &[u8] {
		&self.input
	}

	fn context(&self) -> &Context {
		&self.context
	}

	fn origin(&self) -> H160 {
		todo!()
	}

	fn is_static(&self) -> bool {
		self.is_static
	}

	fn gas_limit(&self) -> Option<u64> {
		None
	}

	fn is_contract_being_constructed(&self, _address: H160) -> bool {
		todo!()
	}
}

fn create_xyk_pool_with_amounts(asset_a: u32, amount_a: u128, asset_b: u32, amount_b: u128) {
	assert_ok!(Currencies::update_balance(
		RuntimeOrigin::root(),
		DAVE.into(),
		asset_a,
		amount_a as i128,
	));
	assert_ok!(Currencies::update_balance(
		RuntimeOrigin::root(),
		DAVE.into(),
		asset_b,
		amount_b as i128,
	));

	assert_ok!(XYK::create_pool(
		RuntimeOrigin::signed(DAVE.into()),
		asset_a,
		amount_a,
		asset_b,
		amount_b,
	));
}

mod evm_error_decoder {
	use super::*;
	use codec::{Decode, DecodeLimit};
	use hydradx_runtime::evm::evm_error_decoder::EvmErrorDecoder;
	use hydradx_runtime::evm::evm_error_decoder::*;
	use hydradx_traits::evm::CallResult;
	use pallet_evm::{ExitError, ExitFatal, ExitReason, ExitRevert, ExitSucceed};
	use proptest::prelude::*;
	use proptest::test_runner::{Config, TestRunner};
	use sp_core::Get;
	use sp_runtime::traits::Convert;
	use sp_runtime::DispatchError;

	fn arbitrary_value() -> impl Strategy<Value = Vec<u8>> {
		prop::collection::vec(any::<u8>(), 0..256)
	}

	fn random_error_string() -> impl Strategy<Value = Vec<u8>> {
		// Fixed 4-byte prefix for Error(string) solidity error
		let prefix: [u8; 4] = [0x08, 0xC3, 0x79, 0xA0];

		// Generate the remaining random bytes (0–252)
		prop::collection::vec(any::<u8>(), 0..252).prop_map(move |mut rest| {
			let mut bytes = Vec::with_capacity(4 + rest.len());
			bytes.extend_from_slice(&prefix);
			bytes.append(&mut rest);
			bytes
		})
	}

	fn arbitrary_contract() -> impl Strategy<Value = sp_core::H160> {
		prop::array::uniform20(any::<u8>()).prop_map(H160::from)
	}

	fn arbitrary_exit_reason() -> impl Strategy<Value = ExitReason> {
		prop_oneof![
			Just(ExitReason::Succeed(ExitSucceed::Stopped)),
			Just(ExitReason::Succeed(ExitSucceed::Returned)),
			Just(ExitReason::Succeed(ExitSucceed::Suicided)),
			Just(ExitReason::Error(ExitError::StackUnderflow)),
			Just(ExitReason::Error(ExitError::StackOverflow)),
			Just(ExitReason::Error(ExitError::InvalidJump)),
			Just(ExitReason::Revert(ExitRevert::Reverted)),
			Just(ExitReason::Fatal(ExitFatal::NotSupported)),
		]
	}

	// Property-based test to ensure EvmErrorDecoder never panics
	// with arbitrary input values, exit reasons, and contract addresses
	proptest! {
		#![proptest_config(ProptestConfig::with_cases(10000))]
		#[test]
		fn evm_error_decoder_never_panics(
			value in arbitrary_value(),
			exit_reason in arbitrary_exit_reason(),
			contract in arbitrary_contract(),
		) {
			let call_result = CallResult {
					exit_reason,
					value,
					contract,
					gas_used: sp_core::U256::zero(),
					gas_limit: sp_core::U256::zero(),				};

			let _result = EvmErrorDecoder::convert(call_result);
		}
	}

	//We set up prop test like this to share state, so we don't need to load snapshot in every run
	#[test]
	fn evm_error_decoder_never_panics_for_borrowing_contract() {
		let successfull_cases = 10000;

		hydra_live_ext(crate::liquidation::PATH_TO_SNAPSHOT).execute_with(|| {
			// We run prop test this way to use the same state of the chain for all run without loading the snapshot again in every run
			let mut runner = TestRunner::new(Config {
				cases: successfull_cases,
				source_file: Some("integration-tests/src/evm.rs"),
				test_name: Some("evm_prop"),
				..Config::default()
			});

			runner
				.run(&random_error_string(), |value| {
					let call_result = CallResult {
						exit_reason: ExitReason::Error(ExitError::Other("Some error".into())),
						value,
						contract: hydradx_runtime::Liquidation::get(),
						gas_used: sp_core::U256::zero(),
						gas_limit: sp_core::U256::zero(),
					};

					let _result = EvmErrorDecoder::convert(call_result);

					Ok(())
				})
				.unwrap();
		});
	}

	#[test]
	fn evm_error_decoder_handles_empty_value() {
		let call_result = CallResult {
			exit_reason: ExitReason::Revert(ExitRevert::Reverted),
			value: vec![],
			contract: sp_core::H160::zero(),
			gas_used: sp_core::U256::zero(),
			gas_limit: sp_core::U256::zero(),
		};

		let _error = EvmErrorDecoder::convert(call_result);
	}

	#[test]
	fn evm_error_decoder_handles_values_shorter_than_function_selector_length() {
		let call_result = CallResult {
			exit_reason: ExitReason::Revert(ExitRevert::Reverted),
			value: vec![0x01, 0x02],
			contract: sp_core::H160::zero(),
			gas_used: sp_core::U256::zero(),
			gas_limit: sp_core::U256::zero(),
		};

		let _error = EvmErrorDecoder::convert(call_result);
	}

	#[test]
	fn decode_should_not_panic_on_deeply_nested_input() {
		// Test 1: Deeply nested payload (simulating stack exhaustion attack)
		let mut nested_payload = vec![0x01];
		for _ in 0..10000 {
			let mut new_layer = vec![0x01];
			new_layer.extend_from_slice(&nested_payload);
			nested_payload = new_layer;
		}

		let result = DispatchError::decode(&mut &nested_payload[..]).unwrap();

		pretty_assertions::assert_eq!(result, DispatchError::CannotLookup);
	}

	#[test]
	fn value_with_max_length_no_truncation_should_not_panic() {
		let value = vec![0xFF; MAX_ERROR_DATA_LENGTH];

		let call_result = CallResult {
			exit_reason: ExitReason::Revert(ExitRevert::Reverted),
			value: value.clone(),
			contract: sp_core::H160::zero(),
			gas_used: sp_core::U256::zero(),
			gas_limit: sp_core::U256::zero(),
		};

		let result = EvmErrorDecoder::convert(call_result);

		assert!(matches!(result, DispatchError::Other(_)));
	}

	#[test]
	fn value_with_max_length_plus_one_should_not_panic() {
		let value = vec![0xFF; MAX_ERROR_DATA_LENGTH + 1]; // 1025 bytes

		let call_result = CallResult {
			exit_reason: ExitReason::Revert(ExitRevert::Reverted),
			value: value.clone(),
			contract: sp_core::H160::zero(),
			gas_used: sp_core::U256::zero(),
			gas_limit: sp_core::U256::zero(),
		};

		let result = EvmErrorDecoder::convert(call_result);

		assert!(matches!(result, DispatchError::Other(_)));
	}

	#[test]
	fn value_with_large_length_should_not_panic() {
		let value = vec![0xAB; 2048]; // 2048 bytes

		let call_result = CallResult {
			exit_reason: ExitReason::Revert(ExitRevert::Reverted),
			value: value.clone(),
			contract: sp_core::H160::zero(),
			gas_used: sp_core::U256::zero(),
			gas_limit: sp_core::U256::zero(),
		};

		let result = EvmErrorDecoder::convert(call_result);

		assert!(matches!(result, DispatchError::Other(_)));
	}

	#[test]
	fn value_with_lenth_minus_one_should_not_panic() {
		let value = vec![0x42; MAX_ERROR_DATA_LENGTH - 1];

		let call_result = CallResult {
			exit_reason: ExitReason::Revert(ExitRevert::Reverted),
			value: value.clone(),
			contract: sp_core::H160::zero(),
			gas_used: sp_core::U256::zero(),
			gas_limit: sp_core::U256::zero(),
		};

		let result = EvmErrorDecoder::convert(call_result);

		assert!(matches!(result, DispatchError::Other(_)));
	}

	#[test]
	fn value_with_extremely_large_length_should_not_panic() {
		let value = vec![0xFF; 10_000]; // 10KB

		let call_result = CallResult {
			exit_reason: ExitReason::Revert(ExitRevert::Reverted),
			value: value.clone(),
			contract: sp_core::H160::zero(),
			gas_used: sp_core::U256::zero(),
			gas_limit: sp_core::U256::zero(),
		};

		let result = EvmErrorDecoder::convert(call_result);

		assert!(matches!(result, DispatchError::Other(_)));
	}

	#[test]
	fn test_off_by_one_boundary() {
		// Test the exact boundary condition
		let sizes = vec![
			MAX_ERROR_DATA_LENGTH - 2,
			MAX_ERROR_DATA_LENGTH - 1,
			MAX_ERROR_DATA_LENGTH,
			MAX_ERROR_DATA_LENGTH + 1,
			MAX_ERROR_DATA_LENGTH + 2,
		];

		for size in sizes {
			let value = vec![0xAA; size];
			let call_result = CallResult {
				exit_reason: ExitReason::Revert(ExitRevert::Reverted),
				value,
				contract: sp_core::H160::zero(),
				gas_used: sp_core::U256::zero(),
				gas_limit: sp_core::U256::zero(),
			};

			let result = EvmErrorDecoder::convert(call_result);

			assert!(matches!(result, DispatchError::Other(_)));
		}
	}

	#[test]
	fn test_scale_decode_invalid_discriminant() {
		// DispatchError enum has valid discriminants 0-12
		// Let's try an invalid discriminant like 0xFF
		let value = vec![0xFF, 0x00, 0x00, 0x00];

		let call_result = CallResult {
			exit_reason: ExitReason::Revert(ExitRevert::Reverted),
			value,
			contract: sp_core::H160::zero(),
			gas_used: sp_core::U256::zero(),
			gas_limit: sp_core::U256::zero(),
		};

		let result = EvmErrorDecoder::convert(call_result);

		assert!(matches!(result, DispatchError::Other(_)));
	}

	#[test]
	fn test_scale_decode_various_invalid_discriminants() {
		let invalid_discriminants = vec![0xFFu8, 0xFE, 0xFD, 0x80, 0x7F, 0x20, 0x15];

		for discriminant in invalid_discriminants {
			let value = vec![discriminant, 0x00, 0x00, 0x00];
			let call_result = CallResult {
				exit_reason: ExitReason::Revert(ExitRevert::Reverted),
				value,
				contract: sp_core::H160::zero(),
				gas_used: sp_core::U256::zero(),
				gas_limit: sp_core::U256::zero(),
			};

			let result = EvmErrorDecoder::convert(call_result);
			assert!(matches!(result, DispatchError::Other(_)));
		}
	}

	#[test]
	fn test_scale_decode_malformed_compact_length() {
		// Compact encoding with invalid length prefix
		// Format: [discriminant, compact_length_bytes..., data...]
		let malformed_values = vec![
			// Length prefix indicates huge size but no data follows
			vec![0x00, 0xFF, 0xFF, 0xFF, 0xFF],
			// Incomplete compact length
			vec![0x00, 0xFD],
			// Length overflow scenario
			vec![0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF],
		];

		for value in malformed_values {
			let call_result = CallResult {
				exit_reason: ExitReason::Revert(ExitRevert::Reverted),
				value,
				contract: sp_core::H160::zero(),
				gas_used: sp_core::U256::zero(),
				gas_limit: sp_core::U256::zero(),
			};

			let result = EvmErrorDecoder::convert(call_result);
			assert!(matches!(result, DispatchError::Other(_)));
		}
	}

	#[test]
	fn test_scale_decode_truncated_data() {
		let truncated_values = vec![
			vec![0x00],             // Just discriminant, no data
			vec![0x03],             // Module error discriminant but no module data
			vec![0x03, 0x00],       // Module error with incomplete data
			vec![0x03, 0x00, 0x00], // Module error with more incomplete data
		];

		for value in truncated_values {
			let call_result = CallResult {
				exit_reason: ExitReason::Revert(ExitRevert::Reverted),
				value,
				contract: sp_core::H160::zero(),
				gas_used: sp_core::U256::zero(),
				gas_limit: sp_core::U256::zero(),
			};

			let result = EvmErrorDecoder::convert(call_result);
			assert!(matches!(result, DispatchError::Other(_)));
		}
	}

	#[test]
	fn test_scale_decode_nested_structure() {
		// Try to create deeply nested structure that might exceed depth limit
		// This simulates a malicious payload trying to exhaust the stack
		let mut nested_data = vec![0x00u8]; // Start with valid discriminant

		// Add many layers of nesting indicators
		nested_data.resize(301, 0x01); // Indicate nested structure

		let call_result = CallResult {
			exit_reason: ExitReason::Revert(ExitRevert::Reverted),
			value: nested_data,
			contract: sp_core::H160::zero(),
			gas_used: sp_core::U256::zero(),
			gas_limit: sp_core::U256::zero(),
		};

		let result = EvmErrorDecoder::convert(call_result);

		assert!(matches!(result, DispatchError::Other(_)));
	}

	#[test]
	fn test_scale_decode_length_overflow() {
		// Try to trigger integer overflow in length calculation
		// Use maximum values for length fields
		let overflow_values = vec![
			// Max u32 as compact length
			vec![0x00, 0x03, 0xFF, 0xFF, 0xFF, 0xFF],
			// Max u64 representation in compact encoding
			vec![0x00, 0x13, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF],
			// Multiple max values
			vec![0xFF; 32],
		];

		for value in overflow_values {
			let call_result = CallResult {
				exit_reason: ExitReason::Revert(ExitRevert::Reverted),
				value,
				contract: sp_core::H160::zero(),
				gas_used: sp_core::U256::zero(),
				gas_limit: sp_core::U256::zero(),
			};

			let result = EvmErrorDecoder::convert(call_result);
			assert!(matches!(result, DispatchError::Other(_)));
		}
	}

	#[test]
	fn test_scale_decode_random_garbage() {
		let garbage_values = vec![
			vec![0xDE, 0xAD, 0xBE, 0xEF],
			vec![0xFF; 100],
			vec![0x00; 100],
			vec![0xAA, 0x55, 0xAA, 0x55, 0xAA, 0x55],
		];

		for value in garbage_values {
			let call_result = CallResult {
				exit_reason: ExitReason::Revert(ExitRevert::Reverted),
				value,
				contract: sp_core::H160::zero(),
				gas_used: sp_core::U256::zero(),
				gas_limit: sp_core::U256::zero(),
			};

			let result = EvmErrorDecoder::convert(call_result);
			assert!(matches!(result, DispatchError::Other(_)));
		}
	}

	#[test]
	fn test_scale_decode_empty_data() {
		// Empty vector should fail to decode but not panic
		let value = vec![];

		let call_result = CallResult {
			exit_reason: ExitReason::Revert(ExitRevert::Reverted),
			value,
			contract: sp_core::H160::zero(),
			gas_used: sp_core::U256::zero(),
			gas_limit: U256::from(400_000),
		};

		let result = EvmErrorDecoder::convert(call_result);

		assert!(matches!(result, DispatchError::Other(_)));
	}

	#[test]
	fn test_scale_decode_all_single_bytes_discriminants() {
		// Test every possible discriminant value
		for byte in 0u8..=255 {
			let value = vec![byte];
			let call_result = CallResult {
				exit_reason: ExitReason::Revert(ExitRevert::Reverted),
				value,
				contract: sp_core::H160::zero(),
				gas_used: sp_core::U256::zero(),
				gas_limit: sp_core::U256::zero(),
			};

			let result = EvmErrorDecoder::convert(call_result);

			assert!(matches!(result, DispatchError::Other(_) | DispatchError::CannotLookup));
		}
	}

	#[test]
	fn test_scale_decode_malicious_payload() {
		let malicious_payloads = [
			// Looks like Module error (discriminant 3) with crafted data
			vec![0x03, 0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x00, 0x00, 0x00],
			// Looks like Other variant (discriminant 0) with invalid string data
			vec![0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF],
			// Token error with invalid nested enum
			vec![0x06, 0xFF, 0xFF, 0xFF, 0xFF],
			// Arithmetic error with invalid nested enum
			vec![0x07, 0xFF, 0xFF, 0xFF, 0xFF],
		];

		for value in malicious_payloads.iter() {
			let call_result = CallResult {
				exit_reason: ExitReason::Revert(ExitRevert::Reverted),
				value: value.clone(),
				contract: sp_core::H160::zero(),
				gas_used: sp_core::U256::zero(),
				gas_limit: sp_core::U256::zero(),
			};

			let _result = EvmErrorDecoder::convert(call_result);
		}
	}

	#[test]
	fn dispatch_decode_with_malformed_scale_payloads_should_not_panic() {
		// Test various malicious/malformed SCALE-encoded payloads
		// that could trigger panics in decode_with_depth_limit
		let test_cases = vec![
			("Empty vector", vec![]),
			("Single invalid discriminant (255)", vec![0xFF]),
			("Invalid discriminant with data", vec![0xFF, 0x00, 0x00, 0x00]),
			("Deeply nested (10000 bytes of 0x01)", vec![0x01; 10000]),
			("Truncated Module error", vec![0x03, 0x00]),
			("Invalid compact length", vec![0x00, 0xFF, 0xFF, 0xFF, 0xFF]),
			("All zeros", vec![0x00; 100]),
			("All ones", vec![0xFF; 100]),
			("Random garbage", vec![0xDE, 0xAD, 0xBE, 0xEF, 0xCA, 0xFE, 0xBA, 0xBE]),
			("Length overflow", vec![0x00, 0x03, 0xFF, 0xFF, 0xFF, 0xFF]),
			(
				"Huge compact (u64 max)",
				vec![0x00, 0x13, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF],
			),
			("Malformed Module error 1", vec![0x03]),
			("Malformed Module error 2", vec![0x03, 0xFF, 0xFF]),
			("Malformed Token error", vec![0x06, 0xFF]),
			("Malformed Arithmetic error", vec![0x07, 0xFF]),
			// Additional edge cases for SCALE decoding
			("Nested depth attack", vec![0x01; 500]),
			("Large compact prefix", vec![0xFF, 0xFF, 0xFF, 0xFF, 0xFF]),
			("Module error with overflow", vec![0x03, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]),
		];

		for (_name, value) in test_cases {
			let call_result = CallResult {
				exit_reason: ExitReason::Revert(ExitRevert::Reverted),
				value,
				contract: sp_core::H160::zero(),
				gas_used: sp_core::U256::zero(),
				gas_limit: sp_core::U256::zero(),
			};

			let _result = EvmErrorDecoder::convert(call_result.clone());
			let _ = DispatchError::decode_with_depth_limit(MAX_DECODE_DEPTH, &mut &call_result.value[..]);
		}
	}

	#[test]
	fn dispatch_decode_cannot_panic_for_different_multi_byte_patterns() {
		for byte1 in [0x00, 0x03, 0x06, 0x07, 0xFF].iter() {
			for byte2 in [0x00, 0xFF].iter() {
				let call_result = CallResult {
					exit_reason: ExitReason::Revert(ExitRevert::Reverted),
					value: vec![*byte1, *byte2],
					contract: sp_core::H160::zero(),
					gas_used: sp_core::U256::zero(),
					gas_limit: sp_core::U256::zero(),
				};

				let _result = EvmErrorDecoder::convert(call_result.clone());

				let _ = DispatchError::decode_with_depth_limit(MAX_DECODE_DEPTH, &mut &call_result.value[..]);
			}
		}
	}

	#[test]
	fn test_aave_error_with_exact_70_bytes_length() {
		TestNet::reset();

		Hydra::execute_with(|| {
			let error_data = create_aave_error_with_exact_length(b"35");
			pretty_assertions::assert_eq!(error_data.len(), 70, "Error data must be exactly 70 bytes");

			let call_result = CallResult {
				exit_reason: ExitReason::Succeed(ExitSucceed::Returned),
				value: error_data,
				contract: hydradx_runtime::Liquidation::get(),
				gas_used: sp_core::U256::zero(),
				gas_limit: sp_core::U256::zero(),
			};

			let result = EvmErrorDecoder::convert(call_result);

			pretty_assertions::assert_eq!(
				result,
				pallet_dispatcher::Error::<hydradx_runtime::Runtime>::AaveHealthFactorLowerThanLiquidationThreshold
					.into()
			);
		});
	}

	#[test]
	fn test_non_aave_contract_with_70_bytes_falls_back_to_generic() {
		TestNet::reset();

		Hydra::execute_with(|| {
			// With non-AAVE contract address, should fall back to generic error
			let error_data = create_aave_error_with_exact_length(b"35");

			let call_result = CallResult {
				exit_reason: ExitReason::Succeed(ExitSucceed::Returned),
				value: error_data,
				contract: H160::from_low_u64_be(12345), // Different contract
				gas_used: sp_core::U256::zero(),
				gas_limit: sp_core::U256::zero(),
			};

			let result = EvmErrorDecoder::convert(call_result);

			assert!(matches!(result, DispatchError::Other(_)));
		});
	}

	fn create_aave_error_with_exact_length(error_code: &[u8; 2]) -> Vec<u8> {
		let mut error_data = vec![0u8; 70];

		// Set Error(string) selector [0x08, 0xC3, 0x79, 0xA0]
		error_data[0..4].copy_from_slice(&[0x08, 0xC3, 0x79, 0xA0]);

		// Bytes 4-65: padding (62 bytes of zeros is fine for testing)

		// Bytes 66-67: Error string length marker [0x00, 0x02]
		error_data[66] = 0x00;
		error_data[67] = 0x02;

		// Bytes 68-69: Error code (e.g., b"35")
		error_data[68] = error_code[0];
		error_data[69] = error_code[1];

		assert!(error_data.len() == 70, "Error data must be exactly 70 bytes");

		error_data
	}
}

mod proxy_fee_payer {
	use crate::evm::init_omnipool_with_oracle_for_block_10;
	use crate::polkadot_test_net::*;
	use frame_support::assert_ok;
	use hex_literal::hex;
	use hydradx_runtime::evm::precompiles::DISPATCH_ADDR;
	use hydradx_runtime::evm::{clear_evm_fee_payer, evm_fee_payer, set_evm_fee_payer};
	use hydradx_runtime::{Currencies, Dispatcher, Proxy, ProxyType, RuntimeCall, RuntimeOrigin, Tokens, EVM};
	use orml_traits::MultiCurrency;
	use pallet_evm::FeeCalculator;
	use sp_core::{H160, U256};
	use xcm_emulator::TestExt;

	#[test]
	fn dispatch_with_fee_payer_should_charge_controller() {
		TestNet::reset();

		Hydra::execute_with(|| {
			init_omnipool_with_oracle_for_block_10();

			let evm_addr = evm_address();
			let evm_acc = evm_account();
			let controller: AccountId = ALICE.into();

			assert_ok!(Currencies::update_balance(
				RuntimeOrigin::root(),
				evm_acc.clone(),
				WETH,
				100_000 * UNITS as i128,
			));
			assert_ok!(Currencies::update_balance(
				RuntimeOrigin::root(),
				evm_acc.clone(),
				0,
				100_000 * UNITS as i128,
			));
			assert_ok!(Currencies::update_balance(
				RuntimeOrigin::root(),
				controller.clone(),
				WETH,
				100_000 * UNITS as i128,
			));

			assert_ok!(Proxy::add_proxy(
				RuntimeOrigin::signed(evm_acc.clone()),
				controller.clone(),
				ProxyType::Any,
				0,
			));

			let controller_weth_before = Tokens::free_balance(WETH, &controller);
			let controller_hdx_before = hydradx_runtime::Balances::free_balance(&controller);
			let evm_acc_weth_before = Tokens::free_balance(WETH, &evm_acc);

			let (gas_price, _) = hydradx_runtime::DynamicEvmFee::min_gas_price();

			let evm_call = RuntimeCall::EVM(pallet_evm::Call::call {
				source: evm_addr,
				target: H160::from_low_u64_be(0x1234),
				input: vec![],
				value: U256::from(0),
				gas_limit: 100_000,
				max_fee_per_gas: gas_price,
				max_priority_fee_per_gas: None,
				nonce: Some(U256::zero()),
				access_list: vec![],
				authorization_list: vec![],
			});

			let proxy_call = RuntimeCall::Proxy(pallet_proxy::Call::proxy {
				real: evm_acc.clone(),
				force_proxy_type: None,
				call: Box::new(evm_call),
			});

			assert_ok!(Dispatcher::dispatch_with_fee_payer(
				RuntimeOrigin::signed(controller.clone()),
				Box::new(proxy_call),
			));

			assert_eq!(evm_fee_payer(), None);

			let controller_weth_after = Tokens::free_balance(WETH, &controller);
			let controller_hdx_after = hydradx_runtime::Balances::free_balance(&controller);
			let evm_acc_weth_after = Tokens::free_balance(WETH, &evm_acc);

			assert_eq!(
				evm_acc_weth_after, evm_acc_weth_before,
				"EVM source WETH should be unchanged when fee payer override is active"
			);

			let controller_charged =
				controller_weth_after < controller_weth_before || controller_hdx_after < controller_hdx_before;
			assert!(
				controller_charged,
				"Controller should have been charged gas fees. WETH: {controller_weth_before} -> {controller_weth_after}, HDX: {controller_hdx_before} -> {controller_hdx_after}",
			);
		});
	}

	#[test]
	fn direct_evm_call_should_not_be_affected_by_fee_payer_override() {
		TestNet::reset();

		Hydra::execute_with(|| {
			let evm_addr = evm_address();
			let evm_acc = evm_account();

			assert_ok!(Currencies::update_balance(
				RuntimeOrigin::root(),
				evm_acc.clone(),
				WETH,
				100_000 * UNITS as i128,
			));

			let weth_before = Tokens::free_balance(WETH, &evm_acc);

			assert_eq!(evm_fee_payer(), None);

			let data =
				hex!["4d0045544800d1820d45118d78d091e685490c674d7596e62d1f0000000000000000140000000f0000c16ff28623"]
					.to_vec();
			let (gas_price, _) = hydradx_runtime::DynamicEvmFee::min_gas_price();

			assert_ok!(EVM::call(
				evm_signed_origin(evm_addr),
				evm_addr,
				DISPATCH_ADDR,
				data,
				U256::from(0),
				1_000_000,
				gas_price * 10,
				None,
				Some(U256::zero()),
				[].into(),
				vec![],
			));

			let weth_after = Tokens::free_balance(WETH, &evm_acc);
			assert!(
				weth_after < weth_before,
				"EVM source should have been charged gas fees directly"
			);
		});
	}

	#[test]
	fn dispatch_with_fee_payer_charges_controller_not_evm_source() {
		TestNet::reset();

		Hydra::execute_with(|| {
			init_omnipool_with_oracle_for_block_10();

			let evm_addr = evm_address();
			let evm_acc = evm_account();
			let controller: AccountId = [99u8; 32].into();

			assert_ok!(Currencies::update_balance(
				RuntimeOrigin::root(),
				evm_acc.clone(),
				WETH,
				100_000 * UNITS as i128,
			));
			assert_ok!(Currencies::update_balance(
				RuntimeOrigin::root(),
				evm_acc.clone(),
				0,
				100_000 * UNITS as i128,
			));

			assert_ok!(Proxy::add_proxy(
				RuntimeOrigin::signed(evm_acc.clone()),
				controller.clone(),
				ProxyType::Any,
				0,
			));

			assert_ok!(Currencies::update_balance(
				RuntimeOrigin::root(),
				controller.clone(),
				0,
				100_000 * UNITS as i128,
			));

			let (gas_price, _) = hydradx_runtime::DynamicEvmFee::min_gas_price();

			let evm_call = RuntimeCall::EVM(pallet_evm::Call::call {
				source: evm_addr,
				target: H160::from_low_u64_be(0x1234),
				input: vec![],
				value: U256::from(0),
				gas_limit: 100_000,
				max_fee_per_gas: gas_price,
				max_priority_fee_per_gas: None,
				nonce: Some(U256::zero()),
				access_list: vec![],
				authorization_list: vec![],
			});

			let proxy_call = RuntimeCall::Proxy(pallet_proxy::Call::proxy {
				real: evm_acc.clone(),
				force_proxy_type: None,
				call: Box::new(evm_call),
			});

			let evm_acc_weth_before = Tokens::free_balance(WETH, &evm_acc);

			assert_ok!(Dispatcher::dispatch_with_fee_payer(
				RuntimeOrigin::signed(controller.clone()),
				Box::new(proxy_call),
			));

			assert_eq!(evm_fee_payer(), None);

			let evm_acc_weth_after = Tokens::free_balance(WETH, &evm_acc);
			assert_eq!(
				evm_acc_weth_after, evm_acc_weth_before,
				"EVM source (pureProxy) WETH should be unchanged — controller pays via HDX"
			);
		});
	}

	#[test]
	fn fee_payer_override_is_cleared_after_dispatch() {
		TestNet::reset();

		Hydra::execute_with(|| {
			let controller: AccountId = ALICE.into();

			assert_eq!(evm_fee_payer(), None);

			// Manually test set/clear still works
			set_evm_fee_payer(controller.clone());
			assert_eq!(evm_fee_payer(), Some(controller));

			clear_evm_fee_payer();
			assert_eq!(evm_fee_payer(), None);
		});
	}
}

mod evm_call_value {
	use super::{init_omnipool_with_oracle_for_block_10, set_evm_account_currency};
	use crate::polkadot_test_net::*;
	use fp_rpc::runtime_decl_for_ethereum_runtime_rpc_api::EthereumRuntimeRPCApi;
	use frame_support::dispatch::DispatchResultWithPostInfo;
	use frame_support::traits::fungible::Inspect;
	use frame_support::traits::tokens::{Fortitude, Preservation};
	use frame_support::{assert_noop, assert_ok};
	use frame_system::RawOrigin;
	use hydradx_adapters::price::ConvertBalance;
	use hydradx_runtime::evm::evm_fee_payer;
	use hydradx_runtime::types::TenMinutesOraclePrice;
	use hydradx_runtime::{
		Balances, Currencies, Dispatcher, DynamicEvmFee, Proxy, ProxyType, Runtime, RuntimeCall, RuntimeOrigin, Tokens,
		EVM,
	};
	use orml_traits::{GetByKey, MultiCurrency};
	use pallet_evm::{ExitError, ExitReason, FeeCalculator};
	use pretty_assertions::assert_eq;
	use primitives::Balance;
	use sp_core::U256;
	use sp_runtime::traits::Convert;
	use xcm_emulator::TestExt;

	const GAS_LIMIT: u64 = 100_000;

	fn gas_price() -> U256 {
		DynamicEvmFee::min_gas_price().0
	}

	fn max_gas_fee() -> Balance {
		(gas_price() * U256::from(GAS_LIMIT)).as_u128()
	}

	fn weth_ed() -> Balance {
		<Runtime as orml_tokens::Config>::ExistentialDeposits::get(&WETH)
	}

	fn set_weth(who: AccountId, amount: Balance) {
		assert_ok!(Tokens::set_balance(RawOrigin::Root.into(), who, WETH, amount, 0));
	}

	fn set_hdx(who: AccountId, amount: Balance) {
		assert_ok!(Balances::force_set_balance(RawOrigin::Root.into(), who, amount));
	}

	fn spendable_hdx_in_weth(who: &AccountId) -> Balance {
		let hdx = Balances::reducible_balance(who, Preservation::Preserve, Fortitude::Polite);
		ConvertBalance::<TenMinutesOraclePrice>::convert((HDX, WETH, hdx))
			.expect("HDX/WETH oracle price is populated")
			.0
	}

	fn assert_hdx_covers_only_gas(who: &AccountId, value: Balance) {
		let hdx_in_weth = spendable_hdx_in_weth(who);
		assert!(hdx_in_weth >= max_gas_fee());
		assert!(hdx_in_weth < value);
	}

	fn send_value(value: Balance) -> DispatchResultWithPostInfo {
		EVM::call(
			evm_signed_origin(evm_address()),
			evm_address(),
			evm_address2(),
			vec![],
			U256::from(value),
			GAS_LIMIT,
			gas_price(),
			None,
			None,
			vec![],
			vec![],
		)
	}

	#[test]
	fn evm_call_should_transfer_value_when_fee_currency_covers_only_gas() {
		TestNet::reset();

		Hydra::execute_with(|| {
			init_omnipool_with_oracle_for_block_10();
			set_evm_account_currency(HDX);

			let value = to_ether(1);
			set_weth(evm_account(), value + weth_ed());
			set_hdx(evm_account(), 10 * UNITS);
			assert_hdx_covers_only_gas(&evm_account(), value);
			let recipient_weth = Currencies::free_balance(WETH, &evm_account2());

			assert_ok!(send_value(value));

			assert_eq!(Currencies::free_balance(WETH, &evm_account2()), recipient_weth + value);
			assert_eq!(Currencies::free_balance(WETH, &evm_account()), weth_ed());
			assert!(Balances::free_balance(evm_account()) < 10 * UNITS);
		});
	}

	#[test]
	fn eth_call_should_succeed_when_fee_currency_covers_only_gas() {
		TestNet::reset();

		Hydra::execute_with(|| {
			init_omnipool_with_oracle_for_block_10();
			set_evm_account_currency(HDX);

			let value = to_ether(1);
			set_weth(evm_account(), value + weth_ed());
			set_hdx(evm_account(), 10 * UNITS);
			assert_hdx_covers_only_gas(&evm_account(), value);

			let info = Runtime::call(
				evm_address(),
				evm_address2(),
				vec![],
				U256::from(value),
				GAS_LIMIT.into(),
				Some(gas_price()),
				None,
				None,
				false,
				None,
				None,
			)
			.unwrap();

			assert!(info.exit_reason.is_succeed());
		});
	}

	#[test]
	fn evm_call_should_fail_when_neither_weth_nor_fee_currency_covers_value() {
		TestNet::reset();

		Hydra::execute_with(|| {
			init_omnipool_with_oracle_for_block_10();
			set_evm_account_currency(HDX);

			let value = to_ether(1);
			set_weth(evm_account(), value / 2);
			set_hdx(evm_account(), 10 * UNITS);
			assert_hdx_covers_only_gas(&evm_account(), value / 2);

			assert_noop!(
				send_value(value).map_err(|e| e.error),
				pallet_evm::Error::<Runtime>::BalanceLow
			);
		});
	}

	#[test]
	fn evm_call_should_fail_when_value_is_covered_only_by_weth_and_fee_currency_combined() {
		TestNet::reset();

		Hydra::execute_with(|| {
			init_omnipool_with_oracle_for_block_10();
			set_evm_account_currency(HDX);

			set_hdx(evm_account(), 1_000 * UNITS);
			let hdx_in_weth = spendable_hdx_in_weth(&evm_account());
			let value = hdx_in_weth;
			let spendable_weth = value / 2;
			set_weth(evm_account(), spendable_weth + weth_ed());
			assert!(hdx_in_weth < max_gas_fee() + value);
			assert!(hdx_in_weth + spendable_weth >= max_gas_fee() + value);

			assert_noop!(
				send_value(value).map_err(|e| e.error),
				pallet_evm::Error::<Runtime>::BalanceLow
			);
		});
	}

	#[test]
	fn evm_call_should_reach_evm_when_fee_currency_covers_value_above_weth() {
		TestNet::reset();

		Hydra::execute_with(|| {
			init_omnipool_with_oracle_for_block_10();
			set_evm_account_currency(HDX);

			let value = max_gas_fee();
			set_weth(evm_account(), value / 2);
			set_hdx(evm_account(), 1_000 * UNITS);
			assert!(spendable_hdx_in_weth(&evm_account()) >= max_gas_fee() + value);
			let recipient_weth = Currencies::free_balance(WETH, &evm_account2());

			assert_ok!(send_value(value));

			assert_eq!(
				Dispatcher::last_evm_call_exit_reason(),
				Some(ExitReason::Error(ExitError::OutOfFund))
			);
			assert_eq!(Currencies::free_balance(WETH, &evm_account2()), recipient_weth);
			assert_eq!(Currencies::free_balance(WETH, &evm_account()), value / 2);
		});
	}

	#[test]
	fn evm_call_should_fail_when_weth_fee_account_is_short_of_gas_plus_value() {
		TestNet::reset();

		Hydra::execute_with(|| {
			init_omnipool_with_oracle_for_block_10();

			let value = to_ether(1);
			set_weth(evm_account(), weth_ed() + max_gas_fee() + value - 1);
			set_hdx(evm_account(), 1_000 * UNITS);

			assert_noop!(
				send_value(value).map_err(|e| e.error),
				pallet_evm::Error::<Runtime>::BalanceLow
			);
		});
	}

	#[test]
	fn evm_call_should_transfer_value_when_weth_fee_account_covers_gas_plus_value() {
		TestNet::reset();

		Hydra::execute_with(|| {
			init_omnipool_with_oracle_for_block_10();

			let value = to_ether(1);
			set_weth(evm_account(), weth_ed() + max_gas_fee() + value);
			let recipient_weth = Currencies::free_balance(WETH, &evm_account2());

			assert_ok!(send_value(value));

			assert_eq!(Currencies::free_balance(WETH, &evm_account2()), recipient_weth + value);
		});
	}

	#[test]
	fn dispatch_with_fee_payer_should_take_value_from_source_when_fee_payer_holds_no_weth() {
		TestNet::reset();

		Hydra::execute_with(|| {
			init_omnipool_with_oracle_for_block_10();

			let fee_payer: AccountId = [99u8; 32].into();
			let value = to_ether(1);
			set_weth(evm_account(), value + weth_ed());
			set_hdx(evm_account(), 100_000 * UNITS);
			set_hdx(fee_payer.clone(), 10 * UNITS);
			assert_hdx_covers_only_gas(&fee_payer, value);
			assert_eq!(Currencies::free_balance(WETH, &fee_payer), 0);

			assert_ok!(Proxy::add_proxy(
				RuntimeOrigin::signed(evm_account()),
				fee_payer.clone(),
				ProxyType::Any,
				0,
			));
			let source_hdx = Balances::free_balance(evm_account());
			let recipient_weth = Currencies::free_balance(WETH, &evm_account2());

			let evm_call = RuntimeCall::EVM(pallet_evm::Call::call {
				source: evm_address(),
				target: evm_address2(),
				input: vec![],
				value: U256::from(value),
				gas_limit: GAS_LIMIT,
				max_fee_per_gas: gas_price(),
				max_priority_fee_per_gas: None,
				nonce: None,
				access_list: vec![],
				authorization_list: vec![],
			});
			assert_ok!(Dispatcher::dispatch_with_fee_payer(
				RuntimeOrigin::signed(fee_payer.clone()),
				Box::new(RuntimeCall::Proxy(pallet_proxy::Call::proxy {
					real: evm_account(),
					force_proxy_type: None,
					call: Box::new(evm_call),
				})),
			));

			assert_eq!(Currencies::free_balance(WETH, &evm_account2()), recipient_weth + value);
			assert_eq!(Currencies::free_balance(WETH, &evm_account()), weth_ed());
			assert_eq!(Balances::free_balance(evm_account()), source_hdx);
			assert!(Balances::free_balance(&fee_payer) < 10 * UNITS);
			assert_eq!(evm_fee_payer(), None);
		});
	}
}
