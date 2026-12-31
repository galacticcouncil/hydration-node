//! Decides which ICE solution may be submitted: dry-runs it, and keeps an intent that cannot
//! execute from blocking the others.

use frame_support::__private::sp_tracing::tracing;
use ice_support::{IntentId, Solution};
use pepl_worker::DryRun;
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

pub const HOLD_BLOCKS: u32 = 10;
/// Every this many holds an intent is submitted alone without a dry run, so a dry run that is
/// wrong about it cannot keep it out forever.
pub const HOLDS_BEFORE_UNCHECKED_SUBMIT: u32 = 30;
pub const SEARCH_BUDGET: Duration = Duration::from_millis(300);

const LOG_TARGET: &str = "ice-solver-worker";

/// Intents left out of the solutions because they failed a dry run on their own.
#[derive(Default)]
pub struct Holds {
	held: BTreeMap<IntentId, Hold>,
	/// Intents of a failing solution that already passed alone, so a search cut short by its
	/// budget continues with the others.
	passed_alone: BTreeSet<IntentId>,
}

struct Hold {
	until: u32,
	count: u32,
}

impl Holds {
	fn is_held(&self, id: IntentId, block: u32) -> bool {
		self.held.get(&id).is_some_and(|hold| block < hold.until)
	}

	/// Returns whether the intent is now due an unchecked submission.
	fn hold(&mut self, id: IntentId, block: u32) -> bool {
		let hold = self.held.entry(id).or_insert(Hold { until: 0, count: 0 });
		hold.until = block.saturating_add(HOLD_BLOCKS);
		hold.count = hold.count.saturating_add(1);
		hold.count % HOLDS_BEFORE_UNCHECKED_SUBMIT == 0
	}

	fn solution_passed(&mut self, solution: &Solution) {
		self.passed_alone.clear();
		for intent in &solution.resolved_intents {
			self.held.remove(&intent.id);
		}
	}

	/// Drops intents that are gone; one still pending is tried again as soon as its hold ends.
	fn forget_expired(&mut self, block: u32) {
		self.held
			.retain(|_, hold| block < hold.until.saturating_add(10 * HOLD_BLOCKS));
	}
}

/// The solution to submit at `block`, if any.
///
/// When the solution over all of `ids` fails its dry run, each of its intents is solved and
/// dry-run alone, for at most `search_budget`. Those that fail are held back and the rest is solved
/// again. A dry run that could not run at all counts as passed: it must not stop the solver.
pub fn select_solution(
	block: u32,
	ids: &[IntentId],
	holds: &mut Holds,
	search_budget: Duration,
	mut solve: impl FnMut(&BTreeSet<IntentId>) -> Option<Solution>,
	mut dry_run: impl FnMut(&Solution) -> DryRun,
) -> Option<Solution> {
	holds.forget_expired(block);
	let mut active: BTreeSet<IntentId> = ids.iter().copied().filter(|id| !holds.is_held(*id, block)).collect();
	if active.is_empty() {
		return None;
	}

	let mut failure = |solution: &Solution| match dry_run(solution) {
		DryRun::WouldSucceed => None,
		DryRun::WouldFail(e) => Some(e),
		DryRun::Unknown => {
			tracing::warn!(target: LOG_TARGET, "dry run unavailable at block {block}, solution counts as passed");
			None
		}
	};

	let batch = solve(&active)?;
	let Some(error) = failure(&batch) else {
		holds.solution_passed(&batch);
		return Some(batch);
	};
	let batch_ids: Vec<IntentId> = batch.resolved_intents.iter().map(|intent| intent.id).collect();
	tracing::warn!(target: LOG_TARGET, "solution not submitted at block {block}, dry run failed: {error:?}, intents={batch_ids:?}");

	let mut failed_alone = Vec::new();
	if batch_ids.len() == 1 {
		failed_alone.push((batch_ids[0], batch));
	} else {
		let search = Instant::now();
		let mut finished = true;
		for id in batch_ids {
			if holds.passed_alone.contains(&id) {
				continue;
			}
			let Some(alone) = solve(&BTreeSet::from([id])) else {
				holds.passed_alone.insert(id);
				continue;
			};
			if let Some(error) = failure(&alone) {
				tracing::warn!(target: LOG_TARGET, "intent {id} fails alone at block {block}: {error:?}, held for {HOLD_BLOCKS} blocks");
				failed_alone.push((id, alone));
			} else {
				holds.passed_alone.insert(id);
			}
			if search.elapsed() >= search_budget {
				finished = false;
				break;
			}
		}
		if finished {
			holds.passed_alone.clear();
		}
	}

	if failed_alone.is_empty() {
		return None;
	}
	let mut unchecked = None;
	for (id, alone) in failed_alone {
		active.remove(&id);
		if holds.hold(id, block) {
			unchecked = Some((id, alone));
		}
	}
	if let Some((id, alone)) = unchecked {
		tracing::warn!(target: LOG_TARGET, "submitting intent {id} alone without a dry run at block {block}, it was held {HOLDS_BEFORE_UNCHECKED_SUBMIT} times");
		return Some(alone);
	}
	if active.is_empty() {
		return None;
	}

	let rest = solve(&active)?;
	if let Some(error) = failure(&rest) {
		tracing::warn!(target: LOG_TARGET, "remaining solution not submitted at block {block}, dry run failed: {error:?}");
		return None;
	}
	holds.solution_passed(&rest);
	Some(rest)
}

#[cfg(test)]
mod tests {
	use super::*;
	use ice_support::{Intent, IntentData, Partial, SwapData};
	use sp_runtime::DispatchError;

	const FAILURE: DispatchError = DispatchError::Other("cannot execute");

	fn solution(ids: &BTreeSet<IntentId>) -> Option<Solution> {
		let intents: Vec<Intent> = ids
			.iter()
			.map(|id| Intent {
				id: *id,
				data: IntentData::Swap(SwapData {
					asset_in: 1,
					asset_out: 2,
					amount_in: 100,
					amount_out: 100,
					partial: Partial::No,
				}),
			})
			.collect();
		(!intents.is_empty()).then(|| Solution::new(intents.try_into().unwrap(), Default::default(), 0))
	}

	fn resolved(solution: &Solution) -> Vec<IntentId> {
		solution.resolved_intents.iter().map(|r| r.id).collect()
	}

	/// Runs one block; a dry run fails when the solution holds any of `bad`. Returns the submitted
	/// intents and what was dry-run.
	fn run(
		block: u32,
		ids: &[IntentId],
		bad: &[IntentId],
		holds: &mut Holds,
		budget: Duration,
	) -> (Option<Vec<IntentId>>, Vec<Vec<IntentId>>) {
		let mut dry_runs = Vec::new();
		let submitted = select_solution(block, ids, holds, budget, solution, |s| {
			let ids = resolved(s);
			let fails = ids.iter().any(|id| bad.contains(id));
			dry_runs.push(ids);
			if fails {
				DryRun::WouldFail(FAILURE)
			} else {
				DryRun::WouldSucceed
			}
		});
		(submitted.as_ref().map(resolved), dry_runs)
	}

	#[test]
	fn select_solution_should_submit_after_one_dry_run_when_it_passes() {
		let result = run(1, &[1, 2], &[], &mut Holds::default(), SEARCH_BUDGET);
		assert_eq!(result, (Some(vec![1, 2]), vec![vec![1, 2]]));
	}

	#[test]
	fn select_solution_should_submit_when_dry_run_is_unavailable() {
		let submitted = select_solution(1, &[1, 2], &mut Holds::default(), SEARCH_BUDGET, solution, |_| {
			DryRun::Unknown
		});
		assert_eq!(submitted.as_ref().map(resolved), Some(vec![1, 2]));
	}

	#[test]
	fn select_solution_should_not_submit_when_the_only_intent_fails() {
		let result = run(1, &[1], &[1], &mut Holds::default(), SEARCH_BUDGET);
		assert_eq!(result, (None, vec![vec![1]]));
	}

	#[test]
	fn select_solution_should_submit_the_rest_when_one_intent_fails() {
		let result = run(1, &[1, 2, 3], &[2], &mut Holds::default(), SEARCH_BUDGET);
		assert_eq!(
			result,
			(
				Some(vec![1, 3]),
				vec![vec![1, 2, 3], vec![1], vec![2], vec![3], vec![1, 3]]
			)
		);
	}

	#[test]
	fn select_solution_should_not_submit_when_no_single_intent_is_to_blame() {
		let mut dry_runs = 0;
		let submitted = select_solution(1, &[1, 2], &mut Holds::default(), SEARCH_BUDGET, solution, |s| {
			dry_runs += 1;
			if s.resolved_intents.len() > 1 {
				DryRun::WouldFail(FAILURE)
			} else {
				DryRun::WouldSucceed
			}
		});
		assert!(submitted.is_none());
		assert_eq!(dry_runs, 3);
	}

	#[test]
	fn select_solution_should_leave_an_intent_out_until_its_hold_expires() {
		let mut holds = Holds::default();
		run(1, &[1, 2], &[2], &mut holds, SEARCH_BUDGET);

		let last_held = run(HOLD_BLOCKS, &[1, 2], &[], &mut holds, SEARCH_BUDGET);
		assert_eq!(last_held, (Some(vec![1]), vec![vec![1]]));
		let expired = run(1 + HOLD_BLOCKS, &[1, 2], &[], &mut holds, SEARCH_BUDGET);
		assert_eq!(expired, (Some(vec![1, 2]), vec![vec![1, 2]]));
	}

	#[test]
	fn select_solution_should_submit_an_intent_alone_when_it_reaches_the_hold_limit() {
		let mut holds = Holds::default();
		let mut submitted = Vec::new();
		for n in 0..HOLDS_BEFORE_UNCHECKED_SUBMIT {
			submitted.push(run(1 + n * HOLD_BLOCKS, &[1, 2], &[2], &mut holds, SEARCH_BUDGET).0);
		}
		let mut expected = vec![Some(vec![1]); HOLDS_BEFORE_UNCHECKED_SUBMIT as usize - 1];
		expected.push(Some(vec![2]));
		assert_eq!(submitted, expected);
	}

	#[test]
	fn select_solution_should_start_counting_holds_again_when_an_intent_passes() {
		let mut holds = Holds::default();
		run(1, &[2], &[2], &mut holds, SEARCH_BUDGET);
		run(1 + HOLD_BLOCKS, &[2], &[], &mut holds, SEARCH_BUDGET);
		assert!(holds.held.is_empty());
	}

	#[test]
	fn select_solution_should_continue_the_search_in_the_next_block_when_the_budget_runs_out() {
		let mut holds = Holds::default();
		let first = run(1, &[1, 2, 3], &[2], &mut holds, Duration::ZERO);
		assert_eq!(first, (None, vec![vec![1, 2, 3], vec![1]]));
		let second = run(2, &[1, 2, 3], &[2], &mut holds, Duration::ZERO);
		assert_eq!(second, (Some(vec![1, 3]), vec![vec![1, 2, 3], vec![2], vec![1, 3]]));
	}
}
