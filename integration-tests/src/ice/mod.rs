// Snapshot block: 0xfa54abacaf26b68fda809d6284953d328c19df38182014a4f148399b49881ac8
pub const PATH_TO_SNAPSHOT: &str = "snapshots/ice/mainnet_apr";

mod cross_pair;
mod dca;
mod dca_early;
mod dry_run;
mod forward;
pub(crate) mod harness;
mod locked_reserve;
mod match_first;
mod netting;
mod node_solver;
mod oracle_routes;
mod passthrough;
mod recorder;
mod slip_fee_level;
mod slip_fee_level_figures;
mod solver;
mod split;
mod stableswap_tradability;
mod stuck_intents;
mod whole_output;
