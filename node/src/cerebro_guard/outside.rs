//! Prices from outside the chain for the lending rules: the feed interface, the map from reserves
//! to a feed's ids, and the background task that fetches them. Judging never waits for the task;
//! the rules read whatever quote it stored last.

pub mod coingecko;

use super::{lock, Shared, LOG_TARGET};
use cerebro_core::lending::{spread, Action, History, QuoteState};
use cerebro_core::EvmAddress;
use cerebro_hydration::origin::Origin;
use cerebro_hydration::quotes::{usable_time, Fetched, Quotes, Receipt, Recorded, Switch, Windows, UNTIMED_ROUNDS};
use futures::FutureExt;
use hyperv14 as hyper;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// One price as a provider reported it, already in USD per whole token.
pub struct Observation {
	/// The provider's own id for the asset, as written in the map file.
	pub id: String,
	pub usd: f64,
	/// When the provider says it observed the price, in UNIX seconds.
	pub observed_at: Option<u64>,
}

pub struct Request {
	pub url: String,
	pub headers: Vec<(&'static str, String)>,
}

/// Everything that differs between providers. A feed does no I/O and keeps no state.
pub trait Feed: Send + Sync {
	fn name(&self) -> &'static str;
	/// Shortest gap between refetches this provider's plan allows, in seconds.
	fn refetch_gap_secs(&self) -> u64;
	/// The requests that fetch these ids: as few as the provider allows.
	fn requests(&self, ids: &[&str]) -> Vec<Request>;
	/// The observations in one response body. Entries it cannot use are left out.
	fn parse(&self, body: &[u8]) -> Result<Vec<Observation>, String>;
	/// The request that finds a token by where it is bridged from. `None` when this provider can't
	/// look it up by that.
	fn lookup(&self, _origin: &Origin) -> Option<Request> {
		None
	}
	/// The asset a lookup found, with its price now.
	fn parse_lookup(&self, _body: &[u8]) -> Result<Observation, String> {
		Err(format!("{} has no lookup", self.name()))
	}
}

type Build = fn() -> Box<dyn Feed>;

/// The feeds `--cerebro-guard-outside-feed` can name.
const FEEDS: [(&str, Build); 1] = [("coingecko", || Box::new(coingecko::CoinGecko::from_env()))];

pub fn known(name: &str) -> bool {
	FEEDS.iter().any(|(n, _)| *n == name)
}

pub fn feed(name: &str) -> Option<Box<dyn Feed>> {
	FEEDS.iter().find(|(n, _)| *n == name).map(|(_, build)| build())
}

/// Reserve → the active feed's id for it.
pub type Map = BTreeMap<EvmAddress, String>;

/// Hydration mainnet's reserves, one section per feed.
const EMBEDDED: &str = include_str!("outside/map.json");

/// The embedded map applies only on the chain with this genesis.
pub const MAINNET_GENESIS: [u8; 32] =
	hex_literal::hex!("afdc188f45c71dacbaa0b62e16a91f726c7b8699a9748cdf715459de6b7f366d");

/// The active feed's section of a map file. A file without that section maps nothing.
pub fn parse_map(json: &str, feed: &str) -> Result<Map, String> {
	let sections: BTreeMap<String, BTreeMap<String, String>> = serde_json::from_str(json).map_err(|e| e.to_string())?;
	let Some(section) = sections.get(feed) else {
		return Ok(Map::new());
	};
	section
		.iter()
		.map(|(reserve, id)| {
			let bytes = hex::decode(reserve.trim_start_matches("0x")).map_err(|e| format!("{reserve}: {e}"))?;
			let address: EvmAddress = bytes
				.try_into()
				.map_err(|_| format!("{reserve}: not a 20-byte address"))?;
			if id.is_empty() {
				return Err(format!("{reserve}: empty id"));
			}
			Ok((address, id.clone()))
		})
		.collect()
}

pub fn read_map(path: &Path, feed: &str) -> Result<Map, String> {
	std::fs::read_to_string(path)
		.map_err(|e| e.to_string())
		.and_then(|json| parse_map(&json, feed))
		.map_err(|e| format!("{}: {e}", path.display()))
}

#[derive(Clone, Debug, PartialEq)]
pub struct OutsideConfig {
	pub feed: String,
	/// Replaces the embedded map; reread before each round.
	pub map: Option<PathBuf>,
	pub interval: Duration,
	/// Shortest gap between refetches; the feed's own when unset.
	pub refetch: Option<Duration>,
	/// Look up ids for reserves the map lacks.
	pub automap: bool,
}

impl Default for OutsideConfig {
	fn default() -> Self {
		Self {
			feed: "coingecko".into(),
			map: None,
			interval: Duration::from_secs(600),
			refetch: None,
			automap: true,
		}
	}
}

/// The background task's state between rounds.
pub struct Fetcher {
	feed: Box<dyn Feed>,
	file: Option<PathBuf>,
	map: Map,
	interval: Duration,
	gap: Duration,
	/// Mapped reserves whose quote had expired at the last round.
	expired: usize,
	automap: bool,
	/// Reserves the map lacks → when a lookup last came to nothing.
	tried: BTreeMap<EvmAddress, Instant>,
}

/// A reserve the map lacks is looked up again this long after a lookup came to nothing.
const LOOKUP_RETRY: Duration = Duration::from_secs(3_600);
/// A looked-up id is taken only when its price is within this ratio of the oracle's.
const LOOKUP_AGREE: f64 = 1.1;

/// What a lookup of a reserve the map lacks came to.
#[derive(Debug, PartialEq)]
pub enum Found {
	Taken {
		id: String,
		usd: f64,
		oracle: f64,
	},
	/// The feed's price is too far from the oracle's to trust the id.
	Far {
		id: String,
		usd: f64,
		oracle: f64,
	},
	/// The feed can't look up a token from where this one comes from.
	Unsupported,
	Failed(String),
}

/// The task, or `None` when it has nothing to do: the rule is off, or no map applies to this chain.
pub fn fetcher(ceiling: Action, cfg: &OutsideConfig, mainnet: bool) -> Result<Option<Fetcher>, String> {
	if ceiling == Action::Off {
		return Ok(None);
	}
	let feed = feed(&cfg.feed).ok_or_else(|| format!("unknown outside feed {}", cfg.feed))?;
	let map = match &cfg.map {
		Some(path) => read_map(path, feed.name())?,
		None if mainnet => parse_map(EMBEDDED, feed.name())?,
		None => return Ok(None),
	};
	let gap = cfg.refetch.unwrap_or(Duration::from_secs(feed.refetch_gap_secs()));
	Ok(Some(Fetcher {
		feed,
		file: cfg.map.clone(),
		map,
		interval: cfg.interval,
		gap,
		expired: 0,
		automap: cfg.automap,
		tried: BTreeMap::new(),
	}))
}

/// The requests of one round: one batch for every mapped id, none when nothing is mapped.
pub fn plan(feed: &dyn Feed, map: &Map) -> Vec<Request> {
	let ids: Vec<&str> = map
		.values()
		.map(String::as_str)
		.collect::<BTreeSet<_>>()
		.into_iter()
		.collect();
	if ids.is_empty() {
		return Vec::new();
	}
	feed.requests(&ids)
}

#[derive(Debug, PartialEq)]
pub enum FetchError {
	Status(u16),
	TooLarge,
	Timeout,
	Transport(String),
}

impl std::fmt::Display for FetchError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			FetchError::Status(code) => write!(f, "HTTP {code}"),
			FetchError::TooLarge => write!(f, "answer over {BODY_CAP} bytes"),
			FetchError::Timeout => write!(f, "no answer within {} s", REQUEST_TIMEOUT.as_secs()),
			FetchError::Transport(e) => write!(f, "{e}"),
		}
	}
}

/// What one round did.
#[derive(Debug, Default, PartialEq)]
pub struct Round {
	pub requests: usize,
	pub stored: usize,
	/// Answers that repeated or predated the stored observation.
	pub kept: usize,
	/// Answers without a provider time that left a timed quote in place.
	pub untimed: usize,
	pub missing: usize,
	pub invalid: usize,
	pub failed: usize,
	/// The first failure, as an HTTP status or an error that carries no key.
	pub error: Option<String>,
	/// Every mapped reserve got a usable answer.
	pub refreshed_all: bool,
	/// Some reserve got a valid price.
	pub priced: bool,
	pub switch: Option<Switch>,
}

/// A round's answers as the feed read them, one per request.
pub struct Answers {
	requests: usize,
	seen: BTreeMap<String, Observation>,
	/// The first failure, as an HTTP status or an error that carries no key.
	error: Option<String>,
}

pub fn parse_answers(feed: &dyn Feed, answers: &[Result<Vec<u8>, FetchError>]) -> Answers {
	let mut parsed = Answers {
		requests: answers.len(),
		seen: BTreeMap::new(),
		error: None,
	};
	for answer in answers {
		match answer
			.as_ref()
			.map_err(|e| e.to_string())
			.and_then(|body| feed.parse(body))
		{
			Ok(observations) => parsed.seen.extend(observations.into_iter().map(|o| (o.id.clone(), o))),
			Err(e) => {
				parsed.error.get_or_insert(e);
			}
		}
	}
	parsed
}

/// Store a round's parsed answers.
pub fn apply(map: &Map, answers: &Answers, quotes: &mut Quotes, r: Receipt, w: &Windows) -> Round {
	let mut round = Round {
		requests: answers.requests,
		error: answers.error.clone(),
		..Default::default()
	};
	let seen = &answers.seen;
	let (mut timed, mut all) = (false, !map.is_empty());
	for (reserve, id) in map {
		let fetched = match seen.get(id) {
			Some(o) => Fetched::Price {
				usd: o.usd,
				observed_at: o.observed_at,
			},
			// Batches can't be told apart here: after any failure, an id not seen counts as failed.
			None if round.error.is_some() => Fetched::Failed,
			None => Fetched::Missing,
		};
		let recorded = quotes.record(*reserve, id, fetched, r, w);
		if recorded.priced() {
			round.priced = true;
			timed |= seen.get(id).is_some_and(|o| usable_time(o.observed_at, r.utc));
		}
		all &= recorded.refreshed();
		match recorded {
			Recorded::Stored => round.stored += 1,
			Recorded::Older | Recorded::Same => round.kept += 1,
			Recorded::Untimed => round.untimed += 1,
			Recorded::Missing => round.missing += 1,
			Recorded::Invalid => round.invalid += 1,
			Recorded::Failed => round.failed += 1,
		}
	}
	round.refreshed_all = all;
	round.switch = quotes.end_round(round.priced, timed);
	round
}

fn hex(bytes: &[u8]) -> String {
	format!("0x{}", ::hex::encode(bytes))
}

/// A mapped reserve as the watch had it after a round, copied out under its lock.
#[derive(Clone, Copy, Debug)]
pub struct Sample {
	oracle: Option<(u32, f64)>,
	outside: Option<f64>,
	observed_at: Option<u64>,
	state: QuoteState,
}

/// One sample per mapped reserve, in map order.
pub fn samples(map: &Map, history: &History, quotes: &Quotes, r: Receipt, w: &Windows) -> Vec<Sample> {
	map.keys()
		.map(|reserve| {
			let quote = quotes.get(reserve);
			Sample {
				oracle: history.last_sample(reserve),
				outside: quote.map(|q| q.usd),
				observed_at: quote.and_then(|q| q.observed_at),
				state: quotes.state(reserve, r.at, w),
			}
		})
		.collect()
}

/// One record per mapped reserve: the oracle's latest sample in memory against the stored quote.
pub fn comparisons(map: &Map, samples: &[Sample], r: Receipt) -> Vec<serde_json::Value> {
	map.iter()
		.zip(samples)
		.map(|((reserve, id), s)| {
			serde_json::json!({
				"record": "comparison",
				"block": r.block,
				"reserve": hex(reserve),
				"id": id,
				"oracle": s.oracle.map(|(_, p)| p),
				"oracleBlock": s.oracle.map(|(b, _)| b),
				"outside": s.outside,
				"ratio": s.oracle.zip(s.outside).map(|((_, o), x)| o / x),
				"providerAgeSecs": s.observed_at.map(|t| r.utc.saturating_sub(t)),
				"quoteState": s.state.as_str(),
			})
		})
		.collect()
}

/// What happens to a transaction's request for fresh prices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
	Run,
	/// A refetch ran within the gap.
	Refused,
	/// A round is running; it serves the request.
	Merged,
}

/// When rounds run: on a timer, and in between when a delayed transaction asks.
#[derive(Debug)]
pub struct Schedule {
	interval: Duration,
	gap: Duration,
	next_due: Instant,
	last_extra: Option<Instant>,
	running: bool,
}

impl Schedule {
	/// The first round is due at once.
	pub fn new(now: Instant, interval: Duration, gap: Duration) -> Self {
		Self {
			interval,
			gap,
			next_due: now,
			last_extra: None,
			running: false,
		}
	}

	pub fn next_due(&self) -> Instant {
		self.next_due
	}

	/// An attempt counts against the gap whether it succeeds or not.
	pub fn ask(&mut self, now: Instant) -> Ask {
		if self.running {
			return Ask::Merged;
		}
		if self.last_extra.is_some_and(|last| now < last + self.gap) {
			return Ask::Refused;
		}
		self.last_extra = Some(now);
		Ask::Run
	}

	pub fn begin(&mut self) {
		self.running = true;
	}

	/// A refetch restarts the timer only when it refreshed every reserve: otherwise the scheduled
	/// round keeps its time and tries the rest.
	pub fn end(&mut self, now: Instant, extra: bool, refreshed_all: bool) {
		self.running = false;
		if !extra || refreshed_all {
			self.next_due = now + self.interval;
		}
	}
}

type Client = hyper::Client<hyper_rustls::HttpsConnector<hyper::client::HttpConnector>, hyper::Body>;

/// Longest wait for one answer, body included.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(4);
/// Largest answer read: a price batch is a few kilobytes, a lookup about a hundred.
const BODY_CAP: usize = 1 << 20;

fn client() -> Client {
	let https = hyper_rustls::HttpsConnectorBuilder::new()
		.with_webpki_roots()
		.https_only()
		.enable_http1()
		.build();
	hyper::Client::builder().build(https)
}

fn http_request(req: &Request) -> Result<hyper::Request<hyper::Body>, FetchError> {
	// CoinGecko answers 403 to a request without a User-Agent.
	let mut builder = hyper::Request::get(req.url.as_str()).header(
		hyper::header::USER_AGENT,
		concat!("hydradx/", env!("CARGO_PKG_VERSION")),
	);
	for (name, value) in &req.headers {
		builder = builder.header(*name, value.as_str());
	}
	builder
		.body(hyper::Body::empty())
		.map_err(|e| FetchError::Transport(e.to_string()))
}

async fn get(client: &Client, req: &Request) -> Result<Vec<u8>, FetchError> {
	let request = http_request(req)?;
	let answer = async {
		let response = client
			.request(request)
			.await
			.map_err(|e| FetchError::Transport(e.to_string()))?;
		read_body(response, BODY_CAP).await
	};
	tokio::time::timeout(REQUEST_TIMEOUT, answer)
		.await
		.map_err(|_| FetchError::Timeout)?
}

async fn read_body(response: hyper::Response<hyper::Body>, cap: usize) -> Result<Vec<u8>, FetchError> {
	use hyper::body::HttpBody;

	if !response.status().is_success() {
		return Err(FetchError::Status(response.status().as_u16()));
	}
	let mut body = response.into_body();
	let mut out = Vec::new();
	while let Some(chunk) = body.data().await {
		let chunk = chunk.map_err(|e| FetchError::Transport(e.to_string()))?;
		if out.len().saturating_add(chunk.len()) > cap {
			return Err(FetchError::TooLarge);
		}
		out.extend_from_slice(&chunk);
	}
	Ok(out)
}

fn unix_now() -> u64 {
	SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

impl Fetcher {
	/// Take a reread map, or keep the last good one. Quotes of changed or removed entries go.
	/// Ids found for reserves the new map names give way to it.
	fn remap(&mut self, read: Result<Map, String>, auto: &mut Map, quotes: &mut Quotes) {
		match read {
			Ok(map) if map != self.map => {
				auto.retain(|reserve, _| !map.contains_key(reserve));
				quotes.retain(|reserve, id| map.get(reserve).or(auto.get(reserve)).is_some_and(|m| m == id));
				log::info!(target: LOG_TARGET, "outside prices: map reloaded, {} reserves", map.len());
				if map.is_empty() {
					log::warn!(target: LOG_TARGET, "outside prices: no reserve is mapped");
				}
				self.map = map;
			}
			Ok(_) => {}
			Err(e) => log::warn!(target: LOG_TARGET, "outside prices: {e}; keeping the last good map"),
		}
	}

	/// Fetch on the timer and whenever a delayed transaction asks, one round at a time.
	pub async fn run(mut self, shared: Arc<Shared>) {
		let client = client();
		let mut schedule = Schedule::new(Instant::now(), self.interval, self.gap);
		log::info!(
			target: LOG_TARGET,
			"outside prices from {}: {} reserves mapped, {}, a round every {} s, refetches at most every {} s",
			self.feed.name(),
			self.map.len(),
			if self.automap { "others looked up" } else { "no others" },
			self.interval.as_secs(),
			self.gap.as_secs(),
		);
		if self.map.is_empty() {
			log::warn!(target: LOG_TARGET, "outside prices: no reserve is mapped");
		}
		loop {
			let wait = schedule.next_due().saturating_duration_since(Instant::now());
			let extra = tokio::select! {
				_ = tokio::time::sleep(wait) => false,
				_ = shared.refetch.notified() => true,
			};
			if extra {
				match schedule.ask(Instant::now()) {
					Ask::Run => shared.bump("outside:refetch:run".into()),
					Ask::Refused | Ask::Merged => {
						shared.bump("outside:refetch:refused".into());
						continue;
					}
				}
			}
			schedule.begin();
			let round = self.round(&shared, &client, extra).await;
			if shared.refetch.notified().now_or_never().is_some() && schedule.ask(Instant::now()) == Ask::Merged {
				shared.bump("outside:refetch:merged".into());
			}
			if extra && round.error.is_some() {
				shared.bump("outside:refetch:failed".into());
			}
			schedule.end(Instant::now(), extra, round.refreshed_all);
		}
	}

	async fn round(&mut self, shared: &Shared, client: &Client, extra: bool) -> Round {
		if let Some(read) = self.file.as_deref().map(|path| read_map(path, self.feed.name())) {
			let mut auto = lock(&shared.outside_auto).clone();
			self.remap(read, &mut auto, &mut lock(&shared.watch).quotes);
			*lock(&shared.outside_auto) = auto;
		}
		// A refetch serves a delayed transaction: lookups wait for the timer.
		if !extra {
			self.lookups(shared, client).await;
		}
		let map = self.effective(shared);
		let requests = plan(&*self.feed, &map);
		let mut answers = Vec::with_capacity(requests.len());
		for request in &requests {
			answers.push(get(client, request).await);
		}
		self.finish(shared, &map, &answers, extra)
	}

	/// The map a round prices by: the map's own ids and those found for reserves it lacks.
	fn effective(&self, shared: &Shared) -> Map {
		let mut map = lock(&shared.outside_auto).clone();
		map.extend(self.map.iter().map(|(reserve, id)| (*reserve, id.clone())));
		map
	}

	/// Reserves from other chains that neither map names and the oracle has priced, skipping those
	/// whose last lookup came to nothing within [`LOOKUP_RETRY`].
	fn due(&self, shared: &Shared, now: Instant) -> Vec<(EvmAddress, Origin)> {
		let Some(caches) = shared.caches.get().filter(|_| self.automap) else {
			return Vec::new();
		};
		let auto = lock(&shared.outside_auto).clone();
		let unmapped: Vec<(EvmAddress, Origin)> = caches
			.origins
			.iter()
			.filter(|(reserve, _)| !self.map.contains_key(*reserve) && !auto.contains_key(*reserve))
			.filter(|(reserve, _)| self.tried.get(*reserve).is_none_or(|t| now >= *t + LOOKUP_RETRY))
			.map(|(reserve, origin)| (*reserve, *origin))
			.collect();
		let watch = lock(&shared.watch);
		unmapped
			.into_iter()
			.filter(|(reserve, _)| watch.history.last_sample(reserve).is_some())
			.collect()
	}

	/// Take a lookup's id when its price agrees with the oracle's; otherwise try again after
	/// [`LOOKUP_RETRY`]. `answer` is `None` when the feed can't look the reserve up.
	fn settle(
		&mut self,
		shared: &Shared,
		reserve: EvmAddress,
		origin: Origin,
		answer: Option<Result<Observation, String>>,
		now: Instant,
	) -> Found {
		let oracle = lock(&shared.watch).history.last_sample(&reserve).map(|(_, p)| p);
		let found = match (answer, oracle) {
			(None, _) => Found::Unsupported,
			(Some(Err(e)), _) => Found::Failed(e),
			(Some(Ok(_)), None) => Found::Failed("the oracle has no price for it".into()),
			(Some(Ok(o)), Some(oracle)) if spread(o.usd, oracle) < LOOKUP_AGREE => Found::Taken {
				id: o.id,
				usd: o.usd,
				oracle,
			},
			(Some(Ok(o)), Some(oracle)) => Found::Far {
				id: o.id,
				usd: o.usd,
				oracle,
			},
		};
		match &found {
			Found::Taken { id, .. } => {
				lock(&shared.outside_auto).insert(reserve, id.clone());
			}
			_ => {
				self.tried.insert(reserve, now);
			}
		}
		self.report_lookup(shared, reserve, origin, &found);
		found
	}

	fn report_lookup(&self, shared: &Shared, reserve: EvmAddress, origin: Origin, found: &Found) {
		let (feed, at) = (self.feed.name(), hex(&reserve));
		let mut record = serde_json::json!({
			"record": "lookup",
			"block": shared.best.load(Ordering::Relaxed),
			"reserve": at,
			"origin": origin.to_string(),
		});
		match found {
			Found::Taken { id, usd, oracle } => {
				log::info!(
					target: LOG_TARGET,
					"outside prices: reserve {at} from {origin} priced by {feed} as {id}: {usd} against the oracle's {oracle}"
				);
				record["result"] = "taken".into();
				record["id"] = id.as_str().into();
				record["outside"] = (*usd).into();
				record["oracle"] = (*oracle).into();
			}
			Found::Far { id, usd, oracle } => {
				log::warn!(
					target: LOG_TARGET,
					"outside prices: reserve {at} from {origin} not priced: {feed} lists it as {id} at {usd}, \
					 {:.3} times the oracle's {oracle}; looking again in an hour",
					spread(*usd, *oracle)
				);
				record["result"] = "far".into();
				record["id"] = id.as_str().into();
				record["outside"] = (*usd).into();
				record["oracle"] = (*oracle).into();
			}
			Found::Unsupported => {
				log::warn!(
					target: LOG_TARGET,
					"outside prices: reserve {at} from {origin} has no id, and {feed} can't look it up from there; \
					 map it by hand"
				);
				record["result"] = "unsupported".into();
			}
			Found::Failed(e) => {
				log::warn!(
					target: LOG_TARGET,
					"outside prices: reserve {at} from {origin} not priced: lookup failed: {e}; looking again in an hour"
				);
				record["result"] = "failed".into();
				record["error"] = e.as_str().into();
			}
		}
		shared.outside_record(&record);
	}

	async fn lookups(&mut self, shared: &Shared, client: &Client) {
		for (reserve, origin) in self.due(shared, Instant::now()) {
			let answer = match self.feed.lookup(&origin) {
				Some(request) => Some(
					get(client, &request)
						.await
						.map_err(|e| e.to_string())
						.and_then(|body| self.feed.parse_lookup(&body)),
				),
				None => None,
			};
			self.settle(shared, reserve, origin, answer, Instant::now());
		}
	}

	/// Store a round's answers and report it. Of this, only the store and a copy for the report hold
	/// the watch, which every judgement locks.
	fn finish(&mut self, shared: &Shared, map: &Map, answers: &[Result<Vec<u8>, FetchError>], extra: bool) -> Round {
		let receipt = Receipt {
			at: Instant::now(),
			utc: unix_now(),
			block: shared.best.load(Ordering::Relaxed),
		};
		let windows = shared.config.lending.screen.windows;
		let answers = parse_answers(&*self.feed, answers);
		let (round, snapshot) = {
			let mut watch = lock(&shared.watch);
			let round = apply(map, &answers, &mut watch.quotes, receipt, &windows);
			(round, samples(map, &watch.history, &watch.quotes, receipt, &windows))
		};
		let expired = snapshot.iter().filter(|s| s.state == QuoteState::Expired).count();
		self.report(shared, &round, extra, receipt, expired);
		if round.priced {
			for c in comparisons(map, &snapshot, receipt) {
				shared.outside_record(&c);
			}
		}
		round
	}

	fn report(&mut self, shared: &Shared, round: &Round, extra: bool, receipt: Receipt, expired: usize) {
		let kind = if extra { "refetch" } else { "timer" };
		shared.bump(format!("outside:round:{kind}"));
		if let Some(e) = &round.error {
			log::warn!(target: LOG_TARGET, "outside prices: {kind} round failed: {e}");
		}
		match round.switch {
			Some(Switch::Off) => log::warn!(
				target: LOG_TARGET,
				"outside prices: {} gave no observation time in {UNTIMED_ROUNDS} rounds in a row; its prices \
				 are ignored until a round brings times again",
				self.feed.name(),
			),
			Some(Switch::On) => log::info!(target: LOG_TARGET, "outside prices: observation times are back"),
			None => {}
		}
		if expired > 0 && self.expired == 0 {
			log::warn!(
				target: LOG_TARGET,
				"outside prices: {expired} quotes expired; the lending rules go without them until fetches succeed"
			);
		} else if expired == 0 && self.expired > 0 {
			log::info!(target: LOG_TARGET, "outside prices: no quote is expired any more");
		}
		self.expired = expired;
		let counters: BTreeMap<String, u64> = lock(&shared.stats)
			.counters
			.iter()
			.filter(|(k, _)| k.starts_with("outside:refetch:"))
			.map(|(k, v)| (k.trim_start_matches("outside:refetch:").to_string(), *v))
			.collect();
		shared.outside_record(&serde_json::json!({
			"record": "round",
			"kind": kind,
			"block": receipt.block,
			"requests": round.requests,
			"stored": round.stored,
			"kept": round.kept,
			"untimed": round.untimed,
			"missing": round.missing,
			"invalid": round.invalid,
			"failed": round.failed,
			"error": round.error,
			"refetches": counters,
		}));
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	const DOT: EvmAddress = [5; 20];
	const USDT: EvmAddress = [10; 20];
	const USDT_WH: EvmAddress = [23; 20];
	const UTC: u64 = 1_797_622_282;
	const W: Windows = Windows {
		fresh_secs: 720,
		max_age_secs: 1_800,
	};

	/// Another provider's format: `id;price;unix` lines, its key as a query-free header.
	struct Lines;

	impl Feed for Lines {
		fn name(&self) -> &'static str {
			"lines"
		}
		fn refetch_gap_secs(&self) -> u64 {
			30
		}
		fn requests(&self, ids: &[&str]) -> Vec<Request> {
			vec![Request {
				url: format!("https://prices.invalid/q?symbols={}", ids.join("+")),
				headers: vec![],
			}]
		}
		fn parse(&self, body: &[u8]) -> Result<Vec<Observation>, String> {
			let text = std::str::from_utf8(body).map_err(|e| e.to_string())?;
			text.lines()
				.map(|line| {
					let mut parts = line.split(';');
					let (Some(id), Some(usd), time) = (parts.next(), parts.next(), parts.next()) else {
						return Err(format!("bad line {line}"));
					};
					Ok(Observation {
						id: id.into(),
						usd: usd.parse().map_err(|_| format!("bad price {usd}"))?,
						observed_at: time.and_then(|t| t.parse().ok()),
					})
				})
				.collect()
		}
	}

	fn receipt(t0: Instant, secs: u64) -> Receipt {
		Receipt {
			at: t0 + Duration::from_secs(secs),
			utc: UTC + secs,
			block: 200,
		}
	}

	fn map(entries: &[(EvmAddress, &str)]) -> Map {
		entries.iter().map(|(r, id)| (*r, id.to_string())).collect()
	}

	fn coingecko() -> coingecko::CoinGecko {
		coingecko::CoinGecko::new(None, None)
	}

	fn body(s: &str) -> Result<Vec<u8>, FetchError> {
		Ok(s.as_bytes().to_vec())
	}

	/// One round's answers, parsed and stored.
	fn round_of(
		feed: &dyn Feed,
		m: &Map,
		answers: &[Result<Vec<u8>, FetchError>],
		quotes: &mut Quotes,
		r: Receipt,
	) -> Round {
		apply(m, &parse_answers(feed, answers), quotes, r, &W)
	}

	fn counts(r: &Round) -> [usize; 6] {
		[r.requests, r.stored, r.kept, r.missing, r.invalid, r.failed]
	}

	#[test]
	fn http_request_should_carry_a_user_agent_when_feed_sets_no_header() {
		let request = http_request(&Request {
			url: "https://example.org/prices".into(),
			headers: vec![],
		})
		.unwrap();

		assert_eq!(
			request.headers().get(hyper::header::USER_AGENT).unwrap(),
			concat!("hydradx/", env!("CARGO_PKG_VERSION"))
		);
	}

	#[test]
	fn feed_should_be_picked_by_name_when_flag_is_set() {
		assert_eq!(feed("coingecko").map(|f| f.name()), Some("coingecko"));
		assert!(feed("nope").is_none());
		assert!(known("coingecko") && !known("nope"));
	}

	#[test]
	fn map_should_use_only_the_active_feeds_section() {
		let json = r#"{
			"coingecko": {"0x0505050505050505050505050505050505050505": "polkadot"},
			"lines": {"0x0A0A0A0A0A0A0A0A0A0A0A0A0A0A0A0A0A0A0A0A": "USDT"}
		}"#;

		assert_eq!(parse_map(json, "lines"), Ok(map(&[(USDT, "USDT")])));
		assert_eq!(parse_map(json, "coingecko"), Ok(map(&[(DOT, "polkadot")])));
		assert_eq!(parse_map(json, "other"), Ok(Map::new()));
	}

	#[test]
	fn map_should_be_rejected_when_an_entry_is_not_a_reserve_address() {
		for json in [
			r#"{"coingecko": {"0x0505": "polkadot"}}"#,
			r#"{"coingecko": {"polkadot": "0x0505050505050505050505050505050505050505"}}"#,
			r#"{"coingecko": {"0x0505050505050505050505050505050505050505": ""}}"#,
			r#"["coingecko"]"#,
		] {
			assert!(parse_map(json, "coingecko").is_err(), "{json}");
		}
	}

	#[test]
	fn embedded_map_should_map_exact_instruments_of_mainnet_reserves() {
		let m = parse_map(EMBEDDED, "coingecko").unwrap();
		let reserve = |asset: u32| {
			let mut r = [0u8; 20];
			r[15] = 1;
			r[16..].copy_from_slice(&asset.to_be_bytes());
			r
		};

		assert_eq!(m.len(), 20);
		assert_eq!(m.get(&reserve(5)).map(String::as_str), Some("polkadot"));
		assert_eq!(m.get(&reserve(19)).map(String::as_str), Some("wrapped-bitcoin"));
		assert_eq!(
			m.get(&reserve(1_001_356)).map(String::as_str),
			Some("spdr-s-p-500-etf-trust-robinhood-tokenized-stock")
		);
		// Stableswap shares, the synthetic and the native stablecoin, and the unlisted SIGIL.
		for asset in [690, 4200, 105, 222, 5550, 816] {
			assert_eq!(m.get(&reserve(asset)), None, "{asset}");
		}
	}

	#[test]
	fn fetcher_should_not_start_when_rule_is_off_or_chain_is_not_mainnet() {
		let cfg = OutsideConfig::default();

		assert!(fetcher(Action::Off, &cfg, true).unwrap().is_none());
		assert!(fetcher(Action::Hold, &cfg, false).unwrap().is_none());
		let on = fetcher(Action::Hold, &cfg, true)
			.unwrap()
			.expect("mainnet with the rule on");
		assert_eq!((on.map.len(), on.interval), (20, Duration::from_secs(600)));
	}

	#[test]
	fn fetcher_should_start_on_any_chain_when_a_map_file_is_given() {
		let path = std::env::temp_dir().join(format!("cerebro-outside-map-{}.json", std::process::id()));
		std::fs::write(
			&path,
			r#"{"coingecko": {"0x0505050505050505050505050505050505050505": "polkadot"}}"#,
		)
		.unwrap();
		let cfg = OutsideConfig {
			map: Some(path.clone()),
			..Default::default()
		};

		let started = fetcher(Action::Flag, &cfg, false);

		std::fs::remove_file(&path).unwrap();
		assert_eq!(started.unwrap().map(|f| f.map), Some(map(&[(DOT, "polkadot")])));
	}

	#[test]
	fn refetch_gap_should_follow_the_flag_when_it_is_given() {
		let flagged = OutsideConfig {
			refetch: Some(Duration::from_secs(90)),
			..Default::default()
		};

		let by_flag = fetcher(Action::Hold, &flagged, true).unwrap().unwrap();
		let by_feed = fetcher(Action::Hold, &OutsideConfig::default(), true).unwrap().unwrap();

		assert_eq!(by_flag.gap, Duration::from_secs(90));
		assert_eq!(by_feed.gap, Duration::from_secs(by_feed.feed.refetch_gap_secs()));
	}

	#[test]
	fn request_should_be_one_batch_when_all_ids_are_mapped() {
		let m = map(&[(DOT, "polkadot"), (USDT, "tether"), (USDT_WH, "tether")]);

		let requests = plan(&coingecko(), &m);

		assert_eq!(requests.len(), 1);
		assert!(requests[0].url.contains("ids=polkadot,tether&"), "{}", requests[0].url);
	}

	#[test]
	fn request_should_not_be_made_when_map_is_empty() {
		assert!(plan(&Lines, &Map::new()).is_empty());
	}

	#[test]
	fn observation_should_reach_both_reserves_when_they_share_an_id() {
		let t0 = Instant::now();
		let mut quotes = Quotes::default();
		let m = map(&[(USDT, "tether"), (USDT_WH, "tether")]);

		let round = round_of(
			&coingecko(),
			&m,
			&[body(r#"{"tether": {"usd": 0.999, "last_updated_at": 1797622276}}"#)],
			&mut quotes,
			receipt(t0, 0),
		);

		assert_eq!(counts(&round), [1, 2, 0, 0, 0, 0]);
		assert_eq!(quotes.state(&USDT, t0, &W), QuoteState::Fresh);
		assert_eq!(quotes.state(&USDT_WH, t0, &W), QuoteState::Fresh);
	}

	#[test]
	fn fetcher_should_work_with_a_test_feed_of_another_format() {
		let t0 = Instant::now();
		let mut quotes = Quotes::default();
		let m = map(&[(DOT, "DOT"), (USDT, "USDT")]);

		let requests = plan(&Lines, &m);
		let round = round_of(
			&Lines,
			&m,
			&[body("DOT;0.583;1797622276\nUSDT;0.999")],
			&mut quotes,
			receipt(t0, 0),
		);

		assert_eq!(requests[0].url, "https://prices.invalid/q?symbols=DOT+USDT");
		assert_eq!(counts(&round), [1, 2, 0, 0, 0, 0]);
		assert_eq!(quotes.state(&DOT, t0, &W), QuoteState::Fresh);
		assert_eq!(quotes.state(&USDT, t0, &W), QuoteState::Degraded);
	}

	#[test]
	fn parse_should_return_found_prices_when_answer_is_partial() {
		let t0 = Instant::now();
		let mut quotes = Quotes::default();
		let m = map(&[(DOT, "polkadot"), (USDT, "tether")]);

		let round = round_of(
			&coingecko(),
			&m,
			&[body(r#"{"polkadot": {"usd": 0.583, "last_updated_at": 1797622276}}"#)],
			&mut quotes,
			receipt(t0, 0),
		);

		assert_eq!(counts(&round), [1, 1, 0, 1, 0, 0]);
		assert!(round.priced && !round.refreshed_all);
		assert_eq!(quotes.get(&DOT).map(|q| q.usd), Some(0.583));
		assert_eq!(quotes.state(&USDT, t0, &W), QuoteState::Missing);
	}

	#[test]
	fn parse_should_skip_entry_when_price_is_zero_negative_or_not_finite() {
		let t0 = Instant::now();
		let mut quotes = Quotes::default();
		let m = map(&[(DOT, "A"), (USDT, "B"), (USDT_WH, "C")]);

		let round = round_of(
			&Lines,
			&m,
			&[body("A;0;1\nB;-1;1\nC;NaN;1")],
			&mut quotes,
			receipt(t0, 0),
		);

		assert_eq!(counts(&round), [1, 0, 0, 0, 3, 0]);
		assert!(!round.priced);
		assert_eq!(
			(quotes.get(&DOT), quotes.get(&USDT), quotes.get(&USDT_WH)),
			(None, None, None)
		);
	}

	#[test]
	fn round_should_not_refresh_quote_when_reserve_is_missing_from_answer() {
		let t0 = Instant::now();
		let mut quotes = Quotes::default();
		let m = map(&[(DOT, "polkadot")]);
		round_of(
			&coingecko(),
			&m,
			&[body(r#"{"polkadot": {"usd": 0.583, "last_updated_at": 1797622276}}"#)],
			&mut quotes,
			receipt(t0, 0),
		);

		let round = round_of(&coingecko(), &m, &[body("{}")], &mut quotes, receipt(t0, 600));

		assert_eq!(counts(&round), [1, 0, 0, 1, 0, 0]);
		assert_eq!(quotes.get(&DOT).map(|q| (q.usd, q.failures)), Some((0.583, 1)));
		assert_eq!(quotes.state(&DOT, receipt(t0, 600).at, &W), QuoteState::Degraded);
	}

	#[test]
	fn round_should_log_http_status_when_request_is_refused() {
		let t0 = Instant::now();
		let mut quotes = Quotes::default();
		let m = map(&[(DOT, "polkadot")]);

		let round = round_of(
			&coingecko(),
			&m,
			&[Err(FetchError::Status(429))],
			&mut quotes,
			receipt(t0, 0),
		);

		assert_eq!(round.error.as_deref(), Some("HTTP 429"));
		assert_eq!(counts(&round), [1, 0, 0, 0, 0, 1]);
		assert_eq!(round.switch, None);
	}

	#[test]
	fn fetch_should_fail_when_status_is_not_success_or_body_exceeds_the_cap() {
		let response = |status: u16, body: &'static str| {
			hyper::Response::builder()
				.status(status)
				.body(hyper::Body::from(body))
				.unwrap()
		};
		let read = |status, body, cap| futures::executor::block_on(read_body(response(status, body), cap));

		assert_eq!(read(429, "{}", 100), Err(FetchError::Status(429)));
		assert_eq!(read(500, "{}", 100), Err(FetchError::Status(500)));
		assert_eq!(read(200, "0123456789", 9), Err(FetchError::TooLarge));
		assert_eq!(read(200, "0123456789", 10), Ok(b"0123456789".to_vec()));
	}

	#[test]
	fn error_should_not_contain_the_key_when_logged() {
		let feed = coingecko::CoinGecko::new(Some("pro-secret-key".into()), None);
		let request = &feed.requests(&["polkadot"])[0];
		let failures = [
			FetchError::Status(401),
			FetchError::Timeout,
			FetchError::TooLarge,
			FetchError::Transport("error trying to connect".into()),
		];
		let mut quotes = Quotes::default();

		for failure in failures {
			let round = round_of(
				&feed,
				&map(&[(DOT, "polkadot")]),
				&[Err(failure)],
				&mut quotes,
				receipt(Instant::now(), 0),
			);
			let line = format!("{} {:?}", request.url, round);
			assert!(!line.contains("pro-secret-key"), "{line}");
		}
	}

	#[test]
	fn scheduled_rounds_should_continue_when_provider_is_switched_off() {
		let t0 = Instant::now();
		let mut quotes = Quotes::default();
		let mut schedule = Schedule::new(t0, Duration::from_secs(600), Duration::from_secs(60));
		let m = map(&[(DOT, "polkadot")]);
		let mut switches = Vec::new();

		for i in 0..4u64 {
			assert_eq!(schedule.next_due(), t0 + Duration::from_secs(i * 600));
			schedule.begin();
			let answer = if i < 3 {
				r#"{"polkadot": {"usd": 0.583}}"#.to_string()
			} else {
				format!(
					r#"{{"polkadot": {{"usd": 0.583, "last_updated_at": {}}}}}"#,
					UTC + i * 600
				)
			};
			let round = round_of(&coingecko(), &m, &[body(&answer)], &mut quotes, receipt(t0, i * 600));
			switches.push(round.switch);
			schedule.end(t0 + Duration::from_secs(i * 600), false, round.refreshed_all);
		}

		assert_eq!(switches, vec![None, None, Some(Switch::Off), Some(Switch::On)]);
		assert_eq!(schedule.next_due(), t0 + Duration::from_secs(2_400));
	}

	#[test]
	fn refetch_should_run_once_when_many_delays_ask_within_the_limit() {
		let t0 = Instant::now();
		let mut s = Schedule::new(t0, Duration::from_secs(600), Duration::from_secs(60));
		s.begin();
		s.end(t0, false, true);

		let asks: Vec<_> = [100, 101, 130, 159, 160]
			.into_iter()
			.map(|secs| {
				let ask = s.ask(t0 + Duration::from_secs(secs));
				if ask == Ask::Run {
					s.begin();
					s.end(t0 + Duration::from_secs(secs), true, true);
				}
				ask
			})
			.collect();

		assert_eq!(asks, vec![Ask::Run, Ask::Refused, Ask::Refused, Ask::Refused, Ask::Run]);
	}

	#[test]
	fn refetch_should_count_failed_attempt_against_the_limit() {
		let t0 = Instant::now();
		let mut s = Schedule::new(t0, Duration::from_secs(600), Duration::from_secs(60));

		assert_eq!(s.ask(t0), Ask::Run);
		s.begin();
		s.end(t0 + Duration::from_secs(4), true, false);

		assert_eq!(s.ask(t0 + Duration::from_secs(30)), Ask::Refused);
		assert_eq!(s.ask(t0 + Duration::from_secs(60)), Ask::Run);
	}

	#[test]
	fn refetch_should_not_overlap_a_scheduled_round() {
		let t0 = Instant::now();
		let mut s = Schedule::new(t0, Duration::from_secs(600), Duration::from_secs(60));

		s.begin();
		let during = s.ask(t0 + Duration::from_secs(1));
		s.end(t0 + Duration::from_secs(2), false, true);

		assert_eq!(during, Ask::Merged);
		assert_eq!(s.next_due(), t0 + Duration::from_secs(602));
		assert_eq!(s.ask(t0 + Duration::from_secs(3)), Ask::Run);
	}

	#[test]
	fn timer_should_restart_when_a_refetch_refreshes_every_reserve() {
		let t0 = Instant::now();
		let mut s = Schedule::new(t0, Duration::from_secs(600), Duration::from_secs(60));
		s.begin();
		s.end(t0, false, true);

		assert_eq!(s.ask(t0 + Duration::from_secs(100)), Ask::Run);
		s.begin();
		s.end(t0 + Duration::from_secs(101), true, true);

		assert_eq!(s.next_due(), t0 + Duration::from_secs(701));
	}

	#[test]
	fn timer_should_keep_its_deadline_when_a_refetch_refreshes_only_some_reserves() {
		let t0 = Instant::now();
		let mut s = Schedule::new(t0, Duration::from_secs(600), Duration::from_secs(60));
		s.begin();
		s.end(t0, false, true);

		assert_eq!(s.ask(t0 + Duration::from_secs(100)), Ask::Run);
		s.begin();
		s.end(t0 + Duration::from_secs(101), true, false);

		assert_eq!(s.next_due(), t0 + Duration::from_secs(600));
	}

	#[test]
	fn timer_should_keep_its_deadline_when_a_refetch_fails() {
		let t0 = Instant::now();
		let mut s = Schedule::new(t0, Duration::from_secs(600), Duration::from_secs(60));
		s.begin();
		s.end(t0, false, false);
		let mut quotes = Quotes::default();
		let failed = round_of(
			&coingecko(),
			&map(&[(DOT, "polkadot")]),
			&[Err(FetchError::Timeout)],
			&mut quotes,
			receipt(t0, 100),
		);

		assert_eq!(s.ask(t0 + Duration::from_secs(100)), Ask::Run);
		s.begin();
		s.end(t0 + Duration::from_secs(104), true, failed.refreshed_all);

		assert!(!failed.refreshed_all);
		assert_eq!(s.next_due(), t0 + Duration::from_secs(600));
	}

	fn with_quotes() -> (Fetcher, Quotes, Instant) {
		let t0 = Instant::now();
		let mut quotes = Quotes::default();
		let m = map(&[(DOT, "polkadot"), (USDT, "tether")]);
		round_of(
			&coingecko(),
			&m,
			&[body(
				r#"{"polkadot": {"usd": 0.583, "last_updated_at": 1797622276},
				    "tether": {"usd": 0.999, "last_updated_at": 1797622276}}"#,
			)],
			&mut quotes,
			receipt(t0, 0),
		);
		let fetcher = Fetcher {
			feed: Box::new(coingecko()),
			file: None,
			map: m,
			interval: Duration::from_secs(600),
			gap: Duration::from_secs(60),
			expired: 0,
			automap: true,
			tried: BTreeMap::new(),
		};
		(fetcher, quotes, t0)
	}

	#[test]
	fn map_reload_should_keep_last_good_map_when_file_is_invalid() {
		let (mut f, mut quotes, _) = with_quotes();

		f.remap(Err("expected value at line 1".into()), &mut Map::new(), &mut quotes);

		assert_eq!(f.map, map(&[(DOT, "polkadot"), (USDT, "tether")]));
		assert!(quotes.get(&DOT).is_some() && quotes.get(&USDT).is_some());
	}

	#[test]
	fn map_reload_should_drop_quote_when_id_changed_and_keep_it_when_unchanged() {
		let (mut f, mut quotes, _) = with_quotes();

		f.remap(
			Ok(map(&[(DOT, "polkadot"), (USDT, "usd-coin")])),
			&mut Map::new(),
			&mut quotes,
		);

		assert_eq!(f.map, map(&[(DOT, "polkadot"), (USDT, "usd-coin")]));
		assert_eq!(quotes.get(&DOT).map(|q| q.usd), Some(0.583));
		assert_eq!(quotes.get(&USDT), None);
	}

	#[test]
	fn comparison_should_be_recorded_per_mapped_reserve_when_a_round_succeeds() {
		let (f, quotes, t0) = with_quotes();
		let mut history = History::default();
		history.push(18_286_282, DOT, 0.585, 600);
		let r = receipt(t0, 35);

		let records = comparisons(&f.map, &samples(&f.map, &history, &quotes, r, &W), r);

		assert_eq!(
			records,
			vec![
				serde_json::json!({
					"record": "comparison",
					"block": 200,
					"reserve": format!("0x{}", "05".repeat(20)),
					"id": "polkadot",
					"oracle": 0.585,
					"oracleBlock": 18_286_282,
					"outside": 0.583,
					"ratio": 0.585 / 0.583,
					"providerAgeSecs": 41,
					"quoteState": "fresh",
				}),
				serde_json::json!({
					"record": "comparison",
					"block": 200,
					"reserve": format!("0x{}", "0a".repeat(20)),
					"id": "tether",
					"oracle": null,
					"oracleBlock": null,
					"outside": 0.999,
					"ratio": null,
					"providerAgeSecs": 41,
					"quoteState": "fresh",
				}),
			]
		);
	}

	/// CoinGecko's format; notes whether the watch was free while it parsed.
	struct Probe {
		shared: Arc<Shared>,
		watch_free: Arc<std::sync::atomic::AtomicBool>,
	}

	impl Feed for Probe {
		fn name(&self) -> &'static str {
			"coingecko"
		}
		fn refetch_gap_secs(&self) -> u64 {
			60
		}
		fn requests(&self, ids: &[&str]) -> Vec<Request> {
			coingecko().requests(ids)
		}
		fn parse(&self, body: &[u8]) -> Result<Vec<Observation>, String> {
			self.watch_free
				.store(self.shared.watch.try_lock().is_ok(), Ordering::SeqCst);
			coingecko().parse(body)
		}
	}

	#[test]
	fn round_should_parse_answers_while_watch_is_unlocked() {
		let shared = Arc::new(Shared::new(
			super::super::tests::config(super::super::GuardMode::Hold),
			None,
			None,
		));
		let watch_free = Arc::new(std::sync::atomic::AtomicBool::new(false));
		let mut fetcher = Fetcher {
			feed: Box::new(Probe {
				shared: shared.clone(),
				watch_free: watch_free.clone(),
			}),
			file: None,
			map: map(&[(DOT, "polkadot")]),
			interval: Duration::from_secs(600),
			gap: Duration::from_secs(60),
			expired: 0,
			automap: true,
			tried: BTreeMap::new(),
		};

		let round = fetcher.finish(
			&shared,
			&map(&[(DOT, "polkadot")]),
			&[body(r#"{"polkadot": {"usd": 0.583, "last_updated_at": 1700000000}}"#)],
			false,
		);

		assert!(watch_free.load(Ordering::SeqCst));
		assert_eq!(counts(&round), [1, 1, 0, 0, 0, 0]);
	}

	#[test]
	fn provider_should_be_switched_off_when_timed_quotes_meet_answers_without_time() {
		let t0 = Instant::now();
		let mut quotes = Quotes::default();
		let m = map(&[(DOT, "polkadot")]);
		round_of(
			&coingecko(),
			&m,
			&[body(&format!(
				r#"{{"polkadot": {{"usd": 0.583, "last_updated_at": {UTC}}}}}"#
			))],
			&mut quotes,
			receipt(t0, 0),
		);

		let rounds: Vec<_> = (1..=3)
			.map(|i| {
				let untimed = body(r#"{"polkadot": {"usd": 0.590}}"#);
				let round = round_of(&coingecko(), &m, &[untimed], &mut quotes, receipt(t0, i * 60));
				(round.untimed, round.switch)
			})
			.collect();

		assert_eq!(rounds, vec![(1, None), (1, None), (1, Some(Switch::Off))]);
		assert_eq!(quotes.get(&DOT).map(|q| q.usd), Some(0.583));
	}

	const WBTC: EvmAddress = [19; 20];
	const FROM_ETHEREUM: Origin = Origin::Ethereum { contract: [0x22; 20] };

	/// A guard whose market brings `origins` and whose oracle priced `priced` at block 100.
	fn guard_with(origins: &[(EvmAddress, Origin)], priced: &[(EvmAddress, f64)]) -> Arc<Shared> {
		let shared = Arc::new(Shared::new(
			super::super::tests::config(super::super::GuardMode::Hold),
			None,
			None,
		));
		shared
			.caches
			.apply(Ok(super::super::cache::Caches {
				protocol: Default::default(),
				contracts: Default::default(),
				atoken_of: Default::default(),
				market: None,
				origins: origins.iter().copied().collect(),
				loaded_at: 0,
			}))
			.unwrap();
		for (reserve, price) in priced {
			lock(&shared.watch).history.push(100, *reserve, *price, 1_000);
		}
		shared
	}

	fn fetching(m: Map) -> Fetcher {
		Fetcher {
			feed: Box::new(coingecko()),
			file: None,
			map: m,
			interval: Duration::from_secs(600),
			gap: Duration::from_secs(60),
			expired: 0,
			automap: true,
			tried: BTreeMap::new(),
		}
	}

	fn found(id: &str, usd: f64) -> Option<Result<Observation, String>> {
		Some(Ok(Observation {
			id: id.into(),
			usd,
			observed_at: None,
		}))
	}

	#[test]
	fn lookup_should_be_due_when_map_lacks_a_reserve_the_oracle_prices() {
		let shared = guard_with(
			&[(WBTC, FROM_ETHEREUM), (DOT, Origin::Other)],
			&[(WBTC, 47_226.0), (DOT, 4.2)],
		);

		let due = fetching(map(&[(DOT, "polkadot")])).due(&shared, Instant::now());

		assert_eq!(due, vec![(WBTC, FROM_ETHEREUM)]);
	}

	#[test]
	fn lookup_should_not_be_due_when_an_id_was_found_already() {
		let shared = guard_with(&[(WBTC, FROM_ETHEREUM)], &[(WBTC, 47_226.0)]);
		lock(&shared.outside_auto).insert(WBTC, "wrapped-bitcoin".into());

		assert_eq!(fetching(Map::new()).due(&shared, Instant::now()), vec![]);
	}

	#[test]
	fn lookup_should_wait_for_an_oracle_price_when_none_is_sampled_yet() {
		let shared = guard_with(&[(WBTC, FROM_ETHEREUM)], &[]);

		assert_eq!(fetching(Map::new()).due(&shared, Instant::now()), vec![]);
	}

	#[test]
	fn lookup_should_be_due_again_an_hour_after_it_came_to_nothing() {
		let shared = guard_with(&[(WBTC, FROM_ETHEREUM)], &[(WBTC, 47_226.0)]);
		let (mut f, t0) = (fetching(Map::new()), Instant::now());
		f.tried.insert(WBTC, t0);

		assert_eq!(f.due(&shared, t0 + LOOKUP_RETRY - Duration::from_secs(1)), vec![]);
		assert_eq!(f.due(&shared, t0 + LOOKUP_RETRY), vec![(WBTC, FROM_ETHEREUM)]);
	}

	#[test]
	fn lookup_should_never_be_due_when_automatic_mapping_is_off() {
		let shared = guard_with(&[(WBTC, FROM_ETHEREUM)], &[(WBTC, 47_226.0)]);
		let f = Fetcher {
			automap: false,
			..fetching(Map::new())
		};

		assert_eq!(f.due(&shared, Instant::now()), vec![]);
	}

	#[test]
	fn settle_should_take_the_id_when_its_price_agrees_with_the_oracle() {
		let shared = guard_with(&[(WBTC, FROM_ETHEREUM)], &[(WBTC, 47_226.0)]);
		let mut f = fetching(map(&[(DOT, "polkadot")]));

		let taken = f.settle(
			&shared,
			WBTC,
			FROM_ETHEREUM,
			found("wrapped-bitcoin", 47_302.0),
			Instant::now(),
		);

		assert_eq!(
			taken,
			Found::Taken {
				id: "wrapped-bitcoin".into(),
				usd: 47_302.0,
				oracle: 47_226.0
			}
		);
		assert_eq!(
			f.effective(&shared),
			map(&[(DOT, "polkadot"), (WBTC, "wrapped-bitcoin")])
		);
	}

	#[test]
	fn settle_should_refuse_the_id_when_its_price_is_far_from_the_oracle() {
		// A token of the same name, 20,000 times cheaper.
		let shared = guard_with(&[(WBTC, FROM_ETHEREUM)], &[(WBTC, 1.0)]);
		let (mut f, t0) = (fetching(Map::new()), Instant::now());

		let refused = f.settle(&shared, WBTC, FROM_ETHEREUM, found("sigil", 0.000_05), t0);

		assert_eq!(
			refused,
			Found::Far {
				id: "sigil".into(),
				usd: 0.000_05,
				oracle: 1.0
			}
		);
		assert_eq!((f.effective(&shared), f.tried.get(&WBTC)), (Map::new(), Some(&t0)));
	}

	#[test]
	fn settle_should_try_again_later_when_lookup_failed() {
		let shared = guard_with(&[(WBTC, FROM_ETHEREUM)], &[(WBTC, 47_226.0)]);
		let (mut f, t0) = (fetching(Map::new()), Instant::now());

		let failed = f.settle(&shared, WBTC, FROM_ETHEREUM, Some(Err("HTTP 404".into())), t0);

		assert_eq!(failed, Found::Failed("HTTP 404".into()));
		assert_eq!((f.effective(&shared), f.tried.get(&WBTC)), (Map::new(), Some(&t0)));
	}

	#[test]
	fn settle_should_try_again_later_when_feed_cannot_look_the_token_up() {
		let shared = guard_with(&[(WBTC, Origin::Other)], &[(WBTC, 47_226.0)]);
		let (mut f, t0) = (fetching(Map::new()), Instant::now());

		let unsupported = f.settle(&shared, WBTC, Origin::Other, None, t0);

		assert_eq!(unsupported, Found::Unsupported);
		assert_eq!(f.tried.get(&WBTC), Some(&t0));
	}

	fn with_found_quote() -> (Fetcher, Quotes, Map) {
		let (f, mut quotes, t0) = with_quotes();
		let auto = map(&[(WBTC, "wrapped-bitcoin")]);
		round_of(
			&coingecko(),
			&auto,
			&[body(
				r#"{"wrapped-bitcoin": {"usd": 47302, "last_updated_at": 1797622276}}"#,
			)],
			&mut quotes,
			receipt(t0, 0),
		);
		(f, quotes, auto)
	}

	#[test]
	fn map_reload_should_keep_the_quote_of_a_found_id() {
		let (mut f, mut quotes, mut auto) = with_found_quote();

		f.remap(Ok(map(&[(DOT, "polkadot")])), &mut auto, &mut quotes);

		assert_eq!(
			(quotes.get(&WBTC).map(|q| q.usd), quotes.get(&USDT).map(|q| q.usd)),
			(Some(47_302.0), None)
		);
	}

	#[test]
	fn map_reload_should_drop_a_found_id_when_the_map_names_its_reserve() {
		let (mut f, mut quotes, mut auto) = with_found_quote();

		f.remap(
			Ok(map(&[(DOT, "polkadot"), (USDT, "tether"), (WBTC, "bitcoin")])),
			&mut auto,
			&mut quotes,
		);

		assert_eq!((auto, quotes.get(&WBTC).map(|q| q.usd)), (Map::new(), None));
	}
}
