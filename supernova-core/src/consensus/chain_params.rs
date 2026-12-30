//! The consensus parameters that differ between networks, in one place.

use super::capabilities::NetworkProfile;
use super::chainwork::Work;
use super::difficulty_retarget::RetargetParams;

/// Total work of the mainnet chain at the time of the release.
///
/// Raise this in every release (see `docs/RELEASE_PROCESS.md`). A node that has less work
/// than this is still syncing. It then downloads blocks only from a header chain that
/// reaches this work, so nobody can feed a new node a long but cheap chain.
/// Zero until the network has a history to speak of.
const MAINNET_MINIMUM_CHAIN_WORK: u128 = 0;

/// See [`MAINNET_MINIMUM_CHAIN_WORK`].
const TESTNET_MINIMUM_CHAIN_WORK: u128 = 0;

/// Everything a node needs to know about its network to judge a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChainParams {
    /// Network that every signature commits to.
    pub network: NetworkProfile,
    /// Block interval, LWMA window, and easiest permitted difficulty.
    pub retarget: RetargetParams,
    /// Least total work of a chain worth downloading during the initial sync.
    pub minimum_chain_work: Work,
    /// ADR-0012 fair-launch activation floor for Block 1 (`0` = no extra delay).
    /// When non-zero, Block 1 MUST have `header.timestamp >= mining_activation_timestamp`,
    /// allowing signed binaries and Block 0 to be distributed 72 hours before mining opens.
    pub mining_activation_timestamp: u64,
}

impl ChainParams {
    pub fn mainnet() -> Self {
        Self {
            network: NetworkProfile::Mainnet,
            retarget: RetargetParams::mainnet(),
            minimum_chain_work: Work::from(MAINNET_MINIMUM_CHAIN_WORK),
            mining_activation_timestamp: 0,
        }
    }

    pub fn testnet() -> Self {
        Self {
            network: NetworkProfile::Testnet,
            retarget: RetargetParams::testnet(),
            minimum_chain_work: Work::from(TESTNET_MINIMUM_CHAIN_WORK),
            mining_activation_timestamp: 0,
        }
    }

    pub fn regtest() -> Self {
        Self {
            network: NetworkProfile::Regtest,
            retarget: RetargetParams::regtest(),
            minimum_chain_work: Work::zero(),
            mining_activation_timestamp: 0,
        }
    }

    pub fn for_network(network: NetworkProfile) -> Self {
        match network {
            NetworkProfile::Mainnet => Self::mainnet(),
            NetworkProfile::Testnet => Self::testnet(),
            NetworkProfile::Regtest => Self::regtest(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chain_ids_map_to_their_own_network_only() {
        for network in [
            NetworkProfile::Mainnet,
            NetworkProfile::Testnet,
            NetworkProfile::Regtest,
        ] {
            assert_eq!(
                NetworkProfile::from_chain_id(network.id_str()),
                Some(network)
            );
            assert_eq!(ChainParams::for_network(network).network, network);
        }
        assert_eq!(NetworkProfile::from_chain_id("supernova-mainet"), None);
        assert_eq!(NetworkProfile::from_chain_id(""), None);
    }
}
