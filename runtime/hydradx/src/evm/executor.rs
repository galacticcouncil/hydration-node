use evm::ExitFatal::Other;
use evm::{
	executor::stack::{StackExecutor, StackSubstateMetadata},
	ExitError, ExitReason,
};
use fp_evm::Vicinity;
use fp_evm::WeightInfo;
use frame_support::storage::with_transaction;
use frame_support::traits::Get;
use frame_support::weights::Weight;
use frame_system;
use hydradx_traits::evm::{nested_evm, CallContext, CallResult, EVM};
use pallet_evm::runner::stack::SubstrateStackState;
use pallet_evm::{
	self, runner::Runner as EvmRunnerT, AccountProvider as EvmAccountProviderT, AddressMapping as EvmAddressMappingT,
};
use pallet_evm::{AccountProvider, AddressMapping, Config, GasWeightMapping};
use sp_core::{H160, U256};
use sp_runtime::{DispatchError, TransactionOutcome};
use sp_std::vec;
use sp_std::vec::Vec;

pub type BalanceOf<T> =
	<<T as pallet_evm::Config>::Currency as frame_support::traits::Currency<pallet_evm::AccountIdOf<T>>>::Balance;
pub type NonceIdOf<T> = <<T as Config>::AccountProvider as AccountProvider>::Nonce;

/// tracks a nested call's proof size, limited only by the active meter's proof budget: the fixed gas
/// limits of nested calls budget standard gas, not proof
fn nested_weight_limit(proof_limit: Option<u64>) -> Weight {
	Weight::from_parts(u64::MAX, proof_limit.unwrap_or(u64::MAX))
}

/// reports a finished nested call to the active nested-evm meter; `gas` is standard gas within the
/// call's own limit (the dispatcher charges extra gas in full), proof size goes separately
/// under a budget, an out-of-gas error or an empty revert (how a proxy reports its delegate running
/// out) means the caller ran out, not that the call failed
fn report_nested<T: Config>(gas: u64, result: &CallResult, proof_size: u64, capped: bool) {
	let ref_time = <T as Config>::GasWeightMapping::gas_to_weight(gas, false).ref_time();
	let ran_out = match result.exit_reason {
		ExitReason::Error(ExitError::OutOfGas) => true,
		ExitReason::Revert(_) => result.value.is_empty(),
		_ => false,
	};
	nested_evm::record(gas, Weight::from_parts(ref_time, proof_size), capped && ran_out);
}

pub struct Executor<R>(sp_std::marker::PhantomData<R>);

impl<T> Executor<T>
where
	T: Config + frame_system::Config,
	BalanceOf<T>: TryFrom<U256> + Into<U256>,
	T::AddressMapping: AddressMapping<T::AccountId>,
	pallet_evm::AccountIdOf<T>: From<T::AccountId>,
	NonceIdOf<T>: Into<T::Nonce>,
{
	pub fn execute<'config, F>(origin: H160, gas: u64, proof_limit: Option<u64>, f: F) -> CallResult
	where
		F: for<'precompiles> FnOnce(
			&mut StackExecutor<'config, 'precompiles, SubstrateStackState<'_, 'config, T>, T::PrecompilesType>,
		) -> CallResult,
	{
		let gas_price = U256::one();
		let vicinity = Vicinity { gas_price, origin };

		let config = <T as Config>::config();
		let precompiles = T::PrecompilesValue::get();
		let metadata = StackSubstateMetadata::new(gas, config);
		let weight_info =
			WeightInfo::new_from_weight_limit(Some(nested_weight_limit(proof_limit)), Some(0)).unwrap_or(None);
		let state = SubstrateStackState::new(&vicinity, metadata, weight_info, None, None);
		let account = T::AddressMapping::into_account_id(origin);
		let nonce = T::AccountProvider::account_nonce(&account.clone().into());
		let mut executor = StackExecutor::new_with_precompiles(state, config, &precompiles);
		let result = f(&mut executor);
		frame_system::Account::<T>::mutate(account.clone(), |a| a.nonce = nonce.into());
		result
	}
}

impl<T> EVM<CallResult> for Executor<T>
where
	T: frame_system::Config + pallet_evm::Config + pallet_dispatcher::Config,
	BalanceOf<T>: TryFrom<U256> + Into<U256> + Default,
	NonceIdOf<T>: Into<T::Nonce>,
	T::AddressMapping: AddressMapping<T::AccountId>,
	pallet_evm::AccountIdOf<T>: From<T::AccountId>,
{
	fn call(context: CallContext, data: Vec<u8>, value: U256, gas: u64) -> CallResult {
		let extra_gas = pallet_dispatcher::Pallet::<T>::extra_gas();
		let limits = nested_evm::limits(gas.saturating_add(extra_gas));
		let gas_limit = limits.gas_limit;
		log::trace!(target: "evm::executor", "Call with extra gas {extra_gas:?}");

		let source_evm_address = context.sender;
		let source_account_id = T::AddressMapping::into_account_id(source_evm_address);
		let original_nonce = frame_system::Pallet::<T>::account_nonce(source_account_id.clone());

		let evm_config = <T as pallet_evm::Config>::config();

		let call_info_result = T::Runner::call(
			source_evm_address,
			context.contract,
			data,
			value,
			gas_limit,
			Some(U256::zero()), // max_fee_per_gas
			None,               // max_priority_fee_per_gas
			None,               // nonce
			vec![],
			vec![],
			false, // is_transactional - we dont need to check for  EIP-3607, and it also makes the payed fee zeo
			false, // validate
			Some(nested_weight_limit(limits.proof_limit)),
			Some(0), // proof_size_base_cost
			None,    // state_override
			evm_config,
		);

		let (standard_gas, proof_size) = match &call_info_result {
			Ok(info) => (
				info.used_gas.standard.try_into().unwrap_or(u64::MAX),
				info.weight_info
					.as_ref()
					.and_then(|w| w.proof_size_usage)
					.unwrap_or_default(),
			),
			Err(_) => (0, 0),
		};
		let metered = |result: CallResult| {
			report_nested::<T>(standard_gas.min(gas), &result, proof_size, limits.capped);
			result
		};

		frame_system::Account::<T>::mutate(source_account_id.clone(), |a| a.nonce = original_nonce);

		metered(match call_info_result {
			Ok(info) => {
				log::trace!(target: "evm::executor", "Call executed - used gas {:?}", info.used_gas);
				if extra_gas > 0 {
					match u64::try_from(info.used_gas.standard) {
						Ok(standard_gas_u64) => {
							let extra_gas_used = standard_gas_u64.saturating_sub(gas);
							log::trace!(target: "evm::executor", "Used extra gas -{extra_gas_used:?}");
							pallet_dispatcher::Pallet::<T>::decrease_extra_gas(extra_gas_used);
						}
						Err(_) => {
							log::error!(target: "evm::executor", "Gas value too large to fit into u64");
							let exit_reason = ExitReason::Error(ExitError::OutOfGas);
							return metered(CallResult {
								exit_reason,
								value: Vec::new(),
								contract: context.contract,
								gas_used: U256::from(gas_limit),
								gas_limit: U256::from(gas_limit),
							});
						}
					}
				}
				CallResult {
					exit_reason: info.exit_reason,
					value: info.value,
					contract: context.contract,
					gas_used: info.used_gas.standard,
					gas_limit: U256::from(gas_limit),
				}
			}
			Err(runner_error) => {
				log::error!(target: "evm_executor", "EVM call failed: {:?}", runner_error.error.into());
				// Map RunnerError to a generic EVM execution failure
				let exit_reason = ExitReason::Error(ExitError::Other(sp_std::borrow::Cow::Borrowed("EVM Call failed")));
				CallResult {
					exit_reason,
					value: Vec::new(),
					contract: context.contract,
					gas_used: U256::zero(),
					gas_limit: U256::from(gas_limit),
				}
			}
		})
	}

	fn view(context: CallContext, data: Vec<u8>, gas: u64) -> CallResult {
		let extra_gas = pallet_dispatcher::Pallet::<T>::extra_gas();
		let limits = nested_evm::limits(gas.saturating_add(extra_gas));
		let gas_limit = limits.gas_limit;
		let mut proof_size = 0u64;
		log::trace!(target: "evm::executor", "View call with extra gas {extra_gas:?}");

		let mut extra_gas_used = 0u64;

		let result = with_transaction(|| {
			let result = Self::execute(context.origin, gas_limit, limits.proof_limit, |executor| {
				let result = executor.transact_call(
					context.sender,
					context.contract,
					U256::zero(),
					data,
					gas_limit,
					vec![],
					vec![],
				);
				let gas_used_val = executor.used_gas();
				proof_size = executor
					.state()
					.weight_info()
					.and_then(|w| w.proof_size_usage)
					.unwrap_or_default();
				if extra_gas > 0 {
					extra_gas_used = gas_used_val.saturating_sub(gas);
					log::trace!(target: "evm::executor", "View used extra gas -{extra_gas_used:?}");
				}
				CallResult {
					exit_reason: result.0,
					value: result.1,
					contract: context.contract,
					gas_used: U256::from(gas_used_val),
					gas_limit: U256::from(gas_limit),
				}
			});
			TransactionOutcome::Rollback(Ok::<CallResult, DispatchError>(result))
		})
		.unwrap_or(CallResult {
			exit_reason: ExitReason::Fatal(Other("TransactionalError".into())),
			value: Vec::new(),
			contract: context.contract,
			gas_used: U256::zero(),
			gas_limit: U256::zero(),
		});

		if extra_gas_used > 0 {
			log::trace!(target: "evm::executor", "Used extra gas -{extra_gas_used:?}");
			pallet_dispatcher::Pallet::<T>::decrease_extra_gas(extra_gas_used);
		}
		let standard_gas = result.gas_used.try_into().unwrap_or(u64::MAX);
		report_nested::<T>(standard_gas.min(gas), &result, proof_size, limits.capped);
		result
	}
}
