use crate::*;

// A down/unreachable omniwatch must return `None` (never panic). Port 1 is not listening, so
// the connection is refused immediately — deterministic, no network dependency.
#[tokio::test]
async fn fetch_borrowers_list_should_return_none_when_endpoint_unreachable() {
	let https = https::new();
	let url = "http://127.0.0.1:1/borrowers".parse().expect("valid uri");

	assert_eq!(fetch_borrowers_list(&https, url, "test").await, None);
}

// On total fetch failure the retry wrapper returns `None` (never panics), so the worker
// starts unseeded and keeps running — event discovery still adds borrowers and background
// re-seeding recovers the seed.
#[tokio::test]
async fn fetch_borrowers_list_with_retry_should_return_none_when_unreachable() {
	let https = https::new();
	let url = "http://127.0.0.1:1/borrowers".parse().expect("valid uri");

	let borrowers = fetch_borrowers_list_with_retry(
		&https,
		url,
		"test",
		2,
		std::time::Duration::from_millis(1),
		std::time::Duration::from_millis(200),
	)
	.await;

	assert_eq!(borrowers, None);
}

// An omniwatch that accepts the TCP connection but never sends an HTTP response must not hang
// the worker — every fetch attempt is bounded by a timeout. The listener is bound but never
// accepts: the kernel completes the handshake (backlog), so the request is sent and then hangs.
#[tokio::test]
async fn fetch_borrowers_list_with_retry_should_return_none_when_endpoint_hangs() {
	let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind listener");
	let addr = listener.local_addr().expect("local addr");

	let https = https::new();
	let url = format!("http://{addr}/borrowers").parse().expect("valid uri");

	let borrowers = fetch_borrowers_list_with_retry(
		&https,
		url,
		"test",
		2,
		std::time::Duration::from_millis(1),
		std::time::Duration::from_millis(200),
	)
	.await;

	assert_eq!(borrowers, None);
	drop(listener);
}

// Event-driven discovery — a BORROW log from the resolved pool yields the borrower
// (topic[2]); the same signature from any other contract is ignored.
#[test]
fn process_events_should_extract_borrower_when_borrow_log_present() {
	use sp_core::H160;

	let pool = H160::repeat_byte(0x77);
	let borrower = H160::repeat_byte(0xAB);
	let record = |log| EventRecord::<RuntimeEvent, hydradx_runtime::Hash> {
		phase: frame_system::Phase::Initialization,
		event: RuntimeEvent::EVM(pallet_evm::Event::Log { log }),
		topics: Vec::new(),
	};

	let borrow_log = pallet_evm::Log {
		address: pool,
		topics: vec![events::BORROW, H256::zero(), H256::from(borrower)],
		data: Vec::new(),
	};
	let unrelated_log = pallet_evm::Log {
		address: H160::repeat_byte(0x01),
		topics: vec![events::BORROW, H256::zero(), H256::from(H160::repeat_byte(0xCD))],
		data: Vec::new(),
	};

	let discovered = process_events(vec![record(borrow_log), record(unrelated_log)], pool, "test");

	assert_eq!(discovered, vec![borrower]);
}

// Multi-MM: one pass over the event queue tags each BORROW discovery with its owning pool, so
// the caller can route borrowers to the right market instance.
#[test]
fn process_events_multi_should_tag_borrowers_by_pool_when_logs_come_from_two_pools() {
	use sp_core::H160;

	let pool_a = H160::repeat_byte(0x77);
	let pool_b = H160::repeat_byte(0x88);
	let borrower_a = H160::repeat_byte(0xAB);
	let borrower_b = H160::repeat_byte(0xCD);
	let record = |log| EventRecord::<RuntimeEvent, hydradx_runtime::Hash> {
		phase: frame_system::Phase::Initialization,
		event: RuntimeEvent::EVM(pallet_evm::Event::Log { log }),
		topics: Vec::new(),
	};

	let log_a = pallet_evm::Log {
		address: pool_a,
		topics: vec![events::BORROW, H256::zero(), H256::from(borrower_a)],
		data: Vec::new(),
	};
	let log_b = pallet_evm::Log {
		address: pool_b,
		topics: vec![events::BORROW, H256::zero(), H256::from(borrower_b)],
		data: Vec::new(),
	};
	let log_unknown_pool = pallet_evm::Log {
		address: H160::repeat_byte(0x01),
		topics: vec![events::BORROW, H256::zero(), H256::from(H160::repeat_byte(0xEF))],
		data: Vec::new(),
	};

	let discovered = process_events_multi(
		vec![record(log_a), record(log_b), record(log_unknown_pool)],
		&[pool_a, pool_b],
		"test",
	);

	assert_eq!(discovered, vec![(pool_a, borrower_a), (pool_b, borrower_b)]);
}

#[test]
fn map_decision_collateral_should_pass_through_when_market_is_generic() {
	use sp_core::H160;

	let decision = LiquidationDecision {
		collateral_asset: 670,
		debt_asset: 222,
		user: H160::repeat_byte(0xAB),
		debt_to_cover: 1_000,
		priority: 7,
		collateral_amount: 2_000,
		route: Route::new(),
		valid_until: None,
	};

	let mapped = map_decision_collateral(&decision, InstanceKind::Generic, &HashMap::new(), "test")
		.expect("generic market passes through");
	assert_eq!(mapped, decision);
}

#[test]
fn map_decision_collateral_should_replace_underlying_with_atoken_when_market_is_gigahdx() {
	use sp_core::H160;

	let decision = LiquidationDecision {
		collateral_asset: 670, // stHDX underlying
		debt_asset: 222,       // HOLLAR
		user: H160::repeat_byte(0xAB),
		debt_to_cover: 1_000,
		priority: 7,
		collateral_amount: 2_000,
		route: Route::new(),
		valid_until: None,
	};
	let atoken_map = HashMap::from([(670u32, 67u32)]); // stHDX -> GIGAHDX aToken

	let mapped =
		map_decision_collateral(&decision, InstanceKind::GigaHdx, &atoken_map, "test").expect("mapped decision");
	assert_eq!(mapped.collateral_asset, 67);
	assert_eq!(mapped.debt_asset, decision.debt_asset);
	assert_eq!(mapped.debt_to_cover, decision.debt_to_cover);
	assert_eq!(mapped.priority, decision.priority);
}

// Fail-closed: without the aToken mapping the underlying would route to the generic path
// on-chain and fail the pool check — skip the submission instead.
#[test]
fn map_decision_collateral_should_return_none_when_atoken_mapping_is_missing() {
	use sp_core::H160;

	let decision = LiquidationDecision {
		collateral_asset: 670,
		debt_asset: 222,
		user: H160::repeat_byte(0xAB),
		debt_to_cover: 1_000,
		priority: 7,
		collateral_amount: 2_000,
		route: Route::new(),
		valid_until: None,
	};

	assert_eq!(
		map_decision_collateral(&decision, InstanceKind::GigaHdx, &HashMap::new(), "test"),
		None
	);
}

// The submitted call must be `liquidate_with_pool` carrying the market's pool — decode the
// opaque extrinsic back and pin every field.
#[test]
fn encode_liquidation_opaque_should_encode_liquidate_with_pool_when_pool_is_given() {
	use sp_core::H160;

	let decision = LiquidationDecision {
		collateral_asset: 5,
		debt_asset: 10,
		user: H160::repeat_byte(0xAB),
		debt_to_cover: 123_456,
		priority: 42,
		collateral_amount: 200_000,
		route: Route::truncate_from(vec![
			hydradx_traits::router::Trade {
				pool: hydradx_traits::router::PoolType::Stableswap(100),
				asset_in: 5,
				asset_out: 2,
			},
			hydradx_traits::router::Trade {
				pool: hydradx_traits::router::PoolType::Omnipool,
				asset_in: 2,
				asset_out: 10,
			},
		]),
		valid_until: None,
	};
	let market_pool = H160::repeat_byte(0x77);

	let opaque = encode_liquidation_opaque(liquidation_call(&decision, market_pool), "test").expect("encode");
	let encoded = opaque.encode();
	let xt = hydradx_runtime::HydraUncheckedExtrinsic::decode(&mut &encoded[..]).expect("decode");

	match xt.0.function {
		RuntimeCall::Liquidation(pallet_liquidation::Call::liquidate_with_pool {
			pool,
			collateral_asset,
			debt_asset,
			user,
			debt_to_cover,
			unsigned_priority,
			route,
		}) => {
			assert_eq!(pool, market_pool);
			assert_eq!(collateral_asset, 5);
			assert_eq!(debt_asset, 10);
			assert_eq!(user, H160::repeat_byte(0xAB));
			assert_eq!(debt_to_cover, 123_456);
			assert_eq!(unsigned_priority, Some(42));
			assert_eq!(route, decision.route);
		}
		other => panic!("unexpected call encoded: {other:?}"),
	}
}

// `storage_prefix` must produce exactly the layout our hardcoded SYSTEM_EVENTS key uses —
// this pins the mechanism the borrowing-contract/gigahdx-pool reads rely on.
#[test]
fn storage_key_helpers_should_match_known_system_events_key() {
	assert_eq!(
		frame_support::storage::storage_prefix(b"System", b"Events"),
		storage_key::SYSTEM_EVENTS
	);
	assert_ne!(storage_key::borrowing_contract(), storage_key::gigahdx_pool_contract());
}

// The omniwatch by-health schema carries a `pool` per borrower; the fetch must return it so
// borrowers can be bucketed per market (dropping it scans everyone against the wrong pool).
#[tokio::test]
async fn fetch_borrowers_list_should_return_pool_tagged_pairs_when_response_has_pool_field() {
	use std::io::{Read, Write};

	let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind listener");
	let addr = listener.local_addr().expect("local addr");

	std::thread::spawn(move || {
		if let Ok((mut stream, _)) = listener.accept() {
			let mut buf = [0u8; 2048];
			let _ = stream.read(&mut buf);
			let body = r#"{"lastGlobalUpdate":0,"lastUpdate":0,"borrowers":[["0x222222ff7be76052e023ec1a306fcca8f9659d80",{"totalCollateralBase":1.0,"totalDebtBase":1.0,"availableBorrowsBase":0.0,"currentLiquidationThreshold":0.5,"ltv":0.5,"healthFactor":1.5,"updated":0,"account":"7KATdGakyhfBGnAt3XVgXTL7cYjzRXeSZHezKNtENcbwWibb","pool":"0x1b02e051683b5cfac5929c25e84adb26ecf87b38"}],["0x19e7e376e7c213b7e7e7e46cc70a5dd086daff2a",{"totalCollateralBase":2.0,"totalDebtBase":1.0,"availableBorrowsBase":0.0,"currentLiquidationThreshold":0.5,"ltv":0.5,"healthFactor":1.8,"updated":0,"account":"7KATdGakyhfBGnAt3XVgXTL7cYjzRXeSZHezKNtENcbwWibb","pool":"0x2ce2cfff743cdb6637f4b5d351937a541b8c8923"}]]}"#;
			let resp = format!(
				"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
				body.len(),
				body
			);
			let _ = stream.write_all(resp.as_bytes());
		}
	});

	let https = https::new();
	let url = format!("http://{addr}/api/borrowers/by-health")
		.parse()
		.expect("valid uri");
	let pairs = fetch_borrowers_list(&https, url, "test").await.expect("fetch to work");

	use sp_core::H160;
	assert_eq!(
		pairs,
		vec![
			(
				H160::from(hex_literal::hex!("222222ff7be76052e023ec1a306fcca8f9659d80")),
				H160::from(hex_literal::hex!("1b02e051683b5cfac5929c25e84adb26ecf87b38")),
			),
			(
				H160::from(hex_literal::hex!("19e7e376e7c213b7e7e7e46cc70a5dd086daff2a")),
				H160::from(hex_literal::hex!("2ce2cfff743cdb6637f4b5d351937a541b8c8923")),
			),
		]
	);
}

// --- Instance registry / discovery (P4) ---

mod registry {
	use super::*;
	use pepl_worker_support::traits::{RuntimeApiErr, RuntimeApiProvider};
	use pepl_worker_support::types::Timestamp;
	use sp_core::H160;

	type TestBlock = hydradx_runtime::Block;
	type TestHash = <TestBlock as BlockT>::Hash;

	/// Answers `ADDRESSES_PROVIDER()` with `pap` and `getPool()` with `pool` — enough to
	/// drive `ensure_instance_for_pool`'s resolve + sanity round-trip.
	struct MockPoolApi {
		pap: EvmAddress,
		pool: EvmAddress,
	}

	impl RuntimeApiProvider<TestBlock> for MockPoolApi {
		fn call(
			&self,
			_block: TestHash,
			_from: EvmAddress,
			_to: EvmAddress,
			data: Vec<u8>,
			_gas_limit: sp_core::U256,
		) -> Result<fp_evm::ExecutionInfoV2<Vec<u8>>, RuntimeApiErr> {
			let addresses_provider = Into::<u32>::into(pepl_worker_support::Function::AddressesProvider).to_be_bytes();
			let get_pool = Into::<u32>::into(pepl_worker_support::Function::GetPool).to_be_bytes();
			let addr = if data.starts_with(&addresses_provider) {
				self.pap
			} else if data.starts_with(&get_pool) {
				self.pool
			} else {
				return Err(RuntimeApiErr::Dispatch(sp_runtime::DispatchError::Other(
					"unexpected call",
				)));
			};
			let mut word = vec![0u8; 32];
			word[12..].copy_from_slice(addr.as_bytes());
			Ok(fp_evm::ExecutionInfoV2 {
				exit_reason: fp_evm::ExitReason::Succeed(fp_evm::ExitSucceed::Returned),
				value: word,
				used_gas: fp_evm::UsedGas {
					standard: sp_core::U256::zero(),
					effective: sp_core::U256::zero(),
				},
				weight_info: None,
				logs: Vec::new(),
			})
		}

		fn address_to_asset(&self, _block: TestHash, _address: EvmAddress) -> Result<Option<AssetId>, RuntimeApiErr> {
			Ok(None)
		}

		fn minimum_balance(&self, _block: TestHash, _asset_id: AssetId) -> Result<Balance, RuntimeApiErr> {
			Ok(0)
		}

		fn timestamp(&self, _block: TestHash) -> Option<Timestamp> {
			None
		}
	}

	fn cfg() -> LiquidationTaskConfig {
		LiquidationTaskConfig::default()
	}

	#[test]
	fn ensure_instance_should_create_instance_when_round_trip_matches() {
		let pool = H160::repeat_byte(0x11);
		let pap = H160::repeat_byte(0x22);
		let api = MockPoolApi { pap, pool };
		let mut instances = Vec::new();

		let idx = ensure_instance_for_pool(
			&mut instances,
			&api,
			TestHash::default(),
			pool,
			InstanceSource::Discovered,
			&cfg(),
		);

		assert_eq!(idx, Some(0));
		assert_eq!(instances.len(), 1);
		assert_eq!(instances[0].pool, Some(pool));
		assert_eq!(instances[0].pap, pap);
		assert_eq!(instances[0].source, InstanceSource::Discovered);
	}

	#[test]
	fn ensure_instance_should_return_existing_index_when_pool_already_instanced() {
		let pool = H160::repeat_byte(0x11);
		let api = MockPoolApi {
			pap: H160::repeat_byte(0x22),
			pool,
		};
		let mut instances = Vec::new();
		let first = ensure_instance_for_pool(
			&mut instances,
			&api,
			TestHash::default(),
			pool,
			InstanceSource::Discovered,
			&cfg(),
		);
		let second = ensure_instance_for_pool(
			&mut instances,
			&api,
			TestHash::default(),
			pool,
			InstanceSource::Discovered,
			&cfg(),
		);

		assert_eq!(first, second);
		assert_eq!(instances.len(), 1);
	}

	// A market marked denylisted (its pool resolved to a denylisted address) must not be revived
	// through the PAP-adoption path by a second, non-denylisted pool naming the same provider.
	#[test]
	fn ensure_instance_should_refuse_when_pap_belongs_to_a_denylisted_instance() {
		let pool = H160::repeat_byte(0x11);
		let pap = H160::repeat_byte(0x22);
		let api = MockPoolApi { pap, pool };
		let mut denied = MmInstance::new("test", pap, None, InstanceSource::Config);
		denied.denylisted = true;
		let mut instances = vec![denied];

		let idx = ensure_instance_for_pool(
			&mut instances,
			&api,
			TestHash::default(),
			pool,
			InstanceSource::Discovered,
			&cfg(),
		);

		assert_eq!(idx, None);
		assert_eq!(instances.len(), 1);
		assert_eq!(instances[0].pool, None);
	}

	#[test]
	fn ensure_instance_should_skip_when_pool_denylisted() {
		let pool = H160::repeat_byte(0x11);
		let api = MockPoolApi {
			pap: H160::repeat_byte(0x22),
			pool,
		};
		let mut config = cfg();
		config.pool_denylist = vec![pool];
		let mut instances = Vec::new();

		let idx = ensure_instance_for_pool(
			&mut instances,
			&api,
			TestHash::default(),
			pool,
			InstanceSource::Discovered,
			&config,
		);

		assert_eq!(idx, None);
		assert!(instances.is_empty());
	}

	#[test]
	fn ensure_instance_should_adopt_config_pin_when_pap_matches() {
		let pool = H160::repeat_byte(0x11);
		let pap = H160::repeat_byte(0x22);
		let api = MockPoolApi { pap, pool };
		// A config-pinned instance whose pool has not resolved yet.
		let mut instances = vec![MmInstance::new("test", pap, None, InstanceSource::Config)];

		let idx = ensure_instance_for_pool(
			&mut instances,
			&api,
			TestHash::default(),
			pool,
			InstanceSource::Discovered,
			&cfg(),
		);

		assert_eq!(idx, Some(0));
		assert_eq!(instances.len(), 1, "no duplicate instance for the same market");
		assert_eq!(instances[0].pool, Some(pool));
		assert_eq!(instances[0].source, InstanceSource::Config);
	}

	#[test]
	fn ensure_instance_should_refuse_when_round_trip_mismatches() {
		// The PAP answers getPool() with a DIFFERENT pool than the one being instanced —
		// a bogus contract answering ADDRESSES_PROVIDER() with garbage.
		let pool = H160::repeat_byte(0x11);
		let api = MockPoolApi {
			pap: H160::repeat_byte(0x22),
			pool: H160::repeat_byte(0x33),
		};
		let mut instances = Vec::new();

		let idx = ensure_instance_for_pool(
			&mut instances,
			&api,
			TestHash::default(),
			pool,
			InstanceSource::Discovered,
			&cfg(),
		);

		assert_eq!(idx, None);
		assert!(instances.is_empty());
	}

	#[test]
	fn ensure_instance_should_not_exceed_max_instances() {
		let api = MockPoolApi {
			pap: H160::repeat_byte(0x22),
			pool: H160::repeat_byte(0xFF),
		};
		let mut instances: Vec<MmInstance> = (0..MAX_MM_INSTANCES)
			.map(|i| {
				let mut inst = MmInstance::new("test", H160::repeat_byte(i as u8), None, InstanceSource::Discovered);
				inst.pool = Some(H160::repeat_byte(0x40 + i as u8));
				inst
			})
			.collect();

		let idx = ensure_instance_for_pool(
			&mut instances,
			&api,
			TestHash::default(),
			H160::repeat_byte(0xFF),
			InstanceSource::Discovered,
			&cfg(),
		);

		assert_eq!(idx, None);
		assert_eq!(instances.len(), MAX_MM_INSTANCES);
	}
}

// --- borrower-set persistence ---

mod cache {
	use super::*;
	use sp_core::H160;

	fn tmp_path(name: &str) -> std::path::PathBuf {
		// Unique-ish per test via the name; std::env::temp_dir avoids polluting the repo.
		std::env::temp_dir().join(format!("pepl-w11-{name}.json"))
	}

	fn instance_with(pool: H160, borrowers: &[H160]) -> MmInstance {
		let mut inst = MmInstance::new("test", H160::repeat_byte(0x01), Some(pool), InstanceSource::Chain);
		inst.borrowers = borrowers.iter().copied().collect();
		inst
	}

	#[test]
	fn borrower_cache_should_round_trip_per_pool_sets() {
		let path = tmp_path("roundtrip");
		let _ = std::fs::remove_file(&path);
		let pool_a = H160::repeat_byte(0xAA);
		let pool_b = H160::repeat_byte(0xBB);
		let a1 = H160::repeat_byte(0x11);
		let a2 = H160::repeat_byte(0x12);
		let b1 = H160::repeat_byte(0x21);
		let instances = vec![instance_with(pool_a, &[a1, a2]), instance_with(pool_b, &[b1])];

		borrower_cache::save(&path, &instances, "test");
		let mut loaded = borrower_cache::load(&path, "test");
		loaded.sort();
		let mut expected = vec![(a1, pool_a), (a2, pool_a), (b1, pool_b)];
		expected.sort();

		assert_eq!(loaded, expected);
		let _ = std::fs::remove_file(&path);
	}

	#[test]
	fn borrower_cache_load_should_return_empty_when_file_missing() {
		let path = tmp_path("missing-xyz");
		let _ = std::fs::remove_file(&path);
		assert!(borrower_cache::load(&path, "test").is_empty());
	}

	#[test]
	fn borrower_cache_load_should_return_empty_when_file_corrupt() {
		let path = tmp_path("corrupt");
		std::fs::write(&path, b"not json at all {{{").expect("write");
		assert!(borrower_cache::load(&path, "test").is_empty());
		let _ = std::fs::remove_file(&path);
	}

	#[test]
	fn borrower_cache_should_skip_instances_without_resolved_pool() {
		let path = tmp_path("unresolved");
		let _ = std::fs::remove_file(&path);
		let pool_a = H160::repeat_byte(0xAA);
		let resolved = instance_with(pool_a, &[H160::repeat_byte(0x11)]);
		// pool = None → not persisted (borrowers get re-seeded anyway)
		let mut unresolved = MmInstance::new("test", H160::repeat_byte(0x02), None, InstanceSource::Config);
		unresolved.borrowers.insert(H160::repeat_byte(0x99));

		borrower_cache::save(&path, &[resolved, unresolved], "test");
		let loaded = borrower_cache::load(&path, "test");

		assert_eq!(loaded, vec![(H160::repeat_byte(0x11), pool_a)]);
		let _ = std::fs::remove_file(&path);
	}

	// A reachable-but-empty response (all instances empty) must NOT overwrite a good file.
	#[test]
	fn borrower_cache_save_should_not_wipe_file_when_set_is_empty() {
		let path = tmp_path("no-wipe");
		let pool = H160::repeat_byte(0xAA);
		borrower_cache::save(&path, &[instance_with(pool, &[H160::repeat_byte(0x11)])], "test");
		assert_eq!(borrower_cache::load(&path, "test").len(), 1);

		// now save an all-empty set — the file must be untouched
		let empty = MmInstance::new("test", H160::repeat_byte(0x02), Some(pool), InstanceSource::Chain);
		borrower_cache::save(&path, &[empty], "test");
		assert_eq!(
			borrower_cache::load(&path, "test").len(),
			1,
			"empty set must not wipe the file"
		);
		let _ = std::fs::remove_file(&path);
	}

	// A denylisted market is never scanned, so persisting its borrowers would re-load them on a
	// later run as if they were vetted coverage.
	#[test]
	fn borrower_cache_should_skip_denylisted_instances() {
		let path = tmp_path("denylisted");
		let _ = std::fs::remove_file(&path);
		let pool_a = H160::repeat_byte(0xAA);
		let kept = instance_with(pool_a, &[H160::repeat_byte(0x11)]);
		let mut denied = instance_with(H160::repeat_byte(0xBB), &[H160::repeat_byte(0x99)]);
		denied.denylisted = true;

		borrower_cache::save(&path, &[kept, denied], "test");
		let loaded = borrower_cache::load(&path, "test");

		assert_eq!(loaded, vec![(H160::repeat_byte(0x11), pool_a)]);
		let _ = std::fs::remove_file(&path);
	}
}

// A borrower with zero debt is healthy (HF = max), not an error — decide_liquidation skips.
#[test]
fn decide_liquidation_should_return_none_when_borrower_has_no_debt() {
	use pepl_worker_support::types::{Borrower, MoneyMarket, UserConfiguration};
	use sp_core::H160;
	use std::collections::HashMap;

	let cfg = LiquidationTaskConfig::default();
	let mm = MoneyMarket {
		pool: H160::zero(),
		oracle: H160::zero(),
		reserves: HashMap::new(),
		poisoned: Vec::new(),
	};
	let borrower = Borrower {
		configuration: UserConfiguration(U256::zero()),
		address: H160::repeat_byte(0xAB),
		reserves: Vec::new(),
		emode_id: None,
		total_debt: U256::zero(),
		total_collateral: U256::from(2 * MIN_COLLATERAL_BASE),
		updated_at: 0,
	};

	assert_eq!(decide_liquidation(&cfg, &mm, &borrower), None);
}

fn reserve_named(idx: usize, symbol: &str, addr: u8, price: u128) -> pepl_worker_support::types::Reserve {
	use pepl_worker_support::types::{Reserve, ReserveData};
	use sp_core::H160;

	Reserve {
		idx,
		data: ReserveData {
			configuration: U256::zero(),
			liquidity_index: 0,
			current_liquidity_rate: 0,
			variable_borrow_index: 0,
			current_variable_borrow_rate: 0,
			last_update_timestamp: 0,
			a_token_address: H160::zero(),
			stable_debt_token_address: H160::zero(),
			variable_debt_token_address: H160::zero(),
		},
		address: H160::repeat_byte(addr),
		asset_id: idx as u32,
		symbol: symbol.to_string(),
		price: U256::from(price),
		existential_deposit: 0,
		emode: None,
		has_stable_debt: false,
	}
}

fn money_market_of(reserves: Vec<pepl_worker_support::types::Reserve>) -> MoneyMarket {
	use sp_core::H160;
	use std::collections::HashMap;

	let mut map = HashMap::new();
	for r in reserves {
		map.insert(r.address, r);
	}
	MoneyMarket {
		pool: H160::zero(),
		oracle: H160::zero(),
		reserves: map,
		poisoned: Vec::new(),
	}
}

fn price_of(mm: &MoneyMarket, symbol: &str) -> U256 {
	mm.reserves
		.values()
		.find(|r| r.symbol == symbol)
		.expect("reserve is present")
		.price
}

mod gated_oracle {
	use super::*;
	use ethabi::Token;
	use pepl_worker_support::traits::{RuntimeApiErr, RuntimeApiProvider};
	use pepl_worker_support::types::Timestamp;
	use pepl_worker_support::Function;
	use sp_core::H160;

	const DOT_GATE: EvmAddress = H160(hex!("27f1b2c4E97f0795CAc1F3b5a963432D0d7585a5"));
	const USDC_GATE: EvmAddress = H160(hex!("0Ab549550478217a0278Fc537910938Fd5dDBAEb"));
	const DOT: EvmAddress = H160(hex!("0000000000000000000000000000000100000005"));
	const VDOT: EvmAddress = H160(hex!("000000000000000000000000000000010000000f"));
	const ETH: EvmAddress = H160(hex!("0000000000000000000000000000000100000022"));
	const USDC: EvmAddress = H160(hex!("0000000000000000000000000000000100000016"));
	const USDC_WH: EvmAddress = H160(hex!("00000000000000000000000000000001000f453e"));

	fn reserve_at(idx: usize, symbol: &str, address: EvmAddress, price: u128) -> pepl_worker_support::types::Reserve {
		let mut reserve = reserve_named(idx, symbol, 0, price);
		reserve.address = address;
		reserve
	}

	fn gate_map(reserves: &[(EvmAddress, EvmAddress)], answers: &[(EvmAddress, u128)]) -> GateMap {
		GateMap {
			reserves: reserves.iter().copied().collect(),
			answers: answers
				.iter()
				.map(|(gate, answer)| (*gate, U256::from(*answer)))
				.collect(),
			descriptions: HashMap::new(),
		}
	}

	fn poke_calldata() -> Vec<u8> {
		Into::<u32>::into(Function::Poke).to_be_bytes().to_vec()
	}

	fn legacy_call(to: EvmAddress, input: Vec<u8>, gas_limit: u64, signature_seed: u64) -> Transaction {
		let signature = ethereum::legacy::TransactionSignature::new(
			27,
			H256::from_low_u64_be(signature_seed),
			H256::from_low_u64_be(signature_seed),
		)
		.expect("sig in range");
		Transaction::Legacy(ethereum::LegacyTransaction {
			nonce: U256::zero(),
			gas_price: U256::zero(),
			gas_limit: U256::from(gas_limit),
			action: ethereum::TransactionAction::Call(to),
			value: U256::zero(),
			input,
			signature,
		})
	}

	fn int_word(price: U256) -> Vec<u8> {
		ethabi::encode(&[Token::Int(price)])
	}

	type TestBlock = hydradx_runtime::Block;
	type TestHash = <TestBlock as BlockT>::Hash;

	/// A gate whose `poke()` costs `poke_gas` and stores `price`.
	struct PokeApi {
		poke_gas: u64,
		price: U256,
		revert: Option<Vec<u8>>,
	}

	impl RuntimeApiProvider<TestBlock> for PokeApi {
		fn call(
			&self,
			_block: TestHash,
			_from: EvmAddress,
			_to: EvmAddress,
			data: Vec<u8>,
			gas_limit: U256,
		) -> Result<fp_evm::ExecutionInfoV2<Vec<u8>>, RuntimeApiErr> {
			if data != poke_calldata() {
				return Err(RuntimeApiErr::Dispatch(sp_runtime::DispatchError::Other(
					"unexpected call",
				)));
			}
			let (exit_reason, value) = if gas_limit < U256::from(self.poke_gas) {
				(fp_evm::ExitReason::Error(fp_evm::ExitError::OutOfGas), Vec::new())
			} else if let Some(data) = &self.revert {
				(fp_evm::ExitReason::Revert(fp_evm::ExitRevert::Reverted), data.clone())
			} else {
				(
					fp_evm::ExitReason::Succeed(fp_evm::ExitSucceed::Returned),
					int_word(self.price),
				)
			};
			Ok(fp_evm::ExecutionInfoV2 {
				exit_reason,
				value,
				used_gas: fp_evm::UsedGas {
					standard: U256::zero(),
					effective: U256::zero(),
				},
				weight_info: None,
				logs: Vec::new(),
			})
		}

		fn address_to_asset(&self, _block: TestHash, _address: EvmAddress) -> Result<Option<AssetId>, RuntimeApiErr> {
			Ok(None)
		}

		fn minimum_balance(&self, _block: TestHash, _asset_id: AssetId) -> Result<Balance, RuntimeApiErr> {
			Ok(0)
		}

		fn timestamp(&self, _block: TestHash) -> Option<Timestamp> {
			None
		}
	}

	#[test]
	fn gate_poke_target_should_return_gate_when_poke_is_sent_to_a_listed_gate_by_any_signer() {
		let gates = [USDC_GATE, DOT_GATE];

		assert_eq!(
			gate_poke_target(&legacy_call(DOT_GATE, poke_calldata(), MIN_POKE_GAS_LIMIT, 1), &gates),
			Some((DOT_GATE, U256::from(MIN_POKE_GAS_LIMIT)))
		);
		assert_eq!(
			gate_poke_target(&legacy_call(DOT_GATE, poke_calldata(), MIN_POKE_GAS_LIMIT, 2), &gates),
			Some((DOT_GATE, U256::from(MIN_POKE_GAS_LIMIT)))
		);
	}

	#[test]
	fn gate_poke_target_should_return_tx_gas_limit_when_poke_is_sent_to_a_listed_gate() {
		let tx = legacy_call(DOT_GATE, poke_calldata(), 65_000, 1);

		assert_eq!(
			gate_poke_target(&tx, &[DOT_GATE]),
			Some((DOT_GATE, U256::from(65_000u64)))
		);
	}

	#[test]
	fn gate_poke_target_should_return_none_when_gas_limit_is_below_minimum() {
		let tx = legacy_call(DOT_GATE, poke_calldata(), MIN_POKE_GAS_LIMIT - 1, 1);

		assert_eq!(gate_poke_target(&tx, &[DOT_GATE]), None);
	}

	#[test]
	fn gate_poke_target_should_return_none_when_target_is_not_a_listed_gate() {
		let tx = legacy_call(DOT_GATE, poke_calldata(), MIN_POKE_GAS_LIMIT, 1);

		assert_eq!(gate_poke_target(&tx, &[USDC_GATE]), None);
	}

	#[test]
	fn gate_poke_target_should_return_none_when_calldata_is_longer_than_the_poke_selector() {
		let mut input = poke_calldata();
		input.push(0);
		let tx = legacy_call(DOT_GATE, input, MIN_POKE_GAS_LIMIT, 1);

		assert_eq!(gate_poke_target(&tx, &[DOT_GATE]), None);
	}

	#[test]
	fn gate_poke_target_should_return_none_when_calldata_is_another_selector() {
		let input = Into::<u32>::into(Function::LatestAnswer).to_be_bytes().to_vec();
		let tx = legacy_call(DOT_GATE, input, MIN_POKE_GAS_LIMIT, 1);

		assert_eq!(gate_poke_target(&tx, &[DOT_GATE]), None);
	}

	#[test]
	fn decode_poke_price_should_return_price_when_word_is_positive() {
		assert_eq!(
			pepl_worker_support::decode_poke_price(&int_word(U256::from(418_895_000u64))),
			Some(U256::from(418_895_000u64))
		);
	}

	#[test]
	fn decode_poke_price_should_return_none_when_word_is_zero() {
		assert_eq!(pepl_worker_support::decode_poke_price(&int_word(U256::zero())), None);
	}

	#[test]
	fn decode_poke_price_should_return_none_when_word_is_negative() {
		// int256(-1)
		assert_eq!(pepl_worker_support::decode_poke_price(&int_word(U256::MAX)), None);
	}

	#[test]
	fn decode_poke_price_should_return_none_when_data_is_shorter_than_a_word() {
		let word = int_word(U256::from(418_895_000u64));

		assert_eq!(pepl_worker_support::decode_poke_price(&word[..31]), None);
	}

	#[test]
	fn decode_poke_price_should_return_none_when_data_is_empty() {
		assert_eq!(pepl_worker_support::decode_poke_price(&[]), None);
	}

	#[test]
	fn fetch_poke_price_should_fail_when_tx_gas_limit_is_below_poke_cost() {
		let api = PokeApi {
			poke_gas: 78_381,
			price: U256::from(418_895_000u64),
			revert: None,
		};

		let res = pepl_worker_support::fetch_poke_price(
			&api,
			TestHash::default(),
			contracts::RUNTIME_API_CALLER,
			DOT_GATE,
			U256::from(65_000u64),
		);

		assert!(matches!(
			res,
			Err(pepl_worker_support::types::Error::RuntimeApi(
				RuntimeApiErr::EvmExitReason(fp_evm::ExitReason::Error(fp_evm::ExitError::OutOfGas))
			))
		));
	}

	#[test]
	fn fetch_poke_price_should_return_price_when_tx_gas_limit_covers_poke_cost() {
		let api = PokeApi {
			poke_gas: 78_381,
			price: U256::from(418_895_000u64),
			revert: None,
		};

		let res = pepl_worker_support::fetch_poke_price(
			&api,
			TestHash::default(),
			contracts::RUNTIME_API_CALLER,
			DOT_GATE,
			U256::from(78_381u64),
		);

		assert_eq!(res.ok(), Some(Some(U256::from(418_895_000u64))));
	}

	fn gate_revert(error: &str, words: &[u64]) -> Vec<u8> {
		let selector = sp_core::hashing::keccak_256(error.as_bytes())[..4].to_vec();
		words.iter().fold(selector, |mut data, word| {
			data.extend(int_word(U256::from(*word)));
			data
		})
	}

	#[test]
	fn fetch_poke_price_should_return_none_when_gate_has_no_new_round() {
		let api = PokeApi {
			poke_gas: 53_300,
			price: U256::zero(),
			revert: Some(gate_revert(
				"StaleSourceRound(uint256,uint256)",
				&[1_797_426_354, 1_797_426_354],
			)),
		};

		let res = pepl_worker_support::fetch_poke_price(
			&api,
			TestHash::default(),
			contracts::RUNTIME_API_CALLER,
			DOT_GATE,
			U256::from(MIN_POKE_GAS_LIMIT),
		);

		assert_eq!(res.ok(), Some(None));
	}

	// Guard: only the gate's "nothing new" revert may let a pending DIA price stand in for the dry run.
	#[test]
	fn fetch_poke_price_should_fail_when_poke_reverts_with_another_error() {
		let api = PokeApi {
			poke_gas: 53_300,
			price: U256::zero(),
			revert: Some(gate_revert("VoidedSourceRound(uint256)", &[1_797_426_354])),
		};

		let res = pepl_worker_support::fetch_poke_price(
			&api,
			TestHash::default(),
			contracts::RUNTIME_API_CALLER,
			DOT_GATE,
			U256::from(MIN_POKE_GAS_LIMIT),
		);

		assert!(matches!(
			res,
			Err(pepl_worker_support::types::Error::RuntimeApi(
				RuntimeApiErr::EvmExitReason(fp_evm::ExitReason::Revert(fp_evm::ExitRevert::Reverted))
			))
		));
	}

	#[test]
	fn fetch_poke_price_should_fail_when_poke_succeeds_without_a_price() {
		let api = PokeApi {
			poke_gas: 78_381,
			price: U256::zero(),
			revert: None,
		};

		let res = pepl_worker_support::fetch_poke_price(
			&api,
			TestHash::default(),
			contracts::RUNTIME_API_CALLER,
			DOT_GATE,
			U256::from(78_381u64),
		);

		assert!(matches!(
			res,
			Err(pepl_worker_support::types::Error::TypeDecode("poke price"))
		));
	}

	#[test]
	fn apply_gate_poke_should_set_poke_price_when_reserve_reads_the_gate_directly() {
		let mut mm = money_market_of(vec![reserve_at(0, "DOT", DOT, 421_000_000)]);
		let gates = gate_map(&[(DOT, DOT_GATE)], &[(DOT_GATE, 421_000_000)]);

		let decisions = apply_gate_poke_and_decide(
			&LiquidationTaskConfig::default(),
			&mut mm,
			&gates,
			DOT_GATE,
			U256::from(418_895_000u64),
			&[],
		);

		assert_eq!(decisions, Vec::<Vec<LiquidationDecision>>::new());
		assert_eq!(price_of(&mm, "DOT"), U256::from(418_895_000u64));
	}

	#[test]
	fn apply_gate_poke_should_scale_derived_reserve_by_gate_price_ratio() {
		let mut mm = money_market_of(vec![reserve_at(0, "vDOT", VDOT, 650_000_000)]);
		let gates = gate_map(&[(VDOT, DOT_GATE)], &[(DOT_GATE, 421_000_000)]);

		apply_gate_poke_and_decide(
			&LiquidationTaskConfig::default(),
			&mut mm,
			&gates,
			DOT_GATE,
			U256::from(418_895_000u64),
			&[],
		);

		// 650_000_000 * 418_895_000 / 421_000_000
		assert_eq!(price_of(&mm, "vDOT"), U256::from(646_750_000u64));
	}

	#[test]
	fn apply_gate_poke_should_reprice_both_reserves_when_two_reserves_read_one_gate() {
		let mut mm = money_market_of(vec![
			reserve_at(0, "USDC", USDC, 100_000_000),
			reserve_at(1, "USDC.wh", USDC_WH, 100_000_000),
		]);
		let gates = gate_map(&[(USDC, USDC_GATE), (USDC_WH, USDC_GATE)], &[(USDC_GATE, 100_000_000)]);

		apply_gate_poke_and_decide(
			&LiquidationTaskConfig::default(),
			&mut mm,
			&gates,
			USDC_GATE,
			U256::from(99_950_000u64),
			&[],
		);

		assert_eq!(price_of(&mm, "USDC"), U256::from(99_950_000u64));
		assert_eq!(price_of(&mm, "USDC.wh"), U256::from(99_950_000u64));
	}

	#[test]
	fn gate_oracles_from_priority_json_should_return_only_entries_with_placeholder_signer() {
		let json = r#"[
			{"module": "Ethereum", "extrinsic": "transact", "transaction_data": {"Evm": {"call_address": "0xdee629af973ebf5bf261ace12ffd1900ac715f5e", "signer": "0x33a5e905fB83FcFB62B0Dd1595DfBc06792E054e"}}, "priority": 18446744073709551614},
			{"module": "Ethereum", "extrinsic": "transact", "transaction_data": {"Evm": {"call_address": "0x27f1b2c4E97f0795CAc1F3b5a963432D0d7585a5", "signer": "0x0000000000000000000000000000000000000000"}}, "priority": 18446744073709551614},
			{"module": "Ethereum", "extrinsic": "transact", "transaction_data": {"Evm": {"call_address": "0x48ae7803cd09c48434e3fc5629f15fb76f0b5ce5", "signer": "0xff0c624016c873d359dde711b42a2f475a5a07d3"}}, "priority": 18446744073709551614},
			{"module": "Ethereum", "extrinsic": "transact", "transaction_data": {"Evm": {"call_address": "0x0Ab549550478217a0278Fc537910938Fd5dDBAEb", "signer": "0x0000000000000000000000000000000000000000"}}, "priority": 18446744073709551614}
		]"#;

		assert_eq!(gate_oracles_from_priority_json(json), vec![DOT_GATE, USDC_GATE]);
	}

	#[test]
	fn priority_signer_should_be_placeholder_when_calldata_is_exactly_poke() {
		let tx = legacy_call(DOT_GATE, poke_calldata(), MIN_POKE_GAS_LIMIT, 1);

		assert_eq!(
			priority_signer(&tx, H160::repeat_byte(0x42)),
			contracts::GATE_POKE_SIGNER
		);
	}

	#[test]
	fn priority_signer_should_be_real_signer_when_poke_gas_limit_is_below_minimum() {
		let tx = legacy_call(DOT_GATE, poke_calldata(), MIN_POKE_GAS_LIMIT - 1, 1);

		assert_eq!(priority_signer(&tx, H160::repeat_byte(0x42)), H160::repeat_byte(0x42));
	}

	const DIA: EvmAddress = H160(hex!("944b7c9a5dea567b1c76133a8ba2f474ae5477ed"));
	const USDT: EvmAddress = H160(hex!("000000000000000000000000000000010000000a"));
	const POOL: EvmAddress = H160(hex!("1b02e051683b5cfac5929c25e84adb26ecf87b38"));
	const BORROWER: EvmAddress = H160([0xB0; 20]);
	const DIA_SENDER: EvmAddress = H160(hex!("723963d2abac25a2fde18c5c9207e9c74c810b5a"));

	// `handleIntentUpdate` calldata of the WBTC/USD update in mainnet block 18,198,859.
	const WBTC_UPDATE: [u8; 772] = hex!("7ea2f04c0000000000000000000000000000000000000000000000000000000000000020000000000000000000000000000000000000000000000000000000000000016000000000000000000000000000000000000000000000000000000000000001a0000000000000000000000000000000000000000000000000000000000000041a00000000000000000000000000000000000000000000000018f142d8e52752c9000000000000000000000000000000000000000000000000000000006b226a2300000000000000000000000000000000000000000000000000000000000001e00000000000000000000000000000000000000000000009484a75a4a65e000000000000000000000000000000000000000000000000000000000000006b225c1300000000000000000000000000000000000000000000000000000000000002200000000000000000000000000000000000000000000000000000000000000260000000000000000000000000ffe167086bd18d73c6e4ad99e1bf7011b90bef85000000000000000000000000000000000000000000000000000000000000000c4f7261636c6555706461746500000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000003312e3000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000008574254432f555344000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000a444941204f7261636c6500000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000004160df3670a170810464326ad91b7ea1969e95283ebccfa5bbcc2e26908b4263636004801bd9809a8f21897de855e9161367e7c8f44d82d13572571370c7081d601c00000000000000000000000000000000000000000000000000000000000000");

	fn dia_calldata(symbol: &str, price: U256) -> Vec<u8> {
		let mut input = Into::<u32>::into(Function::HandleIntentUpdate).to_be_bytes().to_vec();
		input.extend(ethabi::encode(&[Token::Tuple(vec![
			Token::String("OracleUpdate".to_string()),
			Token::String("1.0".to_string()),
			Token::Uint(U256::from(1_050u64)),
			Token::Uint(U256::from(1u64)),
			Token::Uint(U256::from(1_797_417_507u64)),
			Token::String(symbol.to_string()),
			Token::Uint(price),
			Token::Uint(U256::from(1_797_413_907u64)),
			Token::String("DIA Oracle".to_string()),
			Token::Bytes(vec![0x11; 65]),
			Token::Address(H160::repeat_byte(0xFF)),
		])]));
		input
	}

	// $4.18895 at the feed's 18 decimals
	fn dot_update() -> Vec<u8> {
		dia_calldata("DOT/USD", U256::from(4_188_950_000_000_000_000u64))
	}

	fn legacy_create(input: Vec<u8>) -> Transaction {
		let Transaction::Legacy(mut tx) = legacy_call(DIA, input, 1_000_000, 1) else {
			unreachable!("legacy_call builds a legacy transaction")
		};
		tx.action = ethereum::TransactionAction::Create;
		Transaction::Legacy(tx)
	}

	fn eip7702_call(to: EvmAddress, input: Vec<u8>) -> Transaction {
		Transaction::EIP7702(ethereum::EIP7702Transaction {
			chain_id: 222_222,
			nonce: U256::zero(),
			max_priority_fee_per_gas: U256::zero(),
			max_fee_per_gas: U256::zero(),
			gas_limit: U256::from(1_000_000u64),
			destination: ethereum::TransactionAction::Call(to),
			value: U256::zero(),
			data: input,
			access_list: Vec::new(),
			authorization_list: Vec::new(),
			signature: ethereum::eip2930::TransactionSignature::new(
				false,
				H256::from_low_u64_be(1),
				H256::from_low_u64_be(1),
			)
			.expect("sig in range"),
		})
	}

	#[test]
	fn dia_update_should_return_symbol_and_price_when_update_is_sent_to_dia_contract_by_any_signer() {
		let expected = Some(("DOT/USD".to_string(), U256::from(418_895_000u64)));

		assert_eq!(
			dia_update(&legacy_call(DIA, dot_update(), 1_000_000, 1), &[DIA]),
			expected
		);
		assert_eq!(
			dia_update(&legacy_call(DIA, dot_update(), 1_000_000, 2), &[DIA]),
			expected
		);
	}

	#[test]
	fn dia_update_should_return_none_when_target_is_another_contract() {
		let tx = legacy_call(DOT_GATE, dot_update(), 1_000_000, 1);

		assert_eq!(dia_update(&tx, &[DIA]), None);
	}

	#[test]
	fn dia_update_should_return_none_when_selector_differs() {
		let mut input = dot_update();
		input[..4].copy_from_slice(&Into::<u32>::into(Function::Poke).to_be_bytes());

		assert_eq!(dia_update(&legacy_call(DIA, input, 1_000_000, 1), &[DIA]), None);
	}

	#[test]
	fn dia_update_should_return_none_when_calldata_is_shorter_than_a_selector() {
		let tx = legacy_call(DIA, vec![0x7e, 0xa2, 0xf0], 1_000_000, 1);

		assert_eq!(dia_update(&tx, &[DIA]), None);
	}

	#[test]
	fn dia_update_should_return_none_when_update_is_in_old_set_value_format() {
		let mut input = Into::<u32>::into(Function::SetValue).to_be_bytes().to_vec();
		input.extend(ethabi::encode(&[
			Token::String("DOT/USD".to_string()),
			Token::Uint(U256::from(418_895_000u64)),
			Token::Uint(U256::from(1_797_413_907u64)),
		]));

		assert_eq!(dia_update(&legacy_call(DIA, input, 1_000_000, 1), &[DIA]), None);
	}

	#[test]
	fn dia_update_should_return_none_when_update_is_in_old_set_multiple_values_format() {
		let mut input = Into::<u32>::into(Function::SetMultipleValues).to_be_bytes().to_vec();
		input.extend(ethabi::encode(&[
			Token::Array(vec![Token::String("DOT/USD".to_string())]),
			Token::Array(vec![Token::Uint(
				(U256::from(418_895_000u64) << 128) | U256::from(1_797_413_907u64),
			)]),
		]));

		assert_eq!(dia_update(&legacy_call(DIA, input, 1_000_000, 1), &[DIA]), None);
	}

	#[test]
	fn dia_update_should_decode_symbol_and_price_when_calldata_is_a_mainnet_update() {
		let tx = legacy_call(DIA, WBTC_UPDATE.to_vec(), 1_000_000, 1);

		assert_eq!(
			dia_update(&tx, &[DIA]),
			Some(("WBTC/USD".to_string(), U256::from(4_383_482_929_469u64)))
		);
	}

	#[test]
	fn dia_update_should_round_price_down_when_scaling_to_eight_decimals() {
		let input = dia_calldata("DOT/USD", U256::from(1_234_567_899_999_999_999u64));

		assert_eq!(
			dia_update(&legacy_call(DIA, input, 1_000_000, 1), &[DIA]),
			Some(("DOT/USD".to_string(), U256::from(123_456_789u64)))
		);
	}

	#[test]
	fn dia_update_should_return_none_when_calldata_is_truncated() {
		let input = WBTC_UPDATE[..WBTC_UPDATE.len() - 32].to_vec();

		assert_eq!(dia_update(&legacy_call(DIA, input, 1_000_000, 1), &[DIA]), None);
	}

	#[test]
	fn dia_update_should_return_none_when_symbol_offset_points_past_calldata() {
		let mut input = WBTC_UPDATE.to_vec();
		// selector, tuple offset, then the symbol's offset as the sixth head word of the tuple
		let at = 4 + 32 + 5 * 32;
		input[at..at + 32].copy_from_slice(&U256::from(0x1_0000u64).to_big_endian());

		assert_eq!(dia_update(&legacy_call(DIA, input, 1_000_000, 1), &[DIA]), None);
	}

	#[test]
	fn dia_update_should_return_none_when_symbol_is_empty() {
		let input = dia_calldata("", U256::from(4_188_950_000_000_000_000u64));

		assert_eq!(dia_update(&legacy_call(DIA, input, 1_000_000, 1), &[DIA]), None);
	}

	#[test]
	fn dia_update_should_return_none_when_price_is_below_one_unit_at_eight_decimals() {
		let input = dia_calldata("DOT/USD", U256::from(9_999_999_999u64));

		assert_eq!(dia_update(&legacy_call(DIA, input, 1_000_000, 1), &[DIA]), None);
	}

	#[test]
	fn dia_update_should_return_none_when_transaction_creates_a_contract() {
		assert_eq!(dia_update(&legacy_create(dot_update()), &[DIA]), None);
	}

	#[test]
	fn dia_update_should_return_none_when_transaction_is_eip7702() {
		assert_eq!(dia_update(&eip7702_call(DIA, dot_update()), &[DIA]), None);
	}

	/// Answers every call with `outcome`: the call's exit reason, or `None` when the runtime API
	/// itself fails.
	struct DryRunApi {
		outcome: Option<(fp_evm::ExitReason, Vec<ethereum::Log>)>,
	}

	impl RuntimeApiProvider<TestBlock> for DryRunApi {
		fn call(
			&self,
			_block: TestHash,
			_from: EvmAddress,
			_to: EvmAddress,
			_data: Vec<u8>,
			_gas_limit: U256,
		) -> Result<fp_evm::ExecutionInfoV2<Vec<u8>>, RuntimeApiErr> {
			let (exit_reason, logs) =
				self.outcome
					.clone()
					.ok_or(RuntimeApiErr::Dispatch(sp_runtime::DispatchError::Other(
						"runtime api failed",
					)))?;
			Ok(fp_evm::ExecutionInfoV2 {
				exit_reason,
				value: Vec::new(),
				used_gas: fp_evm::UsedGas {
					standard: U256::zero(),
					effective: U256::zero(),
				},
				weight_info: None,
				logs,
			})
		}

		fn address_to_asset(&self, _block: TestHash, _address: EvmAddress) -> Result<Option<AssetId>, RuntimeApiErr> {
			Ok(None)
		}

		fn minimum_balance(&self, _block: TestHash, _asset_id: AssetId) -> Result<Balance, RuntimeApiErr> {
			Ok(0)
		}

		fn timestamp(&self, _block: TestHash) -> Option<Timestamp> {
			None
		}
	}

	fn log_of(address: EvmAddress, topic: H256) -> ethereum::Log {
		ethereum::Log {
			address,
			topics: vec![topic, H256::repeat_byte(0x9c)],
			data: Vec::new(),
		}
	}

	// `IntentRejected(bytes32,string,address,uint8)`: DIA's intent oracle refusing an update without reverting
	const INTENT_REJECTED: H256 = H256(hex!("d48db9cdc4ba21a654085a570349f13b3a7bcccab1129f59f759e2b604e76b78"));
	const STOPPED: fp_evm::ExitReason = fp_evm::ExitReason::Succeed(fp_evm::ExitSucceed::Stopped);

	fn dry_run(outcome: Option<(fp_evm::ExitReason, Vec<ethereum::Log>)>) -> bool {
		dia_update_succeeds(
			&DryRunApi { outcome },
			TestHash::default(),
			&legacy_call(DIA, dot_update(), 1_000_000, 1),
			DIA_SENDER,
		)
	}

	#[test]
	fn dia_update_succeeds_should_be_true_when_dry_run_stores_the_update() {
		assert!(dry_run(Some((
			STOPPED,
			vec![log_of(DIA, contracts::DIA_UPDATE_STORED)]
		))));
	}

	#[test]
	fn dia_update_succeeds_should_be_false_when_dry_run_rejects_the_update() {
		assert!(!dry_run(Some((STOPPED, vec![log_of(DIA, INTENT_REJECTED)]))));
	}

	#[test]
	fn dia_update_succeeds_should_be_false_when_stored_event_comes_from_another_contract() {
		assert!(!dry_run(Some((
			STOPPED,
			vec![log_of(DOT_GATE, contracts::DIA_UPDATE_STORED)]
		))));
	}

	#[test]
	fn dia_update_succeeds_should_be_false_when_dry_run_reverts() {
		assert!(!dry_run(Some((
			fp_evm::ExitReason::Revert(fp_evm::ExitRevert::Reverted),
			vec![log_of(DIA, contracts::DIA_UPDATE_STORED)]
		))));
	}

	#[test]
	fn dia_update_succeeds_should_be_false_when_dry_run_call_errors() {
		assert!(!dry_run(None));
	}

	fn reserve_cfg(
		idx: usize,
		symbol: &str,
		address: EvmAddress,
		price: u128,
		threshold_bps: u128,
		decimals: u8,
	) -> pepl_worker_support::types::Reserve {
		let mut reserve = reserve_at(idx, symbol, address, price);
		reserve.data.configuration =
			(U256::from(threshold_bps) << 16) | (U256::from(10_500u128) << 32) | (U256::from(decimals) << 48);
		reserve
	}

	fn user_reserve(collateral: u128, debt: u128) -> Option<pepl_worker_support::types::UserReserve> {
		Some(pepl_worker_support::types::UserReserve {
			collateral: U256::from(collateral),
			debt: U256::from(debt),
		})
	}

	fn instance_of(mm: MoneyMarket, borrower: Borrower) -> MmInstance {
		let mut gates = gate_map(&[(DOT, DOT_GATE)], &[(DOT_GATE, 421_000_000)]);
		gates.descriptions.insert("DOT/USD".to_string(), DOT_GATE);
		let mut instance = MmInstance::new("test", H160::repeat_byte(0xAA), Some(POOL), InstanceSource::Chain);
		instance.cached_mm = Some(MoneyMarket { pool: POOL, ..mm });
		instance.cached_gates = gates;
		instance.cached_borrowers = vec![borrower];
		instance.cached_at = Some(100);
		instance
	}

	// $1,000 of DOT collateral at a 70% threshold against $695 of USDT debt: health factor 1.0072,
	// 0.9971 once DOT falls 1% to $4.1679.
	fn dot_borrower_market() -> MmInstance {
		let mm = money_market_of(vec![
			reserve_cfg(0, "DOT", DOT, 421_000_000, 7_000, 10),
			reserve_cfg(1, "USDT", USDT, 100_000_000, 0, 6),
		]);
		let borrower = Borrower {
			configuration: pepl_worker_support::types::UserConfiguration(U256::from(0b0110u8)),
			address: BORROWER,
			reserves: vec![user_reserve(100_000_000_000, 0), user_reserve(0, 69_500_000_000)],
			emode_id: None,
			total_debt: U256::from(69_500_000_000u128),
			total_collateral: U256::from(100_000_000_000u128),
			updated_at: 0,
		};
		instance_of(mm, borrower)
	}

	// As `dot_borrower_market`, with $100 of ETH collateral as well and $775 of debt: health factor
	// 1.0065, 0.9974 once DOT falls 1%. The ETH option does not read the DOT gate.
	fn dot_and_eth_borrower_market() -> MmInstance {
		let mm = money_market_of(vec![
			reserve_cfg(0, "DOT", DOT, 421_000_000, 7_000, 10),
			reserve_cfg(1, "USDT", USDT, 100_000_000, 0, 6),
			reserve_cfg(2, "ETH", ETH, 310_000_000_000, 8_000, 18),
		]);
		let borrower = Borrower {
			configuration: pepl_worker_support::types::UserConfiguration(U256::from(0b10_0110u8)),
			address: BORROWER,
			reserves: vec![
				user_reserve(100_000_000_000, 0),
				user_reserve(0, 77_500_000_000),
				user_reserve(10_000_000_000, 0),
			],
			emode_id: None,
			total_debt: U256::from(77_500_000_000u128),
			total_collateral: U256::from(110_000_000_000u128),
			updated_at: 0,
		};
		instance_of(mm, borrower)
	}

	type Decided = (
		EvmAddress,
		InstanceKind,
		EvmAddress,
		AssetId,
		AssetId,
		u64,
		Option<BlockNumber>,
	);

	fn decided(candidates: Vec<(EvmAddress, InstanceKind, Vec<LiquidationDecision>)>) -> Vec<Decided> {
		candidates
			.into_iter()
			.flat_map(|(pool, kind, options)| {
				options.into_iter().map(move |d| {
					(
						pool,
						kind,
						d.user,
						d.collateral_asset,
						d.debt_asset,
						d.priority,
						d.valid_until,
					)
				})
			})
			.collect()
	}

	fn dot_at(price: u64, behind_gate_only: bool) -> GatePrice {
		GatePrice {
			gate: DOT_GATE,
			price: U256::from(price),
			behind_gate_only,
		}
	}

	#[test]
	fn gate_for_dia_key_should_return_gate_when_gate_description_equals_key() {
		assert_eq!(gate_for_dia_key(&[dot_borrower_market()], "DOT/USD"), Some(DOT_GATE));
	}

	#[test]
	fn gate_for_dia_key_should_return_none_when_no_gate_has_key() {
		assert_eq!(gate_for_dia_key(&[dot_borrower_market()], "AAVE/USD"), None);
	}

	#[test]
	fn apply_gate_poke_should_leave_reserve_alone_when_reserve_is_not_gated() {
		let mut mm = money_market_of(vec![
			reserve_at(0, "DOT", DOT, 421_000_000),
			reserve_at(1, "ETH", ETH, 310_000_000_000),
		]);
		let gates = gate_map(&[(DOT, DOT_GATE)], &[(DOT_GATE, 421_000_000)]);

		apply_gate_poke_and_decide(
			&LiquidationTaskConfig::default(),
			&mut mm,
			&gates,
			DOT_GATE,
			U256::from(418_895_000u64),
			&[],
		);

		assert_eq!(price_of(&mm, "ETH"), U256::from(310_000_000_000u64));
	}

	#[test]
	fn runtime_pokes_gates_should_be_true_when_spec_version_is_the_configured_one() {
		assert!(runtime_pokes_gates(GATE_POKE_SPEC_VERSION));
	}

	#[test]
	fn runtime_pokes_gates_should_be_false_when_spec_version_is_below_the_configured_one() {
		assert!(!runtime_pokes_gates(GATE_POKE_SPEC_VERSION - 1));
	}

	#[test]
	fn on_dia_update_should_return_price_for_options_behind_gate_when_runtime_pokes_gates() {
		let mut prices = PendingDiaPrices::default();

		assert_eq!(
			prices.on_dia_update(DOT_GATE, U256::from(416_790_000u64), 100, GATE_POKE_SPEC_VERSION),
			Some(dot_at(416_790_000, true))
		);
	}

	#[test]
	fn on_dia_update_should_return_none_when_runtime_does_not_poke_gates() {
		let mut prices = PendingDiaPrices::default();

		assert_eq!(
			prices.on_dia_update(DOT_GATE, U256::from(416_790_000u64), 100, GATE_POKE_SPEC_VERSION - 1),
			None
		);
	}

	#[test]
	fn on_dia_update_should_follow_spec_version_of_each_best_block_when_runtime_is_upgraded() {
		let mut prices = PendingDiaPrices::default();

		assert_eq!(
			prices.on_dia_update(DOT_GATE, U256::from(416_790_000u64), 100, GATE_POKE_SPEC_VERSION - 1),
			None
		);
		assert_eq!(
			prices.on_dia_update(DOT_GATE, U256::from(416_790_000u64), 101, GATE_POKE_SPEC_VERSION),
			Some(dot_at(416_790_000, true))
		);
	}

	fn copy_gas_limit() -> U256 {
		U256::from(MIN_COPY_POKE_GAS_LIMIT)
	}

	#[test]
	fn on_poke_should_return_none_when_dry_run_fails_and_dia_price_is_remembered() {
		let mut prices = PendingDiaPrices::default();
		prices.on_dia_update(DOT_GATE, U256::from(416_790_000u64), 100, GATE_POKE_SPEC_VERSION - 1);
		let out_of_gas = pepl_worker_support::types::Error::RuntimeApi(RuntimeApiErr::EvmExitReason(
			fp_evm::ExitReason::Error(fp_evm::ExitError::OutOfGas),
		));

		assert_eq!(prices.on_poke(DOT_GATE, Err(out_of_gas), copy_gas_limit(), 101), None);
	}

	#[test]
	fn on_poke_should_return_none_when_poke_has_nothing_new_and_too_little_gas_to_copy_a_round() {
		let mut prices = PendingDiaPrices::default();
		prices.on_dia_update(DOT_GATE, U256::from(416_790_000u64), 100, GATE_POKE_SPEC_VERSION - 1);

		assert_eq!(
			prices.on_poke(DOT_GATE, Ok(None), U256::from(MIN_COPY_POKE_GAS_LIMIT - 1), 101),
			None
		);
	}

	#[test]
	fn on_poke_should_return_dry_run_price_when_poke_stores_a_price() {
		let prices = PendingDiaPrices::default();

		assert_eq!(
			prices.on_poke(DOT_GATE, Ok(Some(U256::from(416_790_000u64))), copy_gas_limit(), 100),
			Some(dot_at(416_790_000, false))
		);
	}

	#[test]
	fn on_poke_should_return_remembered_dia_price_when_poke_has_nothing_new() {
		let mut prices = PendingDiaPrices::default();
		prices.on_dia_update(DOT_GATE, U256::from(416_790_000u64), 100, GATE_POKE_SPEC_VERSION - 1);

		assert_eq!(
			prices.on_poke(DOT_GATE, Ok(None), copy_gas_limit(), 101),
			Some(dot_at(416_790_000, false))
		);
	}

	#[test]
	fn on_poke_should_return_none_when_poke_has_nothing_new_and_no_dia_price_is_remembered() {
		let prices = PendingDiaPrices::default();

		assert_eq!(prices.on_poke(DOT_GATE, Ok(None), copy_gas_limit(), 100), None);
	}

	#[test]
	fn on_poke_should_return_none_when_remembered_dia_price_is_two_blocks_old() {
		let mut prices = PendingDiaPrices::default();
		prices.on_dia_update(DOT_GATE, U256::from(416_790_000u64), 100, GATE_POKE_SPEC_VERSION - 1);

		assert_eq!(prices.on_poke(DOT_GATE, Ok(None), copy_gas_limit(), 102), None);
	}

	#[test]
	fn on_poke_should_return_newest_dia_price_when_gate_got_a_newer_update() {
		let mut prices = PendingDiaPrices::default();
		prices.on_dia_update(DOT_GATE, U256::from(416_790_000u64), 100, GATE_POKE_SPEC_VERSION - 1);
		prices.on_dia_update(DOT_GATE, U256::from(415_000_000u64), 101, GATE_POKE_SPEC_VERSION - 1);

		assert_eq!(
			prices.on_poke(DOT_GATE, Ok(None), copy_gas_limit(), 102),
			Some(dot_at(415_000_000, false))
		);
	}

	#[test]
	fn fast_path_candidates_should_return_decision_when_dia_update_makes_borrower_liquidatable() {
		let gate_price = PendingDiaPrices::default()
			.on_dia_update(DOT_GATE, U256::from(416_790_000u64), 100, GATE_POKE_SPEC_VERSION)
			.expect("runtime pokes the gate");

		let candidates = fast_path_candidates(
			&LiquidationTaskConfig::default(),
			&[dot_borrower_market()],
			&gate_price,
			&HashMap::new(),
			100,
			Some(102),
		);

		assert_eq!(
			decided(candidates),
			vec![(POOL, InstanceKind::Generic, BORROWER, 0, 1, 990, Some(102))]
		);
	}

	#[test]
	fn fast_path_candidates_should_keep_only_options_behind_the_gate_when_runtime_pokes_gates() {
		let candidates = fast_path_candidates(
			&LiquidationTaskConfig::default(),
			&[dot_and_eth_borrower_market()],
			&dot_at(416_790_000, true),
			&HashMap::new(),
			100,
			Some(102),
		);

		assert_eq!(
			decided(candidates),
			vec![(POOL, InstanceKind::Generic, BORROWER, 0, 1, 1_090, Some(102))]
		);
	}

	#[test]
	fn fast_path_candidates_should_return_nothing_when_borrower_is_in_cooldown() {
		let cooldown = HashMap::from([((POOL, BORROWER), 102)]);

		let candidates = fast_path_candidates(
			&LiquidationTaskConfig::default(),
			&[dot_borrower_market()],
			&dot_at(416_790_000, true),
			&cooldown,
			100,
			Some(102),
		);

		assert_eq!(decided(candidates), Vec::<Decided>::new());
	}

	#[test]
	fn fast_path_candidates_should_return_decision_when_poke_from_someone_else_moves_price() {
		let gate_price = PendingDiaPrices::default()
			.on_poke(DOT_GATE, Ok(Some(U256::from(416_790_000u64))), copy_gas_limit(), 100)
			.expect("poke stores a price");

		let candidates = fast_path_candidates(
			&LiquidationTaskConfig::default(),
			&[dot_borrower_market()],
			&gate_price,
			&HashMap::new(),
			100,
			Some(102),
		);

		assert_eq!(
			decided(candidates),
			vec![(POOL, InstanceKind::Generic, BORROWER, 0, 1, 990, Some(102))]
		);
	}

	#[test]
	fn options_behind_gate_should_keep_options_whose_collateral_or_debt_reads_the_gate() {
		let options = vec![
			routable_decision(34, 10),
			routable_decision(5, 10),
			routable_decision(34, 5),
		];

		assert_eq!(
			options_behind_gate(options, &[5]),
			vec![routable_decision(5, 10), routable_decision(34, 5)]
		);
	}

	#[test]
	fn options_behind_gate_should_return_nothing_when_no_option_reads_the_gate() {
		assert_eq!(
			options_behind_gate(vec![routable_decision(34, 10)], &[5]),
			Vec::<LiquidationDecision>::new()
		);
	}

	#[test]
	fn priority_signer_should_be_dia_placeholder_when_tx_is_a_dia_update_from_any_signer() {
		let tx = legacy_call(DIA, dot_update(), 1_000_000, 1);

		assert_eq!(priority_signer(&tx, DIA_SENDER), contracts::DIA_UPDATE_SIGNER);
		assert_eq!(
			priority_signer(&tx, H160::repeat_byte(0x42)),
			contracts::DIA_UPDATE_SIGNER
		);
	}

	#[test]
	fn priority_signer_should_be_real_signer_when_dia_contract_is_called_with_another_selector() {
		let input = Into::<u32>::into(Function::GetValue).to_be_bytes().to_vec();
		let tx = legacy_call(DIA, input, 1_000_000, 1);

		assert_eq!(priority_signer(&tx, DIA_SENDER), DIA_SENDER);
	}

	const PRIORITY_JSON: &str = r#"[
		{"module": "Ethereum", "extrinsic": "transact", "transaction_data": {"Evm": {"call_address": "0x944b7c9a5dea567b1c76133a8ba2f474ae5477ed", "signer": "0x0000000000000000000000000000000000000001"}}, "priority": 18446744073709551615},
		{"module": "Ethereum", "extrinsic": "transact", "transaction_data": {"Evm": {"call_address": "0x27f1b2c4E97f0795CAc1F3b5a963432D0d7585a5", "signer": "0x0000000000000000000000000000000000000000"}}, "priority": 18446744073709551614},
		{"module": "Ethereum", "extrinsic": "transact", "transaction_data": {"Evm": {"call_address": "0x0Ab549550478217a0278Fc537910938Fd5dDBAEb", "signer": "0x0000000000000000000000000000000000000000"}}, "priority": 18446744073709551614}
	]"#;

	#[test]
	fn gate_oracles_from_priority_json_should_leave_out_dia_contract_when_json_lists_it() {
		assert_eq!(
			gate_oracles_from_priority_json(PRIORITY_JSON),
			vec![DOT_GATE, USDC_GATE]
		);
	}

	#[test]
	fn dia_contracts_from_priority_json_should_return_only_entries_with_dia_placeholder_signer() {
		assert_eq!(dia_contracts_from_priority_json(PRIORITY_JSON), vec![DIA]);
	}

	#[test]
	fn shipped_priority_json_should_lift_dia_contract_to_max_and_every_gate_one_below() {
		let entries: Vec<serde_json::Value> =
			serde_json::from_str(include_str!("../../../node/src/tx_priority.json")).expect("valid json");
		let lifted = |signer: EvmAddress| -> Vec<(EvmAddress, u64)> {
			entries
				.iter()
				.filter_map(|entry| {
					let evm = &entry["transaction_data"]["Evm"];
					let entry_signer: EvmAddress = serde_json::from_value(evm["signer"].clone()).ok()?;
					let address: EvmAddress = serde_json::from_value(evm["call_address"].clone()).ok()?;
					(entry_signer == signer).then(|| (address, entry["priority"].as_u64().expect("priority is u64")))
				})
				.collect()
		};

		assert_eq!(lifted(contracts::DIA_UPDATE_SIGNER), vec![(DIA, u64::MAX)]);
		assert_eq!(
			lifted(contracts::GATE_POKE_SIGNER)
				.into_iter()
				.map(|(_, priority)| priority)
				.collect::<Vec<_>>(),
			vec![u64::MAX - 1; 19]
		);
		assert_eq!(entries.len(), 20);
	}
}

fn routable_decision(collateral_asset: AssetId, debt_asset: AssetId) -> LiquidationDecision {
	LiquidationDecision {
		collateral_asset,
		debt_asset,
		user: sp_core::H160::repeat_byte(0xAB),
		debt_to_cover: 1_000,
		priority: 7,
		collateral_amount: 2_000,
		route: Route::new(),
		valid_until: None,
	}
}

// Pre-upgrade runtime or undecodable snapshot: keep the empty route so the router falls back to
// its stored routes, exactly as before routing existed.
#[test]
fn route_decision_should_keep_empty_route_when_liquidity_state_is_unavailable() {
	let decision = routable_decision(690, 44);

	assert_eq!(
		routing::route_decision(InstanceKind::Generic, None, decision.clone(), "test"),
		Ok(decision)
	);
}

/// Omnipool with assets 5 and 10 at price 1; every other venue empty.
fn omnipool_liquidity_state(slip_fee_levels: &[(AssetId, (u8, u8))]) -> routing::LiquidityState {
	use amm_simulator::omnipool::OmnipoolSnapshot;
	use pallet_omnipool::types::{AssetReserveState, SlipFeeConfig, SlipFeeLevels, Tradability};
	use std::sync::Arc;

	let pool = AssetReserveState {
		reserve: 1_000_000 * 10u128.pow(12),
		hub_reserve: 1_000_000 * 10u128.pow(12),
		shares: 1_000_000 * 10u128.pow(12),
		protocol_shares: 0,
		cap: u128::MAX,
		tradable: Tradability::all(),
	};
	let omnipool = OmnipoolSnapshot {
		assets: [(5, pool), (10, pool)].into_iter().collect(),
		hub_asset_id: 1,
		max_in_ratio: 3,
		max_out_ratio: 3,
		slip_fee: Some(SlipFeeConfig {
			max_slip_fee: sp_runtime::Permill::from_percent(50),
		}),
		slip_fee_levels: slip_fee_levels
			.iter()
			.map(|&(asset, (level_in, level_out))| (asset, SlipFeeLevels { level_in, level_out }))
			.collect(),
		..Default::default()
	};
	(
		Arc::new(omnipool),
		Arc::default(),
		Arc::new(amm_simulator::aave::Snapshot {
			reserves: Default::default(),
			contract: Default::default(),
			pairs: Vec::new(),
		}),
		Arc::default(),
		Arc::default(),
	)
}

// The route check runs before the dry run: pricing a lowered asset at the full slip fee would
// record a shortfall and halve a liquidation the chain accepts at full size.
#[test]
fn route_decision_should_accept_full_size_when_lowered_level_covers_debt() {
	let collateral_amount = 100_000 * 10u128.pow(12);
	let full = omnipool_liquidity_state(&[]);
	let lowered = omnipool_liquidity_state(&[(5, (0, 0)), (10, (0, 0))]);
	let (_, out_full) = routing::best_sell_route(&full, 5, 10, collateral_amount).expect("route at full level");
	let (route, out_lowered) =
		routing::best_sell_route(&lowered, 5, 10, collateral_amount).expect("route at lowered level");
	assert!(out_lowered > out_full);

	let decision = LiquidationDecision {
		debt_to_cover: (out_full + out_lowered) / 2,
		collateral_amount,
		..routable_decision(5, 10)
	};

	assert_eq!(
		routing::route_decision(InstanceKind::Generic, Some(&full), decision.clone(), "test"),
		Err(routing::Unroutable::Shortfall)
	);
	assert_eq!(
		routing::route_decision(InstanceKind::Generic, Some(&lowered), decision.clone(), "test"),
		Ok(LiquidationDecision { route, ..decision })
	);
}

#[test]
fn best_sell_route_should_use_in_level_of_asset_in_and_out_level_of_asset_out_when_levels_differ() {
	let collateral_amount = 100_000 * 10u128.pow(12);
	let mixed = omnipool_liquidity_state(&[(5, (0, 255)), (10, (255, 0))]);
	let lowered = omnipool_liquidity_state(&[(5, (0, 0)), (10, (0, 0))]);
	let full = omnipool_liquidity_state(&[]);
	let (_, out_mixed) = routing::best_sell_route(&mixed, 5, 10, collateral_amount).expect("route at mixed levels");
	let (_, out_lowered) =
		routing::best_sell_route(&lowered, 5, 10, collateral_amount).expect("route at lowered levels");
	let (_, out_full) = routing::best_sell_route(&full, 5, 10, collateral_amount).expect("route at full level");
	assert_eq!(out_mixed, out_lowered);
	assert_eq!(
		(out_lowered, out_full),
		(83_333_333_333_333_333, 70_312_500_000_000_000)
	);
}

const RAISED_FEES: (sp_runtime::Permill, sp_runtime::Permill) = (
	sp_runtime::Permill::from_percent(5),
	sp_runtime::Permill::from_percent(1),
);
const BASE_FEES: (sp_runtime::Permill, sp_runtime::Permill) = (
	sp_runtime::Permill::from_parts(2_500),
	sp_runtime::Permill::from_parts(500),
);
const BASE_FEE_SALE_AMOUNT: Balance = 100_000 * 10u128.pow(12);

/// `omnipool_liquidity_state` with the slip fee on and `fees` charged on assets 5 and 10.
fn liquidity_state_with_fees(
	fees: (sp_runtime::Permill, sp_runtime::Permill),
	base_fees: Option<(sp_runtime::Permill, sp_runtime::Permill)>,
) -> routing::LiquidityState {
	let mut state = omnipool_liquidity_state(&[]);
	let omnipool = std::sync::Arc::make_mut(&mut state.0);
	omnipool.fees = [(5, fees), (10, fees)].into_iter().collect();
	omnipool.base_fees = base_fees.map(|base| [(5, base), (10, base)].into_iter().collect());
	state
}

/// The sale priced the way the chain executes a liquidation sale: base fees, no slip fee.
fn base_fee_sale() -> (Route<AssetId>, Balance) {
	let mut state = liquidity_state_with_fees(BASE_FEES, None);
	std::sync::Arc::make_mut(&mut state.0).slip_fee = None;
	routing::best_sell_route(&state, 5, 10, BASE_FEE_SALE_AMOUNT).expect("route at base fees")
}

#[test]
fn route_decision_should_use_base_fees_when_snapshot_has_base_fees() {
	let (route, base_fee_out) = base_fee_sale();
	assert_eq!(base_fee_out, 83_086_899_454_143_922);
	let decision = LiquidationDecision {
		debt_to_cover: base_fee_out,
		collateral_amount: BASE_FEE_SALE_AMOUNT,
		..routable_decision(5, 10)
	};
	let state = liquidity_state_with_fees(RAISED_FEES, Some(BASE_FEES));

	assert_eq!(
		routing::route_decision(InstanceKind::Generic, Some(&state), decision.clone(), "test"),
		Ok(LiquidationDecision { route, ..decision })
	);
}

#[test]
fn route_decision_should_return_shortfall_when_snapshot_has_no_base_fees() {
	let (_, base_fee_out) = base_fee_sale();
	let decision = LiquidationDecision {
		debt_to_cover: base_fee_out,
		collateral_amount: BASE_FEE_SALE_AMOUNT,
		..routable_decision(5, 10)
	};
	let state = liquidity_state_with_fees(RAISED_FEES, None);

	assert_eq!(
		routing::route_decision(InstanceKind::Generic, Some(&state), decision, "test"),
		Err(routing::Unroutable::Shortfall)
	);
}

#[test]
fn decode_liquidity_state_should_return_none_when_snapshot_is_malformed() {
	assert!(routing::decode_liquidity_state(&[0xFF, 0x01], "test").is_none());
}

use hydradx_traits::router::PoolType;

const STABLE_POOL: AssetId = 100;
const STABLE_SALE_AMOUNT: Balance = 2_000 * 10u128.pow(12);

fn stableswap_flags(bits: u8) -> pallet_stableswap::types::Tradability {
	pallet_stableswap::types::Tradability::from_bits_truncate(bits)
}

/// As mainnet pool 146 held apyUSD: it can be bought and withdrawn, not sold or added.
const BUY_AND_REMOVE_ONLY: u8 = 0b1010;
const SELL_AND_ADD_ONLY: u8 = 0b0101;

/// `omnipool_liquidity_state` plus stableswap pool 100 holding assets 5 and 10, the better venue.
/// `stored` is `Stableswap::AssetTradability` of the pool as the worker reads it from storage.
fn liquidity_state_with_stable_pool(stored: &[(AssetId, u8)]) -> routing::LiquidityState {
	use hydra_dx_math::stableswap::types::AssetReserve;
	use pallet_stableswap::types::PoolSnapshot;

	let mut state = omnipool_liquidity_state(&[]);
	let pool = PoolSnapshot {
		assets: vec![5, 10].try_into().unwrap(),
		reserves: vec![AssetReserve::new(1_000_000 * 10u128.pow(12), 12); 2]
			.try_into()
			.unwrap(),
		amplification: 100,
		fee: sp_runtime::Permill::from_parts(400),
		block_fee: sp_runtime::Permill::from_parts(400),
		pegs: vec![(1, 1); 2].try_into().unwrap(),
		share_issuance: 2_000_000 * 10u128.pow(18),
	};
	std::sync::Arc::make_mut(&mut state.1).pools.insert(STABLE_POOL, pool);
	let stored: std::collections::BTreeMap<Vec<u8>, Vec<u8>> = stored
		.iter()
		.map(|(asset_id, bits)| {
			let key =
				pallet_stableswap::AssetTradability::<hydradx_runtime::Runtime>::hashed_key_for(STABLE_POOL, asset_id);
			(key, vec![*bits])
		})
		.collect();
	routing::fill_from_storage(&mut state, |key| stored.get(key).cloned());
	state
}

/// `liquidity_state_with_stable_pool` with the Omnipool emptied, so the pool is the only venue.
fn liquidity_state_with_stable_pool_only(stored: &[(AssetId, u8)]) -> routing::LiquidityState {
	let mut state = liquidity_state_with_stable_pool(stored);
	std::sync::Arc::make_mut(&mut state.0).assets.clear();
	state
}

fn stable_sale_decision(collateral_asset: AssetId, debt_asset: AssetId) -> LiquidationDecision {
	LiquidationDecision {
		debt_to_cover: STABLE_SALE_AMOUNT / 2,
		collateral_amount: STABLE_SALE_AMOUNT,
		..routable_decision(collateral_asset, debt_asset)
	}
}

fn route_of(hops: &[(hydradx_traits::router::PoolType<AssetId>, AssetId, AssetId)]) -> Route<AssetId> {
	Route::truncate_from(
		hops.iter()
			.map(|(pool, asset_in, asset_out)| hydradx_traits::router::Trade {
				pool: *pool,
				asset_in: *asset_in,
				asset_out: *asset_out,
			})
			.collect(),
	)
}

#[test]
fn fill_from_storage_should_set_stableswap_tradability_when_storage_holds_an_entry() {
	let state = liquidity_state_with_stable_pool(&[(5, BUY_AND_REMOVE_ONLY)]);

	assert_eq!(
		state.1.tradability,
		[((STABLE_POOL, 5), stableswap_flags(BUY_AND_REMOVE_ONLY))]
			.into_iter()
			.collect()
	);
}

// Guard: a read that fails reaches the worker as `None`, and must not stop liquidations.
#[test]
fn fill_from_storage_should_leave_stableswap_unrestricted_when_storage_returns_nothing() {
	let state = liquidity_state_with_stable_pool(&[]);

	assert!(state.1.tradability.is_empty());
	assert_eq!(
		routing::best_sell_route(&state, 5, 10, STABLE_SALE_AMOUNT),
		Some((
			route_of(&[(PoolType::Stableswap(STABLE_POOL), 5, 10)]),
			1_999_160_412_509_871
		))
	);
}

#[test]
fn route_decision_should_return_no_route_when_the_only_pool_refuses_the_collateral_sale() {
	let state = liquidity_state_with_stable_pool_only(&[(5, BUY_AND_REMOVE_ONLY)]);

	assert_eq!(
		routing::route_decision(InstanceKind::Generic, Some(&state), stable_sale_decision(5, 10), "test"),
		Err(routing::Unroutable::NoRoute)
	);
}

#[test]
fn route_decision_should_return_no_route_when_the_only_pool_refuses_to_pay_out_the_debt_asset() {
	let state = liquidity_state_with_stable_pool_only(&[(10, SELL_AND_ADD_ONLY)]);

	assert_eq!(
		routing::route_decision(InstanceKind::Generic, Some(&state), stable_sale_decision(5, 10), "test"),
		Err(routing::Unroutable::NoRoute)
	);
}

// Guard: the flags of mainnet pool 146 leave the other direction open, and the worker must keep
// using it.
#[test]
fn route_decision_should_route_through_the_pool_when_only_the_opposite_direction_is_disabled() {
	let decision = stable_sale_decision(10, 5);
	let unrestricted = routing::route_decision(
		InstanceKind::Generic,
		Some(&liquidity_state_with_stable_pool_only(&[])),
		decision.clone(),
		"test",
	);
	assert_eq!(
		unrestricted,
		Ok(LiquidationDecision {
			route: route_of(&[(PoolType::Stableswap(STABLE_POOL), 10, 5)]),
			..decision.clone()
		})
	);
	let state = liquidity_state_with_stable_pool_only(&[(5, BUY_AND_REMOVE_ONLY)]);

	assert_eq!(
		routing::route_decision(InstanceKind::Generic, Some(&state), decision, "test"),
		unrestricted
	);
}

#[test]
fn route_decision_should_sell_on_another_venue_when_the_pool_refuses_the_collateral_sale() {
	let decision = stable_sale_decision(5, 10);
	assert_eq!(
		routing::route_decision(
			InstanceKind::Generic,
			Some(&liquidity_state_with_stable_pool(&[])),
			decision.clone(),
			"test"
		),
		Ok(LiquidationDecision {
			route: route_of(&[(PoolType::Stableswap(STABLE_POOL), 5, 10)]),
			..decision.clone()
		})
	);
	let state = liquidity_state_with_stable_pool(&[(5, BUY_AND_REMOVE_ONLY)]);

	assert_eq!(
		routing::route_decision(InstanceKind::Generic, Some(&state), decision.clone(), "test"),
		Ok(LiquidationDecision {
			route: route_of(&[(PoolType::Omnipool, 5, 10)]),
			..decision
		})
	);
}

#[test]
fn first_viable_liquidation_should_return_next_option_when_first_dry_run_fails() {
	let pool = EvmAddress::repeat_byte(0x11);
	let failing = routable_decision(690, 44);
	let viable = routable_decision(5, 10);
	let dry_runs = AtomicUsize::new(0);
	let mut verdicts = vec![
		DryRun::WouldSucceed,
		DryRun::WouldFail(sp_runtime::DispatchError::Other("NotProfitable")),
	];
	let mut dry_run_calls = Vec::new();

	let call = first_viable_liquidation(
		pool,
		InstanceKind::Generic,
		vec![failing.clone(), viable.clone()],
		None,
		&dry_runs,
		|call| {
			dry_run_calls.push(call);
			verdicts.pop().expect("one verdict per dry run")
		},
		"test",
	);

	assert_eq!(call, Some(liquidation_call(&viable, pool)));
	assert_eq!(
		dry_run_calls,
		vec![liquidation_call(&failing, pool), liquidation_call(&viable, pool)]
	);
	assert_eq!(dry_runs.load(Ordering::Relaxed), 2);
}

fn not_profitable() -> DryRun {
	DryRun::WouldFail(pallet_liquidation::Error::<hydradx_runtime::Runtime>::NotProfitable.into())
}

// How an EVM revert the runtime has no error for reaches the worker.
fn unmapped_revert() -> DryRun {
	DryRun::WouldFail(sp_runtime::DispatchError::Other(""))
}

#[test]
fn first_viable_liquidation_should_return_half_size_when_no_option_is_profitable_at_full_size() {
	let pool = EvmAddress::repeat_byte(0x11);
	let best = routable_decision(690, 44);
	let other = routable_decision(5, 10);
	let half_of_best = LiquidationDecision {
		debt_to_cover: 500,
		collateral_amount: 1_000,
		..best.clone()
	};
	let dry_runs = AtomicUsize::new(0);
	let mut verdicts = vec![DryRun::WouldSucceed, not_profitable(), not_profitable()];
	let mut dry_run_calls = Vec::new();

	let call = first_viable_liquidation(
		pool,
		InstanceKind::Generic,
		vec![best.clone(), other.clone()],
		None,
		&dry_runs,
		|call| {
			dry_run_calls.push(call);
			verdicts.pop().expect("one verdict per dry run")
		},
		"test",
	);

	assert_eq!(call, Some(liquidation_call(&half_of_best, pool)));
	assert_eq!(
		dry_run_calls,
		vec![
			liquidation_call(&best, pool),
			liquidation_call(&other, pool),
			liquidation_call(&half_of_best, pool)
		]
	);
	assert_eq!(dry_runs.load(Ordering::Relaxed), 3);
}

#[test]
fn first_viable_liquidation_should_retry_only_unprofitable_options_at_half_size() {
	let pool = EvmAddress::repeat_byte(0x11);
	let best = routable_decision(690, 44);
	let other = routable_decision(5, 10);
	let half_of_other = LiquidationDecision {
		debt_to_cover: 500,
		collateral_amount: 1_000,
		..other.clone()
	};
	let dry_runs = AtomicUsize::new(0);
	let mut verdicts = vec![DryRun::WouldSucceed, not_profitable(), unmapped_revert()];
	let mut dry_run_calls = Vec::new();

	let call = first_viable_liquidation(
		pool,
		InstanceKind::Generic,
		vec![best.clone(), other.clone()],
		None,
		&dry_runs,
		|call| {
			dry_run_calls.push(call);
			verdicts.pop().expect("one verdict per dry run")
		},
		"test",
	);

	assert_eq!(call, Some(liquidation_call(&half_of_other, pool)));
	assert_eq!(
		dry_run_calls,
		vec![
			liquidation_call(&best, pool),
			liquidation_call(&other, pool),
			liquidation_call(&half_of_other, pool)
		]
	);
	assert_eq!(dry_runs.load(Ordering::Relaxed), 3);
}

#[test]
fn first_viable_liquidation_should_not_retry_smaller_when_failure_is_not_a_shortfall() {
	let dry_runs = AtomicUsize::new(0);

	let call = first_viable_liquidation(
		EvmAddress::repeat_byte(0x11),
		InstanceKind::Generic,
		vec![routable_decision(690, 44), routable_decision(5, 10)],
		None,
		&dry_runs,
		|_| unmapped_revert(),
		"test",
	);

	assert_eq!(call, None);
	assert_eq!(dry_runs.load(Ordering::Relaxed), 2);
}

#[test]
fn first_viable_liquidation_should_return_none_when_no_size_is_profitable() {
	let dry_runs = AtomicUsize::new(0);

	let call = first_viable_liquidation(
		EvmAddress::repeat_byte(0x11),
		InstanceKind::Generic,
		vec![routable_decision(690, 44), routable_decision(5, 10)],
		None,
		&dry_runs,
		|_| not_profitable(),
		"test",
	);

	assert_eq!(call, None);
	assert_eq!(
		dry_runs.load(Ordering::Relaxed),
		2 * (MAX_SIZE_DOWN_HALVINGS as usize + 1)
	);
}

#[test]
fn next_block_timestamp_should_advance_after_the_extra_fill_block() {
	assert_eq!(next_block_timestamp(1_794_239_616, MAX_BLOCKS_PER_SLOT), 1_794_239_622);
}

#[test]
fn next_block_timestamp_should_keep_now_while_the_extra_fill_block_is_available() {
	for blocks_at_now in 1..MAX_BLOCKS_PER_SLOT {
		assert_eq!(next_block_timestamp(1_794_239_616, blocks_at_now), 1_794_239_616);
	}
}

#[test]
fn liquidation_valid_until_should_be_two_blocks_after_decision_when_runtime_has_expiring_call() {
	assert_eq!(liquidation_valid_until(SUBMIT_LIQUIDATION_SPEC_VERSION, 100), Some(102));
}

#[test]
fn liquidation_valid_until_should_be_none_when_runtime_predates_expiring_call() {
	assert_eq!(liquidation_valid_until(SUBMIT_LIQUIDATION_SPEC_VERSION - 1, 100), None);
}

#[test]
fn submit_cooldown_blocks_should_be_liquidation_lifetime_when_liquidation_expires() {
	assert_eq!(submit_cooldown_blocks(Some(102)), 2);
}

#[test]
fn submit_cooldown_blocks_should_be_four_when_liquidation_does_not_expire() {
	assert_eq!(submit_cooldown_blocks(None), 4);
}

#[test]
fn liquidation_call_should_be_submit_liquidation_when_decision_expires() {
	let pool = sp_core::H160::repeat_byte(0x09);
	let decision = LiquidationDecision {
		valid_until: Some(102),
		..routable_decision(5, 10)
	};

	assert_eq!(
		liquidation_call(&decision, pool),
		RuntimeCall::Liquidation(pallet_liquidation::Call::submit_liquidation {
			pool,
			collateral_asset: 5,
			debt_asset: 10,
			user: sp_core::H160::repeat_byte(0xAB),
			debt_to_cover: 1_000,
			route: Route::new(),
			priority: 7,
			valid_until: 102,
		})
	);
}

#[test]
fn liquidation_call_should_be_liquidate_with_pool_when_decision_does_not_expire() {
	let pool = sp_core::H160::repeat_byte(0x09);

	assert_eq!(
		liquidation_call(&routable_decision(5, 10), pool),
		RuntimeCall::Liquidation(pallet_liquidation::Call::liquidate_with_pool {
			pool,
			collateral_asset: 5,
			debt_asset: 10,
			user: sp_core::H160::repeat_byte(0xAB),
			debt_to_cover: 1_000,
			route: Route::new(),
			unsigned_priority: Some(7),
		})
	);
}
