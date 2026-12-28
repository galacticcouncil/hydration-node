#![cfg(test)]
// Benchmark builds wire dummy routers and price providers into the runtime, which breaks these tests
#![cfg(not(feature = "runtime-benchmarks"))]
mod aave_router;
mod aave_simulator;
mod asset_registry;
mod bonds;
mod call_filter;
mod cerebro_diff;
mod circuit_breaker;
mod contracts;
mod cross_chain_transfer;
mod deposit_limiter;
mod dispatcher;
mod driver;
mod dust;
mod dust_removal_whitelist;
mod dynamic_fees;
mod erc20;
mod evm;
mod evm_permit;
mod exchange_asset;
mod fee_calculation;
mod fee_processor;
mod fee_receivers;
mod gated_oracle_liquidation;
mod gigahdx;
mod gigahdx_rewards;
mod global_withdraw_limit;
mod hsm;
mod ice;
mod insufficient_assets;
mod liquidation;
mod multi_payment;
mod non_native_fee;
mod omnipool_add_all_liquidity;
mod omnipool_fixed_fees;
mod omnipool_init;
mod omnipool_liquidation_base_fee;
mod omnipool_liquidity_mining;
mod omnipool_remove_all_liquidity;
mod omnipool_slip_fees;
mod omnipool_slip_fees_xval;
mod oracle;
mod otc;
mod parameters;
mod pepl;
mod polkadot_test_net;
mod referrals;
mod revenue_processor;
mod router;
mod sessions;
mod stableswap;
mod stableswap_curve_comparison;
mod staking;
mod transact_call_filter;
mod uniswap_v3_router;
mod utility;
pub mod utils;
mod vesting;
mod xcm;
mod xcm_aliasers;
mod xcm_pause;
mod xyk;
mod xyk_liquidity_mining;
mod xyk_simulator;

#[macro_export]
macro_rules! assert_balance {
	( $who:expr, $asset:expr, $amount:expr) => {{
		assert_eq!(Currencies::free_balance($asset, &$who), $amount);
	}};
}

#[macro_export]
macro_rules! assert_reserved_balance {
	( $who:expr, $asset:expr, $amount:expr) => {{
		pretty_assertions::assert_eq!(Currencies::reserved_balance($asset, &$who), $amount);
	}};
}
