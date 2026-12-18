//! CoinGecko's `/simple/price`: keyless by default, with a Demo or Pro key from the environment.

use super::{Feed, Observation, Request};
use crate::cerebro_guard::LOG_TARGET;

const PUBLIC: &str = "https://api.coingecko.com/api/v3";
const PRO: &str = "https://pro-api.coingecko.com/api/v3";
/// Ids one request may carry.
const BATCH: usize = 515;

enum Key {
	None,
	Demo(String),
	Pro(String),
}

/// No `Debug`: it holds the key.
pub struct CoinGecko {
	key: Key,
}

impl CoinGecko {
	/// The Pro key wins over the Demo key; an empty one counts as unset.
	pub fn new(pro: Option<String>, demo: Option<String>) -> Self {
		let set = |k: Option<String>| k.filter(|k| !k.is_empty());
		let key = match (set(pro), set(demo)) {
			(Some(pro), _) => Key::Pro(pro),
			(None, Some(demo)) => Key::Demo(demo),
			(None, None) => Key::None,
		};
		Self { key }
	}

	pub fn from_env() -> Self {
		let var = |name| std::env::var(name).ok().filter(|k: &String| !k.is_empty());
		let (pro, demo) = (var("COINGECKO_PRO_API_KEY"), var("COINGECKO_DEMO_API_KEY"));
		if pro.is_some() && demo.is_some() {
			log::warn!(
				target: LOG_TARGET,
				"COINGECKO_PRO_API_KEY and COINGECKO_DEMO_API_KEY are both set: using the Pro key"
			);
		}
		Self::new(pro, demo)
	}
}

impl Feed for CoinGecko {
	fn name(&self) -> &'static str {
		"coingecko"
	}

	fn refetch_gap_secs(&self) -> u64 {
		match self.key {
			// The Demo plan's 10,000 calls a month leave room for one refetch every ten minutes.
			Key::Demo(_) => 600,
			_ => 60,
		}
	}

	fn requests(&self, ids: &[&str]) -> Vec<Request> {
		let (base, header) = match &self.key {
			Key::None => (PUBLIC, None),
			Key::Demo(key) => (PUBLIC, Some(("x-cg-demo-api-key", key.clone()))),
			Key::Pro(key) => (PRO, Some(("x-cg-pro-api-key", key.clone()))),
		};
		ids.chunks(BATCH)
			.map(|chunk| {
				let ids: Vec<String> = chunk.iter().map(|id| encode(id)).collect();
				Request {
					url: format!(
						"{base}/simple/price?ids={}&vs_currencies=usd&include_last_updated_at=true&precision=full",
						ids.join(",")
					),
					headers: header.clone().into_iter().collect(),
				}
			})
			.collect()
	}

	fn parse(&self, body: &[u8]) -> Result<Vec<Observation>, String> {
		let answer: serde_json::Map<String, serde_json::Value> =
			serde_json::from_slice(body).map_err(|e| format!("not a JSON object: {e}"))?;
		Ok(answer
			.into_iter()
			.filter_map(|(id, entry)| {
				let usd = entry.get("usd")?.as_f64().filter(|p| p.is_finite() && *p > 0.0)?;
				let observed_at = entry.get("last_updated_at").and_then(serde_json::Value::as_u64);
				Some(Observation { id, usd, observed_at })
			})
			.collect())
	}
}

/// A map file's id as a query value.
fn encode(id: &str) -> String {
	id.bytes()
		.map(|b| {
			if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
				char::from(b).to_string()
			} else {
				format!("%{b:02X}")
			}
		})
		.collect()
}

#[cfg(test)]
mod tests {
	use super::*;

	const ANSWER: &str = r#"{
		"polkadot": {"usd": 0.5830254561652328, "last_updated_at": 1797622276},
		"tether": {"usd": 0.9991173912049228, "last_updated_at": 1797622258},
		"spdr-s-p-500-etf-trust-robinhood-tokenized-stock": {"usd": 726.3062701239106, "last_updated_at": 1797622276}
	}"#;

	fn keyless() -> CoinGecko {
		CoinGecko::new(None, None)
	}

	fn observed(o: &[Observation]) -> Vec<(&str, f64, Option<u64>)> {
		let mut v: Vec<_> = o.iter().map(|o| (o.id.as_str(), o.usd, o.observed_at)).collect();
		v.sort_by(|a, b| a.0.cmp(b.0));
		v
	}

	fn headers(r: &Request) -> Vec<(&str, &str)> {
		r.headers.iter().map(|(k, v)| (*k, v.as_str())).collect()
	}

	#[test]
	fn coingecko_requests_should_be_one_when_ids_fit_the_batch_limit() {
		let ids: Vec<String> = (0..515).map(|i| format!("coin-{i}")).collect();
		let ids: Vec<&str> = ids.iter().map(String::as_str).collect();

		assert_eq!(keyless().requests(&ids).len(), 1);
	}

	#[test]
	fn coingecko_requests_should_split_when_ids_exceed_the_batch_limit() {
		let ids: Vec<String> = (0..516).map(|i| format!("coin-{i}")).collect();
		let ids: Vec<&str> = ids.iter().map(String::as_str).collect();

		let requests = keyless().requests(&ids);

		assert_eq!(requests.len(), 2);
		assert!(requests[1].url.contains("ids=coin-515&"), "{}", requests[1].url);
	}

	#[test]
	fn coingecko_requests_should_ask_for_usd_last_updated_at_and_full_precision() {
		let requests = keyless().requests(&["polkadot", "tether"]);

		assert_eq!(
			requests.iter().map(|r| r.url.as_str()).collect::<Vec<_>>(),
			vec![
				"https://api.coingecko.com/api/v3/simple/price?ids=polkadot,tether&vs_currencies=usd\
				 &include_last_updated_at=true&precision=full"
			]
		);
	}

	#[test]
	fn coingecko_requests_should_encode_an_id_that_is_not_plain() {
		let requests = keyless().requests(&["a b&c=d"]);

		assert!(requests[0].url.contains("ids=a%20b%26c%3Dd&"), "{}", requests[0].url);
	}

	#[test]
	fn coingecko_requests_should_use_public_host_and_no_key_header_when_no_key_is_set() {
		let r = &keyless().requests(&["polkadot"])[0];

		assert!(r.url.starts_with("https://api.coingecko.com/api/v3/"), "{}", r.url);
		assert_eq!(headers(r), vec![]);
	}

	#[test]
	fn coingecko_requests_should_use_public_host_and_demo_header_when_demo_key_is_set() {
		let r = &CoinGecko::new(None, Some("demo-key".into())).requests(&["polkadot"])[0];

		assert!(r.url.starts_with("https://api.coingecko.com/api/v3/"), "{}", r.url);
		assert_eq!(headers(r), vec![("x-cg-demo-api-key", "demo-key")]);
	}

	#[test]
	fn coingecko_requests_should_use_pro_host_and_pro_header_when_pro_key_is_set() {
		let r = &CoinGecko::new(Some("pro-key".into()), None).requests(&["polkadot"])[0];

		assert!(r.url.starts_with("https://pro-api.coingecko.com/api/v3/"), "{}", r.url);
		assert_eq!(headers(r), vec![("x-cg-pro-api-key", "pro-key")]);
	}

	#[test]
	fn coingecko_should_prefer_pro_key_when_both_keys_are_set() {
		let both = CoinGecko::new(Some("pro-key".into()), Some("demo-key".into()));
		let r = &both.requests(&["polkadot"])[0];

		assert!(r.url.starts_with("https://pro-api.coingecko.com/"), "{}", r.url);
		assert_eq!(headers(r), vec![("x-cg-pro-api-key", "pro-key")]);
		assert_eq!(both.refetch_gap_secs(), 60);
	}

	#[test]
	fn coingecko_should_be_keyless_when_key_variable_is_empty() {
		let empty = CoinGecko::new(Some(String::new()), Some(String::new()));
		let r = &empty.requests(&["polkadot"])[0];

		assert!(r.url.starts_with("https://api.coingecko.com/"), "{}", r.url);
		assert_eq!(headers(r), vec![]);
	}

	#[test]
	fn coingecko_requests_should_never_put_a_key_in_the_url() {
		for feed in [
			CoinGecko::new(Some("pro-secret".into()), None),
			CoinGecko::new(None, Some("demo-secret".into())),
		] {
			for r in feed.requests(&["polkadot", "tether"]) {
				assert!(!r.url.contains("secret") && !r.url.contains("api_key"), "{}", r.url);
			}
		}
	}

	#[test]
	fn coingecko_refetch_gap_should_default_to_600_secs_when_demo_key_is_set() {
		assert_eq!(CoinGecko::new(None, Some("demo-key".into())).refetch_gap_secs(), 600);
		assert_eq!(keyless().refetch_gap_secs(), 60);
	}

	#[test]
	fn coingecko_parse_should_read_usd_and_last_updated_at_per_id() {
		let observations = keyless().parse(ANSWER.as_bytes()).unwrap();

		assert_eq!(
			observed(&observations),
			vec![
				("polkadot", 0.5830254561652328, Some(1_797_622_276)),
				(
					"spdr-s-p-500-etf-trust-robinhood-tokenized-stock",
					726.3062701239106,
					Some(1_797_622_276)
				),
				("tether", 0.9991173912049228, Some(1_797_622_258)),
			]
		);
	}

	#[test]
	fn coingecko_parse_should_give_no_observed_time_when_last_updated_at_is_absent() {
		let body = br#"{"polkadot": {"usd": 0.583}, "tether": {"usd": 0.999, "last_updated_at": "soon"}}"#;

		assert_eq!(
			observed(&keyless().parse(body).unwrap()),
			vec![("polkadot", 0.583, None), ("tether", 0.999, None)]
		);
	}

	#[test]
	fn coingecko_parse_should_leave_out_entry_when_usd_is_null_zero_or_not_a_number() {
		let body = br#"{
			"a": {"usd": null, "last_updated_at": 1},
			"b": {"usd": 0, "last_updated_at": 1},
			"c": {"usd": "1.5", "last_updated_at": 1},
			"d": {"usd": -2.0, "last_updated_at": 1},
			"e": {"last_updated_at": 1},
			"f": 7,
			"g": {"usd": 1.5, "last_updated_at": 1}
		}"#;

		assert_eq!(observed(&keyless().parse(body).unwrap()), vec![("g", 1.5, Some(1))]);
	}

	#[test]
	fn coingecko_parse_should_ignore_fields_it_does_not_know() {
		let body = br#"{"polkadot": {"usd": 0.583, "usd_24h_change": -1.2, "eur": 0.5, "last_updated_at": 5}}"#;

		assert_eq!(
			observed(&keyless().parse(body).unwrap()),
			vec![("polkadot", 0.583, Some(5))]
		);
	}

	#[test]
	fn coingecko_parse_should_fail_when_body_is_not_a_json_object() {
		for body in [&b"[1, 2]"[..], b"\"busy\"", b"<html>rate limited</html>", b""] {
			assert!(keyless().parse(body).is_err(), "{body:?}");
		}
	}

	#[test]
	fn coingecko_parse_should_find_nothing_when_answer_is_an_error_object() {
		let body = br#"{"error":"Missing parameter vs_currencies"}"#;

		assert_eq!(observed(&keyless().parse(body).unwrap()), vec![]);
	}
}
