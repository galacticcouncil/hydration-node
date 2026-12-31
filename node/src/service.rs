// This file is part of HydraDX-node.

// Copyright (C) 2020-2021  Intergalactic, Limited (GIB).
// SPDX-License-Identifier: Apache-2.0

// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! Service and ServiceFactory implementation. Specialized wrapper over substrate service.

#![allow(clippy::all)]

use codec::{Decode, Encode};
use hydradx_runtime::{
	opaque::{Block, Hash},
	RuntimeApi,
};
use std::{sync::Arc, time::Duration};

use cumulus_client_cli::CollatorOptions;
use cumulus_client_collator::service::CollatorService;
use cumulus_client_consensus_aura::collators::slot_based::{SlotBasedBlockImport, SlotBasedBlockImportHandle};
use cumulus_client_consensus_common::ParachainBlockImport as TParachainBlockImport;
use cumulus_client_service::{
	build_network, build_relay_chain_interface, prepare_node_config, start_relay_chain_tasks, BuildNetworkParams,
	CollatorSybilResistance, DARecoveryProfile, ParachainTracingExecuteBlock, StartRelayChainTasksParams,
};
use cumulus_primitives_core::{
	relay_chain::{CollatorPair, ValidationCode},
	ParaId,
};
use cumulus_relay_chain_interface::RelayChainInterface;

use fc_db::kv::Backend as FrontierBackend;
use fc_rpc_core::types::{FeeHistoryCache, FilterPool};
use fp_self_contained::SelfContainedCall;
use frame_support::traits::GetCallMetadata;
use sc_client_api::Backend;
use sc_consensus::ImportQueue;
use sc_executor::{HeapAllocStrategy, WasmExecutor, DEFAULT_HEAP_ALLOC_STRATEGY};
use sc_network::{NetworkBlock, PeerId};
use sc_service::{Configuration, PartialComponents, TFullBackend, TFullClient, TaskManager};
use sc_telemetry::{Telemetry, TelemetryHandle, TelemetryWorker, TelemetryWorkerHandle};
use sc_transaction_pool_api::OffchainTransactionPoolFactory;
use sp_blockchain::{
	EvmTransactionDetail, TransactionDetail, TransactionDetailProvider, TransactionPriorityModifier,
	TransactionTypeDetail,
};
use sp_keystore::KeystorePtr;
use sp_runtime::traits::Block as BlockT;
use std::{collections::BTreeMap, sync::Mutex};
use substrate_prometheus_endpoint::Registry;

pub(crate) mod evm;
use crate::{cerebro_guard, chain_spec, cli, ice_solver_worker, rpc};

pub(crate) type ParachainClient = TFullClient<
	Block,
	RuntimeApi,
	WasmExecutor<(
		cumulus_client_service::ParachainHostFunctions,
		frame_benchmarking::benchmarking::HostFunctions,
	)>,
>;

type ParachainBackend = TFullBackend<Block>;

type ParachainBlockImport =
	TParachainBlockImport<Block, SlotBasedBlockImport<Block, Arc<ParachainClient>, ParachainClient>, ParachainBackend>;

// Updating the file is not enough. The client needs to be rebuilt.
const TX_PRIORITY_JSON: &str = include_str!("./tx_priority.json");

pub struct TxDetailProvider;
impl TransactionDetailProvider for TxDetailProvider {
	type Block = Block;

	fn get_transaction_detail(&self, tx: &<Self::Block as BlockT>::Extrinsic) -> Option<TransactionDetail> {
		let opaque_tx_encoded = tx.encode();
		let tx = hydradx_runtime::HydraUncheckedExtrinsic::decode(&mut &*opaque_tx_encoded).ok()?;
		let call_metadata = tx.0.function.get_call_metadata();

		match tx.0.function {
			hydradx_runtime::RuntimeCall::Ethereum(pallet_ethereum::Call::transact { ref transaction }) => {
				if let Some(Ok(signer)) = tx.0.function.check_self_contained() {
					let action = match transaction.clone() {
						pallet_ethereum::Transaction::Legacy(legacy_transaction) => legacy_transaction.action,
						pallet_ethereum::Transaction::EIP2930(eip2930_transaction) => eip2930_transaction.action,
						pallet_ethereum::Transaction::EIP1559(eip1559_transaction) => eip1559_transaction.action,
						pallet_ethereum::Transaction::EIP7702(_) => return None, // EIP7702 not supported
					};
					let maybe_call_address = match action {
						pallet_ethereum::TransactionAction::Call(call_address) => Some(call_address),
						_ => None,
					};

					Some(TransactionDetail {
						module: call_metadata.pallet_name,
						extrinsic: call_metadata.function_name,
						transaction_data: Some(TransactionTypeDetail::Evm(EvmTransactionDetail {
							call_address: maybe_call_address,
							signer,
						})),
					})
				} else {
					None
				}
			}
			_ => Some(TransactionDetail {
				module: call_metadata.pallet_name,
				extrinsic: call_metadata.function_name,
				transaction_data: None,
			}),
		}
	}
}

/// Starts a `ServiceBuilder` for a full service.
///
/// Use this macro if you don't actually need the full service, but just the builder in order to
/// be able to perform chain operations.
pub fn new_partial(
	config: &Configuration,
	no_tx_priority_override: bool,
) -> Result<
	PartialComponents<
		ParachainClient,
		ParachainBackend,
		(),
		sc_consensus::DefaultImportQueue<Block>,
		sc_transaction_pool::TransactionPoolHandle<Block, ParachainClient>,
		(
			evm::BlockImport<Block, ParachainBlockImport, ParachainClient>,
			SlotBasedBlockImportHandle<Block>,
			Option<Telemetry>,
			Option<TelemetryWorkerHandle>,
			Arc<FrontierBackend<Block, ParachainClient>>,
			FilterPool,
			FeeHistoryCache,
		),
	>,
	sc_service::Error,
> {
	let telemetry = config
		.telemetry_endpoints
		.clone()
		.filter(|x| !x.is_empty())
		.map(|endpoints| -> Result<_, sc_telemetry::Error> {
			let worker = TelemetryWorker::new(16)?;
			let telemetry = worker.handle().new_telemetry(endpoints);
			Ok((worker, telemetry))
		})
		.transpose()?;

	let heap_pages = config
		.executor
		.default_heap_pages
		.map_or(DEFAULT_HEAP_ALLOC_STRATEGY, |h| HeapAllocStrategy::Static {
			extra_pages: h as _,
		});

	// The upstream default runtime cache size (2) is too small for nodes serving
	// historical state across runtime upgrades: the hot working set spans several
	// runtime versions, so a cache of 2 evicts and re-prepares WASM runtimes
	// constantly and exhausts the instance pool under indexer/RPC load. Treat the
	// upstream default as "unset" and use 8; any explicit operator value is honored.
	let runtime_cache_size = if config.executor.runtime_cache_size == 2 {
		8
	} else {
		config.executor.runtime_cache_size
	};

	let executor = WasmExecutor::builder()
		.with_execution_method(config.executor.wasm_method)
		.with_onchain_heap_alloc_strategy(heap_pages)
		.with_offchain_heap_alloc_strategy(heap_pages)
		.with_max_runtime_instances(config.executor.max_runtime_instances)
		.with_runtime_cache_size(runtime_cache_size)
		.build();

	let tx_priority_json = if no_tx_priority_override {
		None
	} else {
		Some(TX_PRIORITY_JSON)
	};

	let (client, backend, keystore_container, task_manager) =
		sc_service::new_full_parts_record_import::<Block, RuntimeApi, _>(
			config,
			telemetry.as_ref().map(|(_, telemetry)| telemetry.handle()),
			executor,
			true,
			Default::default(),
			Some(TransactionPriorityModifier::<Block>::new(
				// Updating the file is not enough. The client needs to be rebuilt.
				tx_priority_json,
				Box::new(TxDetailProvider),
			)),
		)?;

	let client = Arc::new(client);

	let telemetry_worker_handle = telemetry.as_ref().map(|(worker, _)| worker.handle());

	let telemetry = telemetry.map(|(worker, telemetry)| {
		task_manager.spawn_handle().spawn("telemetry", None, worker.run());
		telemetry
	});

	let transaction_pool = Arc::from(
		sc_transaction_pool::Builder::new(
			task_manager.spawn_essential_handle(),
			client.clone(),
			config.role.is_authority().into(),
		)
		.with_options(config.transaction_pool.clone())
		.with_prometheus(config.prometheus_registry())
		.build(),
	);

	// Workaround for upstream Frontier bug: the v2→v3 RocksDB migration tries to
	// open an existing 4-column database with 5 columns, but kvdb-rocksdb doesn't
	// set `create_missing_column_families`, so the open fails. We pre-add the 5th
	// column here so the migration finds the expected schema.
	if matches!(config.database, fc_db::kv::DatabaseSource::RocksDb { .. }) {
		let frontier_db_path = fc_db::kv::frontier_database_dir(&evm::db_config_dir(config), "db");
		if frontier_db_path.exists() {
			let db_cfg = kvdb_rocksdb::DatabaseConfig::with_columns(4);
			if let Ok(mut db) = kvdb_rocksdb::Database::open(&db_cfg, &frontier_db_path) {
				if db.num_columns() == 4 {
					if let Err(e) = db.add_column() {
						log::warn!("Failed to pre-add Frontier DB column for v2→v3 migration: {e}");
					}
				}
			}
		}
	}

	let frontier_backend = Arc::new(FrontierBackend::open(
		Arc::clone(&client),
		&config.database,
		&evm::db_config_dir(config),
	)?);

	let evm_since = chain_spec::Extensions::try_get(&config.chain_spec)
		.map(|e| e.evm_since)
		.unwrap_or(1);
	let (slot_based_block_import, block_import_handle) = SlotBasedBlockImport::new(client.clone(), client.clone());
	let block_import = evm::BlockImport::new(
		ParachainBlockImport::new(slot_based_block_import, backend.clone()),
		client.clone(),
		frontier_backend.clone(),
		evm_since,
	);

	let import_queue = build_import_queue(
		client.clone(),
		block_import.clone(),
		config,
		telemetry.as_ref().map(|telemetry| telemetry.handle()),
		&task_manager,
	)?;

	let filter_pool: FilterPool = Arc::new(Mutex::new(BTreeMap::new()));
	let fee_history_cache: FeeHistoryCache = Arc::new(Mutex::new(BTreeMap::new()));

	Ok(PartialComponents {
		backend,
		client,
		import_queue,
		keystore_container,
		task_manager,
		transaction_pool,
		select_chain: (),
		other: (
			block_import,
			block_import_handle,
			telemetry,
			telemetry_worker_handle,
			frontier_backend,
			filter_pool,
			fee_history_cache,
		),
	})
}

/// Start a node with the given parachain `Configuration` and relay chain `Configuration`.
///
/// This is the actual implementation that is abstract over the executor and the runtime api.
#[sc_tracing::logging::prefix_logs_with("Parachain")]
async fn start_node_impl(
	parachain_config: Configuration,
	polkadot_config: Configuration,
	ethereum_config: evm::EthereumConfig,
	liquidation_worker_config: pepl_worker::LiquidationWorkerCli,
	ice_solver_worker_config: ice_solver_worker::IceSolverWorkerConfig,
	cerebro_guard_config: cerebro_guard::GuardConfig,
	collator_options: CollatorOptions,
	para_id: ParaId,
	no_tx_priority_override: bool,
) -> sc_service::error::Result<(TaskManager, Arc<ParachainClient>)> {
	let parachain_config = prepare_node_config(parachain_config);

	let params = new_partial(&parachain_config, no_tx_priority_override)?;
	let (
		block_import,
		block_import_handle,
		mut telemetry,
		telemetry_worker_handle,
		frontier_backend,
		filter_pool,
		fee_history_cache,
	) = params.other;

	let prometheus_registry = parachain_config.prometheus_registry().cloned();
	let net_config = sc_network::config::FullNetworkConfiguration::<_, _, sc_network::NetworkWorker<Block, Hash>>::new(
		&parachain_config.network,
		prometheus_registry.clone(),
	);

	let client = params.client.clone();
	let backend = params.backend.clone();
	let mut task_manager = params.task_manager;

	let (relay_chain_interface, collator_key, _, _) = build_relay_chain_interface(
		polkadot_config,
		&parachain_config,
		telemetry_worker_handle,
		&mut task_manager,
		collator_options.clone(),
		None,
	)
	.await
	.map_err(|e| sc_service::Error::Application(Box::new(e) as Box<_>))?;

	let validator = parachain_config.role.is_authority();
	let prometheus_registry = parachain_config.prometheus_registry().cloned();
	let transaction_pool = params.transaction_pool.clone();
	let import_queue_service = params.import_queue.service();

	let (network, system_rpc_tx, tx_handler_controller, sync_service) = build_network(BuildNetworkParams {
		parachain_config: &parachain_config,
		client: client.clone(),
		transaction_pool: transaction_pool.clone(),
		para_id,
		spawn_handle: task_manager.spawn_handle(),
		spawn_essential_handle: task_manager.spawn_essential_handle(),
		relay_chain_interface: relay_chain_interface.clone(),
		import_queue: params.import_queue,
		net_config,
		sybil_resistance_level: CollatorSybilResistance::Resistant, // because of Aura
		metrics: sc_network::service::NotificationMetrics::new(prometheus_registry.as_ref()),
	})
	.await?;
	let collator_peer_id = network.local_peer_id();

	if parachain_config.offchain_worker.enabled {
		use futures::FutureExt;

		task_manager.spawn_handle().spawn(
			"offchain-workers-runner",
			"offchain-work",
			sc_offchain::OffchainWorkers::new(sc_offchain::OffchainWorkerOptions {
				runtime_api_provider: client.clone(),
				keystore: Some(params.keystore_container.keystore()),
				offchain_db: backend.offchain_storage(),
				transaction_pool: Some(OffchainTransactionPoolFactory::new(transaction_pool.clone())),
				network_provider: Arc::new(network.clone()),
				is_validator: parachain_config.role.is_authority(),
				enable_http_requests: false,
				custom_extensions: move |_| vec![],
			})
			.expect("Failed to create offchain workers")
			.run(client.clone(), task_manager.spawn_handle())
			.boxed(),
		);
	}

	// Node base path for the v2 worker's borrower cache, captured before the config is consumed
	// below.
	let base_path_for_pepl = parachain_config.base_path.path().to_path_buf();

	// Published to the `liquidation_*` RPCs; stays `None` when no v2 worker runs on this node.
	let mut pepl_status: Option<Arc<pepl_worker::WorkerStatus>> = None;

	// By default, the liquidation worker is enabled for validator nodes and disabled for non-validator nodes.
	if (validator && !(liquidation_worker_config.liquidation_worker == Some(false)))
		|| (!validator && liquidation_worker_config.liquidation_worker == Some(true))
	{
		if liquidation_worker_config.liquidation_worker_v1 {
			// Opt-in legacy path: run the v1 worker instead of v2 (for v1-vs-v2 comparison).
			let liquidation_task_data = Arc::new(crate::liquidation_worker::LiquidationTaskData::new());
			task_manager.spawn_handle().spawn(
				"liquidation-worker",
				None,
				crate::liquidation_worker::LiquidationTask::run(
					client.clone(),
					(&liquidation_worker_config).into(),
					transaction_pool.clone(),
					task_manager.spawn_handle(),
					liquidation_task_data,
				),
			);
		} else {
			use pepl_worker::LiquidationTask;
			use pepl_worker_support::types::RuntimeClient;

			// Resolve the borrower-cache path from the node base path before consuming the CLI
			// config; `--borrower-cache-path ""` disables persistence.
			let cache_path = liquidation_worker_config.resolve_borrower_cache_path(&base_path_for_pepl);
			let mut worker_cfg: pepl_worker::LiquidationTaskConfig = liquidation_worker_config.into();
			worker_cfg.borrower_cache_path = cache_path;
			let (dia_contracts, dia_senders): (Vec<_>, Vec<_>) =
				pepl_worker::dia_updates_from_priority_json(TX_PRIORITY_JSON)
					.into_iter()
					.unzip();
			worker_cfg.oracle_update_senders = dia_senders;
			if worker_cfg.oracle_update_call.is_empty() {
				worker_cfg.oracle_update_call = dia_contracts;
			}

			let task = LiquidationTask::new(RuntimeClient::new(client.clone()), transaction_pool.clone(), worker_cfg);
			pepl_status = Some(task.status.clone());

			task_manager.spawn_handle().spawn(
				"pepl-worker-runner",
				"pepl-worker",
				pepl_worker::run(task, client.clone()),
			);
		}
	}

	// The guard only matters where blocks are authored; anywhere else it can only watch.
	let monitor = !validator && cerebro_guard_config.monitor;
	let cerebro_guard_config = cerebro_guard::GuardConfig {
		monitor,
		mode: if monitor {
			cerebro_guard::GuardMode::Shadow
		} else {
			cerebro_guard_config.mode
		},
		..cerebro_guard_config
	};
	let cerebro_guard =
		((validator || monitor) && cerebro_guard_config.mode != cerebro_guard::GuardMode::Off).then(|| {
			Arc::new(cerebro_guard::Shared::new(
				cerebro_guard_config,
				Some(&base_path_for_pepl),
				prometheus_registry.as_ref(),
			))
		});
	if let Some(shared) = &cerebro_guard {
		task_manager.spawn_handle().spawn_blocking(
			"cerebro-guard-maintenance",
			Some("cerebro-guard"),
			cerebro_guard::run_maintenance::<_, ParachainBackend, _>(
				client.clone(),
				transaction_pool.clone(),
				shared.clone(),
			),
		);
		let mainnet =
			sp_blockchain::HeaderBackend::info(&*client).genesis_hash.0 == cerebro_guard::outside::MAINNET_GENESIS;
		match cerebro_guard::outside::fetcher(
			shared.config.lending.screen.ceilings.outside,
			&shared.config.outside,
			mainnet,
		) {
			Ok(Some(fetcher)) => task_manager.spawn_handle().spawn(
				"cerebro-guard-outside",
				Some("cerebro-guard"),
				fetcher.run(shared.clone()),
			),
			Ok(None) => log::info!(
				target: cerebro_guard::LOG_TARGET,
				"outside prices are not fetched: the rule is off or no map applies to this chain"
			),
			Err(e) => log::error!(target: cerebro_guard::LOG_TARGET, "outside prices are not fetched: {e}"),
		}
	}

	// Data provided from the ICE solver worker to RPC API.
	let ice_solver_task_data = Arc::new(ice_solver_worker::IceSolverTaskData::new());

	// By default, the ICE solver worker is enabled for validator nodes and disabled for non-validator nodes.
	if (validator && !(ice_solver_worker_config.ice_solver_worker == Some(false)))
		|| (!validator && ice_solver_worker_config.ice_solver_worker == Some(true))
	{
		task_manager.spawn_handle().spawn(
			"ice-solver-worker",
			None,
			ice_solver_worker::IceSolverTask::run(
				client.clone(),
				ice_solver_worker_config,
				transaction_pool.clone(),
				sync_service.clone(),
				task_manager.spawn_handle(),
				ice_solver_task_data.clone(),
			),
		);
	}

	// Wrap the stock storage override so eth-rpc reads also surface synthetic
	// logs (substrate transfers + swaps), translated client-side from each
	// block's events read out of state — no on-chain synth txs, and works on
	// any runtime version (no runtime-API dependency).
	let overrides: Arc<dyn fc_rpc::StorageOverride<Block>> =
		Arc::new(crate::synthetic_logs::storage_override::SyntheticStorageOverride::<
			ParachainClient,
			ParachainBackend,
		>::new(
			Arc::new(crate::rpc::StorageOverrideHandler::new(client.clone())),
			client.clone(),
		));
	let block_data_cache = Arc::new(fc_rpc::EthBlockDataCacheTask::new(
		task_manager.spawn_handle(),
		overrides.clone(),
		ethereum_config.eth_log_block_cache,
		ethereum_config.eth_statuses_cache,
		prometheus_registry.clone(),
	));

	// Sinks for pubsub notifications.
	// Everytime a new subscription is created, a new mpsc channel is added to the sink pool.
	// The MappingSyncWorker sends through the channel on block import and the subscription emits a
	// notification to the subscriber on receiving a message through this channel.
	// This way we avoid race conditions when using native substrate block import notification
	// stream.
	let pubsub_notification_sinks: fc_mapping_sync::EthereumBlockNotificationSinks<
		fc_mapping_sync::EthereumBlockNotification<Block>,
	> = Default::default();
	let pubsub_notification_sinks = Arc::new(pubsub_notification_sinks);

	let rpc_builder = {
		let client = client.clone();
		let is_authority = parachain_config.role.is_authority();
		let transaction_pool = transaction_pool.clone();
		let network = network.clone();
		let sync = sync_service.clone();
		let frontier_backend = frontier_backend.clone();
		let fee_history_cache = fee_history_cache.clone();
		let filter_pool = filter_pool.clone();
		let overrides = overrides.clone();
		let pubsub_notification_sinks = pubsub_notification_sinks.clone();
		let backend = backend.clone();
		let cerebro_guard = cerebro_guard.clone().map(|shared| {
			let pool: Arc<dyn cerebro_guard::rpc::PoolControl> = Arc::new(cerebro_guard::rpc::NodePool {
				client: client.clone(),
				pool: transaction_pool.clone(),
			});
			(shared, pool)
		});

		Box::new(move |subscription_task_executor| {
			let deps = crate::rpc::FullDeps {
				client: client.clone(),
				pool: transaction_pool.clone(),
				backend: backend.clone(),
				ice_solver_task_data: ice_solver_task_data.clone(),
				pepl_status: pepl_status.clone(),
				cerebro_guard: cerebro_guard.clone(),
			};

			let module = rpc::create_full(deps)?;
			let eth_deps = rpc::Deps {
				client: client.clone(),
				pool: transaction_pool.clone(),
				graph: transaction_pool.clone(),
				converter: Some(hydradx_runtime::TransactionConverter),
				is_authority,
				enable_dev_signer: ethereum_config.enable_dev_signer,
				network: network.clone(),
				sync: sync.clone(),
				frontier_backend: frontier_backend.clone(),
				overrides: overrides.clone(),
				block_data_cache: block_data_cache.clone(),
				filter_pool: filter_pool.clone(),
				max_past_logs: ethereum_config.max_past_logs,
				fee_history_cache: fee_history_cache.clone(),
				fee_history_cache_limit: ethereum_config.fee_history_limit,
				execute_gas_limit_multiplier: ethereum_config.execute_gas_limit_multiplier,
			};
			rpc::create(
				module,
				eth_deps,
				subscription_task_executor,
				pubsub_notification_sinks.clone(),
			)
			.map_err(Into::into)
		})
	};

	sc_service::spawn_tasks(sc_service::SpawnTasksParams {
		rpc_builder,
		client: client.clone(),
		transaction_pool: transaction_pool.clone(),
		task_manager: &mut task_manager,
		config: parachain_config,
		keystore: params.keystore_container.keystore(),
		backend: backend.clone(),
		network: network.clone(),
		sync_service: sync_service.clone(),
		system_rpc_tx,
		tx_handler_controller,
		telemetry: telemetry.as_mut(),
		tracing_execute_block: Some(Arc::new(ParachainTracingExecuteBlock::new(client.clone()))),
	})?;

	evm::spawn_frontier_tasks(
		&task_manager,
		client.clone(),
		backend.clone(),
		frontier_backend.clone(),
		filter_pool.clone(),
		overrides,
		fee_history_cache.clone(),
		ethereum_config.fee_history_limit,
		sync_service.clone(),
		pubsub_notification_sinks,
	);

	let announce_block = {
		let sync_service = sync_service.clone();
		Arc::new(move |hash, data| sync_service.announce_block(hash, data))
	};

	let relay_chain_slot_duration = Duration::from_secs(6);

	let overseer_handle = relay_chain_interface
		.overseer_handle()
		.map_err(|e| sc_service::Error::Application(Box::new(e)))?;

	start_relay_chain_tasks(StartRelayChainTasksParams {
		client: client.clone(),
		announce_block: announce_block.clone(),
		para_id,
		relay_chain_interface: relay_chain_interface.clone(),
		task_manager: &mut task_manager,
		da_recovery_profile: if validator {
			DARecoveryProfile::Collator
		} else {
			DARecoveryProfile::FullNode
		},
		import_queue: import_queue_service,
		relay_chain_slot_duration,
		recovery_handle: Box::new(overseer_handle.clone()),
		sync_service: sync_service.clone(),
		prometheus_registry: prometheus_registry.as_ref(),
	})?;

	if validator {
		start_consensus(
			client.clone(),
			backend,
			block_import,
			block_import_handle,
			prometheus_registry.as_ref(),
			telemetry.as_ref().map(|t| t.handle()),
			&task_manager,
			relay_chain_interface.clone(),
			transaction_pool,
			params.keystore_container.keystore(),
			relay_chain_slot_duration,
			para_id,
			collator_key.expect("Command line arguments do not allow this. qed"),
			collator_peer_id,
			announce_block,
			cerebro_guard,
		)?;
	}

	Ok((task_manager, client))
}

/// Build the import queue for the parachain runtime.
fn build_import_queue(
	client: Arc<ParachainClient>,
	block_import: evm::BlockImport<Block, ParachainBlockImport, ParachainClient>,
	config: &Configuration,
	telemetry: Option<TelemetryHandle>,
	task_manager: &TaskManager,
) -> Result<sc_consensus::DefaultImportQueue<Block>, sc_service::Error> {
	Ok(
		cumulus_client_consensus_aura::equivocation_import_queue::fully_verifying_import_queue::<
			sp_consensus_aura::sr25519::AuthorityPair,
			_,
			_,
			_,
			_,
		>(
			client,
			block_import,
			move |_, _| async move {
				let timestamp = sp_timestamp::InherentDataProvider::from_system_time();
				Ok(timestamp)
			},
			&task_manager.spawn_essential_handle(),
			config.prometheus_registry(),
			telemetry,
		),
	)
}

fn start_consensus(
	client: Arc<ParachainClient>,
	backend: Arc<ParachainBackend>,
	block_import: evm::BlockImport<Block, ParachainBlockImport, ParachainClient>,
	block_import_handle: SlotBasedBlockImportHandle<Block>,
	prometheus_registry: Option<&Registry>,
	telemetry: Option<TelemetryHandle>,
	task_manager: &TaskManager,
	relay_chain_interface: Arc<dyn RelayChainInterface>,
	transaction_pool: Arc<sc_transaction_pool::TransactionPoolHandle<Block, ParachainClient>>,
	keystore: KeystorePtr,
	relay_chain_slot_duration: Duration,
	para_id: ParaId,
	collator_key: CollatorPair,
	collator_peer_id: PeerId,
	announce_block: Arc<dyn Fn(Hash, Option<Vec<u8>>) + Send + Sync>,
	cerebro_guard: Option<Arc<cerebro_guard::Shared>>,
) -> Result<(), sc_service::Error> {
	use cumulus_client_consensus_aura::collators::slot_based::{self as slot_based, Params as SlotBasedParams};

	let proposer = sc_basic_authorship::ProposerFactory::new(
		task_manager.spawn_handle(),
		client.clone(),
		transaction_pool,
		prometheus_registry,
		telemetry.clone(),
	);
	let proposer = match cerebro_guard {
		Some(shared) => {
			proposer.with_extrinsic_guard(Arc::new(cerebro_guard::CerebroGuard::new(client.clone(), shared)))
		}
		None => proposer,
	};

	let collator_service = CollatorService::new(
		client.clone(),
		Arc::new(task_manager.spawn_handle()),
		announce_block,
		client.clone(),
	);

	let client_for_aura = client.clone();
	let params = SlotBasedParams {
		create_inherent_data_providers: move |_, ()| async move { Ok(()) },
		block_import,
		para_client: client.clone(),
		para_backend: backend.clone(),
		relay_client: relay_chain_interface,
		code_hash_provider: move |block_hash| {
			client_for_aura
				.code_at(block_hash)
				.ok()
				.map(|c| ValidationCode::from(c).hash())
		},
		keystore,
		collator_key,
		collator_peer_id,
		para_id,
		proposer,
		collator_service,
		authoring_duration: Duration::from_millis(2000),
		reinitialize: false,
		slot_offset: Duration::from_secs(1),
		block_import_handle,
		spawner: task_manager.spawn_essential_handle(),
		relay_chain_slot_duration,
		export_pov: None,
		max_pov_percentage: None,
	};

	slot_based::run::<Block, sp_consensus_aura::sr25519::AuthorityPair, _, _, _, _, _, _, _, _, _>(params);

	Ok(())
}

/// Start a parachain node.
pub async fn start_node(
	cli: cli::Cli,
	parachain_config: Configuration,
	polkadot_config: Configuration,
	collator_options: CollatorOptions,
	para_id: ParaId,
) -> sc_service::error::Result<(TaskManager, Arc<ParachainClient>)> {
	start_node_impl(
		parachain_config,
		polkadot_config,
		cli.ethereum_config,
		cli.liquidation_worker_config,
		cli.ice_solver_worker_config,
		cerebro_guard::GuardConfig::from_cli(
			&cli.cerebro_guard_config,
			cli.run.base.base.pool_config.tx_ban_seconds.unwrap_or(30 * 60),
		)
		.map_err(sc_service::Error::Other)?,
		collator_options,
		para_id,
		cli.no_tx_priority_override,
	)
	.await
}
