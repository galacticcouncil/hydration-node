//! Where a bridged token comes from, read from its asset registry location: the chain it is bridged
//! from and its address there, which a price feed can look it up by.

use crate::balance::asset_location_key;
use crate::transport::Transport;
use cerebro_core::{AssetId, EvmAddress};
use codec::Decode;
use polkadot_xcm::v5::Location;
use sp_core::H256;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
	/// Bridged by Wormhole: the Wormhole chain id and the token's 32-byte address there.
	Wormhole { chain: u16, address: [u8; 32] },
	/// An ERC-20 bridged from Ethereum by Snowbridge.
	Ethereum { contract: [u8; 20] },
	/// From another chain, in a form no lookup understands.
	Other,
}

impl std::fmt::Display for Origin {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			Origin::Wormhole { chain, address } => write!(f, "Wormhole chain {chain}, 0x{}", hex::encode(address)),
			Origin::Ethereum { contract } => write!(f, "Ethereum 0x{}", hex::encode(contract)),
			Origin::Other => f.write_str("another chain"),
		}
	}
}

/// `None` for a token of this chain.
pub fn origin(location: &Location) -> Option<Origin> {
	use polkadot_xcm::v5::{Junction::*, NetworkId};
	match (location.parents, location.interior.as_slice()) {
		(
			0,
			[GeneralKey {
				length: 2,
				data: bridge,
			}, GeneralIndex(chain), GeneralKey {
				length: 32,
				data: address,
			}],
		) if bridge.starts_with(b"wh") => Some(u16::try_from(*chain).map_or(Origin::Other, |chain| Origin::Wormhole {
			chain,
			address: *address,
		})),
		(2, [GlobalConsensus(NetworkId::Ethereum { chain_id: 1 }), AccountKey20 { key, .. }]) => {
			Some(Origin::Ethereum { contract: *key })
		}
		(0, _) => None,
		_ => Some(Origin::Other),
	}
}

/// The origin of each asset bridged in, from one batch of reads. A read that fails leaves all out.
pub fn origins<T: Transport>(t: &T, assets: &[(EvmAddress, AssetId)], at: H256) -> BTreeMap<EvmAddress, Origin> {
	let keys: Vec<Vec<u8>> = assets.iter().map(|(_, id)| asset_location_key(*id)).collect();
	let Ok(values) = t.storage_many(&keys, at.0) else {
		return BTreeMap::new();
	};
	assets
		.iter()
		.zip(values)
		.filter_map(|((reserve, _), raw)| {
			let location = Location::decode(&mut raw?.as_slice()).ok()?;
			Some((*reserve, origin(&location)?))
		})
		.collect()
}

#[cfg(test)]
mod tests {
	use super::*;

	// `AssetRegistry::AssetLocations` values on Hydration mainnet.
	const WBTC: &str = "000306027768000000000000000000000000000000000000000000000000000000000000050806200000000000000000000000002260fac5e5542a773aa44fbcfedf7c193bc2c599";
	const SOL: &str = "00030602776800000000000000000000000000000000000000000000000000000000000005040620069b8857feab8184fb687f634618c035dac439dc1aeb3b5598a0f00000000001";
	const SPY: &str = "0003060277680000000000000000000000000000000000000000000000000000000000000521010620000000000000000000000000117cc2133c37b721f49de2a7a74833232b3b4c0c";
	const NEAR: &str = "000306027768000000000000000000000000000000000000000000000000000000000000053c0620b55c490bafb82aeb4b950fa479341c1b5fbfa814f8253b6acdf8426b7cd9d3c0";
	const PAXG: &str = "0202090704030045804880de22913dafe09f4980848ece6ecbaf78";
	const ETH: &str = "0201090704";
	const DOT: &str = "0100";
	const HOLLAR: &str = "00010300531a654d1696ed52e7275a8cede955e82620f99a";

	fn bytes<const N: usize>(s: &str) -> [u8; N] {
		hex::decode(s).unwrap().try_into().unwrap()
	}

	fn of(raw: &str) -> Option<Origin> {
		origin(&Location::decode(&mut hex::decode(raw).unwrap().as_slice()).unwrap())
	}

	#[test]
	fn origin_should_read_chain_and_address_when_token_is_bridged_by_wormhole() {
		assert_eq!(
			of(WBTC),
			Some(Origin::Wormhole {
				chain: 2,
				address: bytes("0000000000000000000000002260fac5e5542a773aa44fbcfedf7c193bc2c599"),
			})
		);
		assert_eq!(
			of(SOL),
			Some(Origin::Wormhole {
				chain: 1,
				address: bytes("069b8857feab8184fb687f634618c035dac439dc1aeb3b5598a0f00000000001"),
			})
		);
		assert_eq!(
			of(SPY),
			Some(Origin::Wormhole {
				chain: 72,
				address: bytes("000000000000000000000000117cc2133c37b721f49de2a7a74833232b3b4c0c"),
			})
		);
		assert_eq!(
			of(NEAR),
			Some(Origin::Wormhole {
				chain: 15,
				address: bytes("b55c490bafb82aeb4b950fa479341c1b5fbfa814f8253b6acdf8426b7cd9d3c0"),
			})
		);
	}

	#[test]
	fn origin_should_read_contract_when_token_is_bridged_from_ethereum_by_snowbridge() {
		assert_eq!(
			of(PAXG),
			Some(Origin::Ethereum {
				contract: bytes("45804880de22913dafe09f4980848ece6ecbaf78"),
			})
		);
	}

	#[test]
	fn origin_should_be_other_when_token_comes_from_another_chain_without_a_contract() {
		assert_eq!(of(ETH), Some(Origin::Other));
		assert_eq!(of(DOT), Some(Origin::Other));
	}

	#[test]
	fn origin_should_be_none_when_token_belongs_to_this_chain() {
		assert_eq!(of(HOLLAR), None);
	}

	/// Answers storage reads from a fixed set of values.
	struct Stored(BTreeMap<Vec<u8>, Vec<u8>>);

	impl Transport for Stored {
		fn storage_many(&self, keys: &[Vec<u8>], _at: [u8; 32]) -> Result<Vec<Option<Vec<u8>>>, String> {
			Ok(keys.iter().map(|k| self.0.get(k).cloned()).collect())
		}
		fn evm_view(&self, _to: [u8; 20], _data: &[u8], _at: [u8; 32]) -> Result<Vec<u8>, String> {
			Err("no EVM".into())
		}
		fn storage_keys(&self, _prefix: &[u8], _at: [u8; 32]) -> Result<Vec<Vec<u8>>, String> {
			Ok(vec![])
		}
		fn block_number(&self, _at: [u8; 32]) -> Result<u32, String> {
			Ok(0)
		}
	}

	#[test]
	fn origins_should_keep_only_assets_from_other_chains_when_registry_is_read() {
		let t = Stored(BTreeMap::from([
			(asset_location_key(19), hex::decode(WBTC).unwrap()),
			(asset_location_key(222), hex::decode(HOLLAR).unwrap()),
		]));
		let (wbtc, hollar, unregistered) = ([19; 20], [222; 20], [7; 20]);

		let found = origins(&t, &[(wbtc, 19), (hollar, 222), (unregistered, 7)], H256::zero());

		assert_eq!(found.keys().collect::<Vec<_>>(), vec![&wbtc]);
	}
}
