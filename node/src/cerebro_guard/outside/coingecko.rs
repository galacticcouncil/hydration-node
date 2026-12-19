//! CoinGecko's `/simple/price`, and `/coins/{platform}/contract/{address}` to find a token's id:
//! keyless by default, with a Demo or Pro key from the environment.

use super::{Feed, Observation, Request};
use crate::cerebro_guard::LOG_TARGET;
use cerebro_hydration::origin::Origin;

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

	/// The host and the key header every request carries.
	fn base(&self) -> (&'static str, Option<(&'static str, String)>) {
		match &self.key {
			Key::None => (PUBLIC, None),
			Key::Demo(key) => (PUBLIC, Some(("x-cg-demo-api-key", key.clone()))),
			Key::Pro(key) => (PRO, Some(("x-cg-pro-api-key", key.clone()))),
		}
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
		let (base, header) = self.base();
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

	fn lookup(&self, origin: &Origin) -> Option<Request> {
		let (platform, address) = platform_address(origin)?;
		let (base, header) = self.base();
		Some(Request {
			url: format!("{base}/coins/{platform}/contract/{address}"),
			headers: header.into_iter().collect(),
		})
	}

	fn parse_lookup(&self, body: &[u8]) -> Result<Observation, String> {
		let coin: serde_json::Value = serde_json::from_slice(body).map_err(|e| format!("not JSON: {e}"))?;
		let id = coin
			.get("id")
			.and_then(serde_json::Value::as_str)
			.filter(|id| !id.is_empty())
			.ok_or("no id")?;
		let usd = coin
			.pointer("/market_data/current_price/usd")
			.and_then(serde_json::Value::as_f64)
			.filter(|p| p.is_finite() && *p > 0.0)
			.ok_or("no USD price")?;
		Ok(Observation {
			id: id.into(),
			usd,
			observed_at: None,
		})
	}
}

/// CoinGecko's platform for where a token comes from, and its address there. Wormhole names chains
/// by its own ids; a NEAR token's address is a hash of its account, which can't be looked up.
fn platform_address(origin: &Origin) -> Option<(&'static str, String)> {
	match origin {
		Origin::Ethereum { contract } => Some(("ethereum", format!("0x{}", hex::encode(contract)))),
		Origin::Wormhole { chain: 1, address } => Some(("solana", bs58::encode(address).into_string())),
		Origin::Wormhole { chain, address } => {
			let platform = match chain {
				2 => "ethereum",
				30 => "base",
				47 => "hyperevm",
				72 => "robinhood",
				_ => return None,
			};
			let (padding, evm) = address.split_at(12);
			padding
				.iter()
				.all(|b| *b == 0)
				.then(|| (platform, format!("0x{}", hex::encode(evm))))
		}
		Origin::Other => None,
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

	fn wormhole(chain: u16, address: &str) -> Origin {
		Origin::Wormhole {
			chain,
			address: hex::decode(address).unwrap().try_into().unwrap(),
		}
	}

	fn looked_up(origin: Origin) -> Option<String> {
		keyless().lookup(&origin).map(|r| r.url)
	}

	const WBTC: &str = "0000000000000000000000002260fac5e5542a773aa44fbcfedf7c193bc2c599";

	#[test]
	fn coingecko_lookup_should_ask_for_the_contract_when_token_comes_from_ethereum() {
		let paxg = Origin::Ethereum {
			contract: hex::decode("45804880de22913dafe09f4980848ece6ecbaf78")
				.unwrap()
				.try_into()
				.unwrap(),
		};

		assert_eq!(
			[looked_up(wormhole(2, WBTC)), looked_up(paxg)],
			[
				Some("https://api.coingecko.com/api/v3/coins/ethereum/contract/0x2260fac5e5542a773aa44fbcfedf7c193bc2c599".into()),
				Some("https://api.coingecko.com/api/v3/coins/ethereum/contract/0x45804880de22913dafe09f4980848ece6ecbaf78".into()),
			]
		);
	}

	#[test]
	fn coingecko_lookup_should_ask_for_the_mint_when_token_comes_from_solana() {
		let sol = wormhole(1, "069b8857feab8184fb687f634618c035dac439dc1aeb3b5598a0f00000000001");

		assert_eq!(
			looked_up(sol).as_deref(),
			Some("https://api.coingecko.com/api/v3/coins/solana/contract/So11111111111111111111111111111111111111112")
		);
	}

	#[test]
	fn coingecko_lookup_should_name_the_platform_when_wormhole_chain_is_known() {
		let eurc = wormhole(30, "00000000000000000000000060a3e35cc302bfa44cb288bc5a4f316fdb1adb42");
		let hype = wormhole(47, "0000000000000000000000005555555555555555555555555555555555555555");
		let spy = wormhole(72, "000000000000000000000000117cc2133c37b721f49de2a7a74833232b3b4c0c");

		assert_eq!(
			[eurc, hype, spy].map(looked_up),
			[
				Some("https://api.coingecko.com/api/v3/coins/base/contract/0x60a3e35cc302bfa44cb288bc5a4f316fdb1adb42".into()),
				Some("https://api.coingecko.com/api/v3/coins/hyperevm/contract/0x5555555555555555555555555555555555555555".into()),
				Some("https://api.coingecko.com/api/v3/coins/robinhood/contract/0x117cc2133c37b721f49de2a7a74833232b3b4c0c".into()),
			]
		);
	}

	#[test]
	fn coingecko_lookup_should_be_none_when_address_cannot_be_looked_up() {
		// A NEAR token's address is the hash of its account.
		let near = wormhole(15, "b55c490bafb82aeb4b950fa479341c1b5fbfa814f8253b6acdf8426b7cd9d3c0");
		let unknown_chain = wormhole(999, WBTC);
		let not_evm = wormhole(2, "ff00000000000000000000002260fac5e5542a773aa44fbcfedf7c193bc2c599");

		assert_eq!(
			[near, unknown_chain, not_evm, Origin::Other].map(looked_up),
			[None, None, None, None]
		);
	}

	#[test]
	fn coingecko_lookup_should_carry_the_key_when_a_key_is_set() {
		let demo = CoinGecko::new(None, Some("demo-key".into()))
			.lookup(&wormhole(2, WBTC))
			.unwrap();
		let pro = CoinGecko::new(Some("pro-key".into()), None)
			.lookup(&wormhole(2, WBTC))
			.unwrap();

		assert_eq!(headers(&demo), vec![("x-cg-demo-api-key", "demo-key")]);
		assert_eq!(
			(pro.url.as_str(), headers(&pro)),
			(
				"https://pro-api.coingecko.com/api/v3/coins/ethereum/contract/0x2260fac5e5542a773aa44fbcfedf7c193bc2c599",
				vec![("x-cg-pro-api-key", "pro-key")]
			)
		);
	}

	/// The parts of CoinGecko's answer for WBTC's Ethereum contract on 2026-12-19 the lookup reads,
	/// and a few it doesn't.
	const COIN: &str = r#"{
		"id": "wrapped-bitcoin", "symbol": "wbtc", "name": "Wrapped Bitcoin",
		"asset_platform_id": "ethereum", "contract_address": "0x2260fac5e5542a773aa44fbcfedf7c193bc2c599",
		"market_data": {"current_price": {"btc": 0.998, "usd": 47302}, "last_updated": "2026-12-19T08:05:59.000Z"},
		"tickers": [], "last_updated": "2026-12-19T08:05:59.000Z"
	}"#;

	#[test]
	fn coingecko_parse_lookup_should_read_id_and_usd_price_when_coin_is_found() {
		let o = keyless().parse_lookup(COIN.as_bytes()).unwrap();

		assert_eq!(
			(o.id.as_str(), o.usd, o.observed_at),
			("wrapped-bitcoin", 47_302.0, None)
		);
	}

	#[test]
	fn coingecko_parse_lookup_should_fail_when_answer_has_no_usd_price() {
		let no_price = r#"{"id": "wrapped-bitcoin", "market_data": {"current_price": {"btc": 0.998}}}"#;

		assert_eq!(
			keyless().parse_lookup(no_price.as_bytes()).map(|o| o.id),
			Err("no USD price".to_string())
		);
	}
}
