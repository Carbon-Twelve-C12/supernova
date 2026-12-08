/// Transaction weight calculations for fee estimation
use serde::{Deserialize, Serialize};

/// Weight units for transactions (in weight units, not bytes)
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Weight(u64);

impl Weight {
    /// Create a new weight
    pub const fn new(weight: u64) -> Self {
        Self(weight)
    }

    /// Get the weight value
    pub const fn value(&self) -> u64 {
        self.0
    }

    /// Create weight from virtual bytes (vbytes)
    pub const fn from_vb(vbytes: u64) -> Self {
        Self(vbytes.saturating_mul(4))
    }

    /// Convert to virtual bytes (vbytes)
    pub const fn to_vb(&self) -> u64 {
        self.0.saturating_add(3) / 4 // Round up without overflow
    }

    /// Add two weights (saturating)
    pub const fn add(&self, other: Weight) -> Self {
        Self(self.0.saturating_add(other.0))
    }

    /// Subtract weight (saturating)
    pub const fn saturating_sub(&self, other: Weight) -> Self {
        Self(self.0.saturating_sub(other.0))
    }
}

impl Default for Weight {
    fn default() -> Self {
        Self::new(0)
    }
}

impl std::ops::Add for Weight {
    type Output = Self;

    fn add(self, rhs: Self) -> Self::Output {
        Self(self.0.saturating_add(rhs.0))
    }
}

impl std::ops::Sub for Weight {
    type Output = Self;

    fn sub(self, rhs: Self) -> Self::Output {
        Self(self.0.saturating_sub(rhs.0))
    }
}

/// Transaction weight calculator
pub struct WeightCalculator;

/// Maximum consensus block weight in weight units (16,000,000 WU = 4 MiB base * 4).
/// Under the 4:1 post-quantum witness discount, this preserves a strict 4 MiB base
/// limit while allowing ~4x more ML-DSA/SLH-DSA witnesses per block.
pub const MAX_BLOCK_WEIGHT: u64 = 16_000_000;

/// Witness discount factor: non-witness bytes weigh 4 WU, witness bytes weigh 1 WU.
pub const WITNESS_SCALE_FACTOR: u64 = 4;

impl WeightCalculator {
    /// Base transaction weight (version + locktime)
    pub const BASE_TX_WEIGHT: Weight = Weight::new(4 * (4 + 4));

    /// Weight per input (without witness data)
    pub const INPUT_WEIGHT: Weight = Weight::new(4 * (32 + 4 + 1 + 4)); // txid + vout + script_len + sequence

    /// Weight per output
    pub const OUTPUT_WEIGHT: Weight = Weight::new(4 * (8 + 1)); // value + script_len

    /// Calculate BIP-141 / SegWit-style transaction weight from base (non-witness)
    /// byte length and witness byte length: `base_bytes * 4 + witness_bytes`.
    pub const fn from_base_and_witness(base_bytes: usize, witness_bytes: usize) -> Weight {
        Weight::new(
            (base_bytes as u64)
                .saturating_mul(WITNESS_SCALE_FACTOR)
                .saturating_add(witness_bytes as u64),
        )
    }

    /// Calculate weight for a NIST FIPS 204 ML-DSA-65 (`v0`) witness input.
    /// Base input (41 bytes * 4 = 164 WU) + witness (1952B pk + 3309B sig = 5261 WU).
    pub const fn mldsa65_input_weight() -> Weight {
        Self::from_base_and_witness(41, 1952 + 3309)
    }

    /// Calculate weight for a NIST FIPS 204 ML-DSA-87 (`v1`) witness input.
    /// Base input (41 bytes * 4 = 164 WU) + witness (2592B pk + 4627B sig = 7219 WU).
    pub const fn mldsa87_input_weight() -> Weight {
        Self::from_base_and_witness(41, 2592 + 4627)
    }

    /// Calculate weight for a NIST FIPS 205 SLH-DSA-SHAKE-256s (`v2` Cold Vault) witness input.
    /// Base input (41 bytes * 4 = 164 WU) + witness (64B pk + 29792B sig = 29856 WU).
    pub const fn slhdsa256s_vault_input_weight() -> Weight {
        Self::from_base_and_witness(41, 64 + 29792)
    }

    /// Calculate weight for a versioned post-quantum output (`v0`/`v1`/`v2`: 34-byte script).
    pub const fn versioned_pq_output_weight() -> Weight {
        Weight::new(WITNESS_SCALE_FACTOR * (8 + 1 + 34))
    }

    /// Calculate weight for a P2PKH input (with signature)
    pub fn p2pkh_input_weight() -> Weight {
        // Input base + script sig (approximately 107 bytes)
        Weight::new(4 * (32 + 4 + 1 + 107 + 4))
    }

    /// Calculate weight for a P2WPKH input
    pub fn p2wpkh_input_weight() -> Weight {
        // Input base (no script sig) + witness data
        Weight::new(4 * (32 + 4 + 1 + 4) + (1 + 73 + 34))
    }

    /// Calculate weight for a P2PKH output
    pub fn p2pkh_output_weight() -> Weight {
        Weight::new(4 * (8 + 1 + 25)) // value + script_len + script
    }

    /// Calculate weight for a P2WPKH output
    pub fn p2wpkh_output_weight() -> Weight {
        Weight::new(4 * (8 + 1 + 22)) // value + script_len + script
    }

    /// Estimate transaction weight
    pub fn estimate_weight(inputs: usize, outputs: usize, is_segwit: bool) -> Weight {
        let mut weight = Self::BASE_TX_WEIGHT;

        // Add input weights
        for _ in 0..inputs {
            weight = weight
                + if is_segwit {
                    Self::p2wpkh_input_weight()
                } else {
                    Self::p2pkh_input_weight()
                };
        }

        // Add output weights
        for _ in 0..outputs {
            weight = weight
                + if is_segwit {
                    Self::p2wpkh_output_weight()
                } else {
                    Self::p2pkh_output_weight()
                };
        }

        // Add varint for input/output counts
        weight = weight + Weight::new(4 * 2); // Assuming single byte varints

        weight
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_weight_conversion() {
        let weight = Weight::from_vb(250);
        assert_eq!(weight.value(), 1000);
        assert_eq!(weight.to_vb(), 250);

        let weight = Weight::new(1001);
        assert_eq!(weight.to_vb(), 251); // Rounds up
    }

    #[test]
    fn test_weight_estimation() {
        // 1 input, 2 outputs, non-segwit
        let weight = WeightCalculator::estimate_weight(1, 2, false);
        assert!(weight.value() > 0);

        // Segwit should be lighter
        let segwit_weight = WeightCalculator::estimate_weight(1, 2, true);
        assert!(segwit_weight.value() < weight.value());
    }
}
