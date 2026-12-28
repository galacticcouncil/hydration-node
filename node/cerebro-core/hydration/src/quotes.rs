//! Prices of money-market reserves from outside the chain, as a feed reported them, and how far
//! each can be trusted when it is read.

use cerebro_core::lending::{OutsideQuote, QuoteState};
use cerebro_core::EvmAddress;
use std::collections::BTreeMap;
use std::time::Instant;

/// An observation time further ahead of this node's clock than this is not believed.
pub const CLOCK_SKEW_SECS: u64 = 60;

/// Successful rounds in a row without any usable observation time after which the feed's quotes
/// count as missing.
pub const UNTIMED_ROUNDS: u32 = 3;

/// The quotes one judgement may use, by reserve: fresh and degraded ones.
pub type QuoteViews = BTreeMap<EvmAddress, OutsideQuote>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Windows {
	/// Below this age a quote may stop a transaction.
	pub fresh_secs: u64,
	/// From this age on a quote is ignored.
	pub max_age_secs: u64,
}

/// When a round's answer arrived, by each clock that matters.
#[derive(Clone, Copy, Debug)]
pub struct Receipt {
	pub at: Instant,
	/// UNIX seconds.
	pub utc: u64,
	pub block: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Quote {
	pub id: String,
	pub usd: f64,
	pub received: Instant,
	pub received_utc: u64,
	pub received_block: u32,
	pub observed_at: Option<u64>,
	/// Fetches in a row that brought nothing usable for this reserve. The quote is kept, degraded.
	pub failures: u32,
}

impl Quote {
	/// The time since the provider observed it, or since this node received it when the provider
	/// gave no time. An answer repeating an old observation doesn't make it young.
	pub fn age_secs(&self, now: Instant) -> u64 {
		let held = now.saturating_duration_since(self.received).as_secs();
		let lag = self.observed_at.map_or(0, |t| self.received_utc.saturating_sub(t));
		held.saturating_add(lag)
	}

	pub fn state(&self, now: Instant, w: &Windows) -> QuoteState {
		let age = self.age_secs(now);
		if age >= w.max_age_secs {
			QuoteState::Expired
		} else if self.failures > 0 || self.observed_at.is_none() || age >= w.fresh_secs {
			QuoteState::Degraded
		} else {
			QuoteState::Fresh
		}
	}
}

/// What a round brought for one reserve.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fetched {
	Price {
		usd: f64,
		observed_at: Option<u64>,
	},
	/// The answer left the reserve's id out.
	Missing,
	/// The request carrying the reserve's id failed.
	Failed,
}

/// What the store did with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recorded {
	Stored,
	/// The answer was older than the stored observation, which stays.
	Older,
	/// The answer repeated the stored observation, which stays with its age.
	Same,
	/// The answer had no provider time and the stored quote has one: it stays, degraded.
	Untimed,
	/// Not a finite positive price, or observed beyond the clock skew in the future.
	Invalid,
	Missing,
	Failed,
}

impl Recorded {
	/// The fetch counts as successful for its reserve.
	pub fn refreshed(self) -> bool {
		matches!(self, Recorded::Stored | Recorded::Older | Recorded::Same)
	}

	/// The provider answered with a valid price, with a time or without.
	pub fn priced(self) -> bool {
		self.refreshed() || self == Recorded::Untimed
	}
}

/// The feed's quotes switched off for lack of observation times, or back on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Switch {
	Off,
	On,
}

/// An observation time this node can believe.
pub fn usable_time(observed_at: Option<u64>, utc: u64) -> bool {
	observed_at.is_some_and(|t| t <= utc.saturating_add(CLOCK_SKEW_SECS))
}

#[derive(Clone, Debug, Default)]
pub struct Quotes {
	by_reserve: BTreeMap<EvmAddress, Quote>,
	/// Reserves fetched but never priced: their id and the fetches in a row that failed.
	unpriced: BTreeMap<EvmAddress, (String, u32)>,
	untimed_rounds: u32,
	off: bool,
}

impl Quotes {
	/// Store what a round brought for `reserve`. Anything but a valid price leaves the stored quote
	/// as it is and degrades it at once. A valid price never replaces a newer observation.
	pub fn record(&mut self, reserve: EvmAddress, id: &str, fetched: Fetched, r: Receipt, w: &Windows) -> Recorded {
		let outcome = match fetched {
			Fetched::Price { usd, observed_at }
				if usd.is_finite() && usd > 0.0 && (observed_at.is_none() || usable_time(observed_at, r.utc)) =>
			{
				return self.store(reserve, id, usd, observed_at, r, w);
			}
			Fetched::Price { .. } => Recorded::Invalid,
			Fetched::Missing => Recorded::Missing,
			Fetched::Failed => Recorded::Failed,
		};
		let failures = match self.by_reserve.get_mut(&reserve) {
			Some(q) => &mut q.failures,
			None => &mut self.unpriced.entry(reserve).or_insert_with(|| (id.into(), 0)).1,
		};
		*failures = failures.saturating_add(1);
		outcome
	}

	fn store(
		&mut self,
		reserve: EvmAddress,
		id: &str,
		usd: f64,
		observed_at: Option<u64>,
		r: Receipt,
		w: &Windows,
	) -> Recorded {
		if let Some(q) = self.by_reserve.get_mut(&reserve).filter(|q| q.id == id) {
			match (q.observed_at, observed_at) {
				(Some(stored), Some(new)) if new <= stored => {
					q.failures = 0;
					return if new == stored { Recorded::Same } else { Recorded::Older };
				}
				// An answer without a time can't be shown newer, so it waits for the timed one to expire.
				(Some(_), None) if q.age_secs(r.at) < w.max_age_secs => {
					q.failures = q.failures.saturating_add(1);
					return Recorded::Untimed;
				}
				_ => {}
			}
		}
		self.unpriced.remove(&reserve);
		self.by_reserve.insert(
			reserve,
			Quote {
				id: id.into(),
				usd,
				received: r.at,
				received_utc: r.utc,
				received_block: r.block,
				observed_at,
				failures: 0,
			},
		);
		Recorded::Stored
	}

	/// Close a round. `priced`: it brought a valid price. `timed`: one came with a usable time.
	pub fn end_round(&mut self, priced: bool, timed: bool) -> Option<Switch> {
		if !priced {
			return None;
		}
		if timed {
			self.untimed_rounds = 0;
			return std::mem::take(&mut self.off).then_some(Switch::On);
		}
		self.untimed_rounds = self.untimed_rounds.saturating_add(1);
		if self.untimed_rounds < UNTIMED_ROUNDS || self.off {
			return None;
		}
		self.off = true;
		Some(Switch::Off)
	}

	/// Keep the quotes `keep` accepts by reserve and id.
	pub fn retain(&mut self, keep: impl Fn(&EvmAddress, &str) -> bool) {
		self.by_reserve.retain(|reserve, q| keep(reserve, &q.id));
		self.unpriced.retain(|reserve, (id, _)| keep(reserve, id));
	}

	pub fn get(&self, reserve: &EvmAddress) -> Option<&Quote> {
		self.by_reserve.get(reserve)
	}

	pub fn unpriced(&self, reserve: &EvmAddress) -> Option<(&str, u32)> {
		self.unpriced
			.get(reserve)
			.map(|(id, failures)| (id.as_str(), *failures))
	}

	pub fn is_off(&self) -> bool {
		self.off
	}

	/// A reserve's quote state at `now`. Every quote is missing while the feed is switched off.
	pub fn state(&self, reserve: &EvmAddress, now: Instant, w: &Windows) -> QuoteState {
		match self.by_reserve.get(reserve) {
			Some(q) if !self.off => q.state(now, w),
			_ => QuoteState::Missing,
		}
	}

	pub fn views(&self, now: Instant, w: &Windows) -> QuoteViews {
		if self.off {
			return QuoteViews::new();
		}
		self.by_reserve
			.iter()
			.filter_map(|(reserve, q)| {
				let state = q.state(now, w);
				matches!(state, QuoteState::Fresh | QuoteState::Degraded).then(|| {
					let view = OutsideQuote {
						usd: q.usd,
						state,
						age_secs: q.age_secs(now),
						observed_at: q.observed_at,
					};
					(*reserve, view)
				})
			})
			.collect()
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use std::time::Duration;

	const DOT: EvmAddress = [5; 20];
	const USDT: EvmAddress = [10; 20];
	const W: Windows = Windows {
		fresh_secs: 720,
		max_age_secs: 1_800,
	};
	const UTC: u64 = 1_797_622_282;

	fn at(t0: Instant, secs: u64) -> Instant {
		t0 + Duration::from_secs(secs)
	}

	/// Received `secs` after `t0`, by both clocks.
	fn receipt(t0: Instant, secs: u64) -> Receipt {
		Receipt {
			at: at(t0, secs),
			utc: UTC + secs,
			block: 100 + secs as u32 / 6,
		}
	}

	fn price(usd: f64, observed_at: Option<u64>) -> Fetched {
		Fetched::Price { usd, observed_at }
	}

	fn one(fetched: Fetched, t0: Instant) -> Quotes {
		let mut q = Quotes::default();
		q.record(DOT, "polkadot", fetched, receipt(t0, 0), &W);
		q
	}

	#[test]
	fn quote_should_be_fresh_when_receipt_and_provider_age_are_under_the_window() {
		let t0 = Instant::now();
		let q = one(price(0.583, Some(UTC - 6)), t0);

		assert_eq!(q.state(&DOT, at(t0, 713), &W), QuoteState::Fresh);
		assert_eq!(q.get(&DOT).map(|q| q.age_secs(at(t0, 713))), Some(719));
	}

	#[test]
	fn quote_should_be_degraded_when_provider_time_is_older_than_the_window() {
		let t0 = Instant::now();
		let q = one(price(0.583, Some(UTC - 720)), t0);

		assert_eq!(q.state(&DOT, t0, &W), QuoteState::Degraded);
	}

	#[test]
	fn quote_should_stay_old_when_a_new_fetch_repeats_the_same_provider_time() {
		let t0 = Instant::now();
		let mut q = one(price(0.583, Some(UTC - 600)), t0);

		let repeated = q.record(DOT, "polkadot", price(0.583, Some(UTC - 600)), receipt(t0, 300), &W);

		assert_eq!(repeated, Recorded::Same);
		assert_eq!(q.state(&DOT, at(t0, 300), &W), QuoteState::Degraded);
	}

	#[test]
	fn quote_should_keep_its_age_when_answer_repeats_the_provider_time() {
		let t0 = Instant::now();
		let mut q = one(price(0.583, Some(UTC - 30)), t0);

		q.record(DOT, "polkadot", price(0.590, Some(UTC - 30)), receipt(t0, 400), &W);

		let kept = q.get(&DOT).expect("stored at t0");
		assert_eq!((kept.usd, kept.received, kept.received_block), (0.583, t0, 100));
		assert_eq!(kept.age_secs(at(t0, 400)), 430);
	}

	#[test]
	fn quote_should_be_degraded_when_provider_time_is_missing() {
		let t0 = Instant::now();
		let q = one(price(0.583, None), t0);

		assert_eq!(q.state(&DOT, t0, &W), QuoteState::Degraded);
	}

	#[test]
	fn quote_should_be_stored_as_degraded_when_provider_time_is_missing() {
		let t0 = Instant::now();
		let mut q = Quotes::default();

		let stored = q.record(DOT, "polkadot", price(0.583, None), receipt(t0, 0), &W);

		assert_eq!(stored, Recorded::Stored);
		assert_eq!(q.get(&DOT).map(|q| (q.usd, q.observed_at)), Some((0.583, None)));
		assert_eq!(q.views(t0, &W).get(&DOT).map(|v| v.state), Some(QuoteState::Degraded));
	}

	#[test]
	fn quote_should_be_rejected_when_provider_time_is_beyond_the_clock_skew() {
		let t0 = Instant::now();
		let mut q = Quotes::default();

		let ahead = q.record(DOT, "polkadot", price(0.583, Some(UTC + 61)), receipt(t0, 0), &W);
		assert_eq!((ahead, q.get(&DOT)), (Recorded::Invalid, None));

		let within = q.record(DOT, "polkadot", price(0.583, Some(UTC + 60)), receipt(t0, 0), &W);
		assert_eq!(within, Recorded::Stored);
		assert_eq!(q.state(&DOT, t0, &W), QuoteState::Fresh);

		q.record(DOT, "polkadot", price(0.590, Some(UTC + 200)), receipt(t0, 10), &W);
		assert_eq!(q.state(&DOT, at(t0, 10), &W), QuoteState::Degraded);
		assert_eq!(q.get(&DOT).map(|q| q.usd), Some(0.583));
	}

	#[test]
	fn quote_should_be_rejected_when_price_is_zero_negative_or_not_finite() {
		let t0 = Instant::now();
		let mut q = Quotes::default();

		for usd in [0.0, -1.0, f64::NAN, f64::INFINITY] {
			assert_eq!(
				q.record(DOT, "polkadot", price(usd, Some(UTC)), receipt(t0, 0), &W),
				Recorded::Invalid
			);
		}
		assert_eq!(q.get(&DOT), None);
	}

	/// One round in which DOT comes without a time and, if given, USDT with one.
	fn untimed_round(q: &mut Quotes, t0: Instant, secs: u64, usdt_timed: bool) -> Option<Switch> {
		let r = receipt(t0, secs);
		q.record(DOT, "polkadot", price(0.583, None), r, &W);
		if usdt_timed {
			q.record(USDT, "tether", price(0.999, Some(r.utc - 5)), r, &W);
		}
		q.end_round(true, usdt_timed)
	}

	#[test]
	fn quotes_should_be_missing_when_three_rounds_bring_no_usable_provider_time() {
		let t0 = Instant::now();
		let mut q = Quotes::default();

		let switches: Vec<_> = (0..3).map(|i| untimed_round(&mut q, t0, i * 600, false)).collect();

		assert_eq!(switches, vec![None, None, Some(Switch::Off)]);
		assert!(q.is_off());
		assert_eq!(q.state(&DOT, at(t0, 1_200), &W), QuoteState::Missing);
		assert_eq!(q.views(at(t0, 1_200), &W), QuoteViews::new());
	}

	#[test]
	fn quotes_should_stay_usable_when_only_some_reserves_lack_provider_time() {
		let t0 = Instant::now();
		let mut q = Quotes::default();

		let switches: Vec<_> = (0..4).map(|i| untimed_round(&mut q, t0, i * 600, true)).collect();

		assert_eq!(switches, vec![None; 4]);
		assert_eq!(q.state(&DOT, at(t0, 1_800), &W), QuoteState::Degraded);
		assert_eq!(q.state(&USDT, at(t0, 1_800), &W), QuoteState::Fresh);
	}

	#[test]
	fn quotes_should_be_usable_again_when_a_round_brings_provider_time_back() {
		let t0 = Instant::now();
		let mut q = Quotes::default();
		for i in 0..3 {
			untimed_round(&mut q, t0, i * 600, false);
		}

		let back = untimed_round(&mut q, t0, 1_800, true);

		assert_eq!(back, Some(Switch::On));
		assert!(!q.is_off());
		assert_eq!(q.state(&USDT, at(t0, 1_800), &W), QuoteState::Fresh);
		assert_eq!(q.state(&DOT, at(t0, 1_800), &W), QuoteState::Degraded);
	}

	#[test]
	fn quotes_should_not_count_a_round_without_any_valid_price_toward_the_switch() {
		let mut q = Quotes::default();

		for _ in 0..5 {
			assert_eq!(q.end_round(false, false), None);
		}

		assert!(!q.is_off());
	}

	#[test]
	fn quote_should_keep_newer_observation_when_answer_brings_an_older_provider_time() {
		let t0 = Instant::now();
		let mut q = one(price(0.583, Some(UTC - 10)), t0);

		let older = q.record(DOT, "polkadot", price(0.700, Some(UTC - 100)), receipt(t0, 60), &W);

		assert_eq!(older, Recorded::Older);
		assert_eq!(
			q.get(&DOT).map(|q| (q.usd, q.observed_at, q.received)),
			Some((0.583, Some(UTC - 10), t0))
		);
		assert_eq!(q.state(&DOT, at(t0, 60), &W), QuoteState::Fresh);
	}

	#[test]
	fn quote_should_be_degraded_at_once_when_a_fetch_fails_inside_the_fresh_window() {
		let t0 = Instant::now();
		for (miss, recorded) in [
			(Fetched::Failed, Recorded::Failed),
			(Fetched::Missing, Recorded::Missing),
		] {
			let mut q = one(price(0.583, Some(UTC - 6)), t0);

			assert_eq!(q.record(DOT, "polkadot", miss, receipt(t0, 10), &W), recorded);
			assert_eq!(q.state(&DOT, at(t0, 10), &W), QuoteState::Degraded);
			assert_eq!(q.get(&DOT).map(|q| (q.usd, q.failures)), Some((0.583, 1)));
		}
	}

	#[test]
	fn quote_should_change_state_exactly_at_the_fresh_and_expiry_limits() {
		let t0 = Instant::now();
		let q = one(price(0.583, Some(UTC)), t0);

		let states: Vec<_> = [719, 720, 1_799, 1_800]
			.into_iter()
			.map(|s| q.state(&DOT, at(t0, s), &W))
			.collect();

		assert_eq!(
			states,
			vec![
				QuoteState::Fresh,
				QuoteState::Degraded,
				QuoteState::Degraded,
				QuoteState::Expired
			]
		);
	}

	#[test]
	fn quote_should_expire_when_max_age_passes_without_blocks_or_requests() {
		let t0 = Instant::now();
		let q = one(price(0.583, Some(UTC - 100)), t0);

		assert_eq!(q.state(&DOT, at(t0, 1_700), &W), QuoteState::Expired);
		assert_eq!(q.views(at(t0, 1_700), &W), QuoteViews::new());
		assert_eq!(q.state(&USDT, t0, &W), QuoteState::Missing);
	}

	#[test]
	fn quote_should_be_fresh_again_when_a_valid_newer_observation_arrives() {
		let t0 = Instant::now();
		let mut q = one(price(0.583, Some(UTC - 700)), t0);
		assert_eq!(q.state(&DOT, at(t0, 30), &W), QuoteState::Degraded);

		let newer = q.record(DOT, "polkadot", price(0.590, Some(UTC + 25)), receipt(t0, 30), &W);

		assert_eq!(newer, Recorded::Stored);
		assert_eq!(q.state(&DOT, at(t0, 30), &W), QuoteState::Fresh);
		assert_eq!(
			q.views(at(t0, 30), &W).get(&DOT),
			Some(&OutsideQuote {
				usd: 0.590,
				state: QuoteState::Fresh,
				age_secs: 5,
				observed_at: Some(UTC + 25),
			})
		);
	}

	#[test]
	fn retain_should_drop_quote_when_its_id_is_no_longer_mapped() {
		let t0 = Instant::now();
		let mut q = one(price(0.583, Some(UTC)), t0);
		q.record(USDT, "tether", price(0.999, Some(UTC)), receipt(t0, 0), &W);

		q.retain(|reserve, id| *reserve == USDT && id == "tether");

		assert_eq!(q.get(&DOT), None);
		assert_eq!(q.get(&USDT).map(|q| q.usd), Some(0.999));
	}

	#[test]
	fn quote_should_keep_timed_observation_degraded_when_answer_has_no_provider_time() {
		let t0 = Instant::now();
		let mut q = one(price(0.583, Some(UTC - 10)), t0);

		let untimed = q.record(DOT, "polkadot", price(0.700, None), receipt(t0, 60), &W);

		assert_eq!(untimed, Recorded::Untimed);
		assert_eq!(
			q.get(&DOT).map(|q| (q.usd, q.observed_at, q.received, q.failures)),
			Some((0.583, Some(UTC - 10), t0, 1))
		);
		assert_eq!(q.state(&DOT, at(t0, 60), &W), QuoteState::Degraded);
	}

	#[test]
	fn quote_should_take_answer_without_provider_time_when_timed_quote_has_expired() {
		let t0 = Instant::now();
		let mut q = one(price(0.583, Some(UTC - 10)), t0);

		let stored = q.record(DOT, "polkadot", price(0.700, None), receipt(t0, 1_790), &W);

		assert_eq!(stored, Recorded::Stored);
		assert_eq!(q.get(&DOT).map(|q| (q.usd, q.observed_at)), Some((0.700, None)));
		assert_eq!(q.state(&DOT, at(t0, 1_790), &W), QuoteState::Degraded);
	}

	#[test]
	fn unpriced_should_count_failures_when_mapped_reserve_has_no_quote_yet() {
		let t0 = Instant::now();
		let mut q = Quotes::default();

		q.record(DOT, "polkadot", Fetched::Failed, receipt(t0, 0), &W);
		q.record(DOT, "polkadot", Fetched::Missing, receipt(t0, 600), &W);
		q.record(DOT, "polkadot", price(0.0, Some(UTC)), receipt(t0, 1_200), &W);

		assert_eq!(q.unpriced(&DOT), Some(("polkadot", 3)));
		assert_eq!(q.state(&DOT, at(t0, 1_200), &W), QuoteState::Missing);
	}

	#[test]
	fn unpriced_should_be_cleared_when_reserve_gets_its_first_price() {
		let t0 = Instant::now();
		let mut q = Quotes::default();
		q.record(DOT, "polkadot", Fetched::Failed, receipt(t0, 0), &W);

		q.record(DOT, "polkadot", price(0.583, Some(UTC)), receipt(t0, 60), &W);

		assert_eq!(q.unpriced(&DOT), None);
		assert_eq!(q.get(&DOT).map(|q| q.failures), Some(0));
	}

	#[test]
	fn retain_should_drop_unpriced_entry_when_its_id_is_no_longer_mapped() {
		let t0 = Instant::now();
		let mut q = Quotes::default();
		q.record(DOT, "polkadot", Fetched::Failed, receipt(t0, 0), &W);

		q.retain(|_, id| id == "polkadot-new");

		assert_eq!(q.unpriced(&DOT), None);
	}
}
