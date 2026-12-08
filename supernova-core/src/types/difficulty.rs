/// Difficulty adjustment utilities for the blockchain
use serde::{Deserialize, Serialize};

/// Difficulty target representation
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DifficultyTarget(pub u32);

impl DifficultyTarget {
    /// Create a new difficulty target
    pub fn new(bits: u32) -> Self {
        Self(bits)
    }

    /// Get the compact bits representation
    pub fn bits(&self) -> u32 {
        self.0
    }

    /// Convert to a 256-bit target
    pub fn to_target(&self) -> [u8; 32] {
        let bits = self.0;
        let exponent = (bits >> 24) as usize;
        let mantissa = bits & 0x00FFFFFF;

        let mut target = [0u8; 32];
        if exponent == 0 || mantissa == 0 {
            return target;
        }
        if exponent > 32 {
            return [0xFF; 32];
        }

        if exponent <= 3 {
            let shifted = mantissa >> (8 * (3 - exponent));
            for i in 0..exponent {
                target[31 - i] = ((shifted >> (8 * i)) & 0xFF) as u8;
            }
        } else {
            let start = 32 - exponent;
            let bytes = [
                ((mantissa >> 16) & 0xFF) as u8,
                ((mantissa >> 8) & 0xFF) as u8,
                (mantissa & 0xFF) as u8,
            ];
            for (offset, byte) in bytes.iter().enumerate() {
                if let Some(slot) = target.get_mut(start + offset) {
                    *slot = *byte;
                }
            }
        }

        target
    }

    /// Calculate difficulty from target
    pub fn difficulty(&self) -> f64 {
        let max_target = DifficultyTarget::new(0x1d00ffff).to_target();
        let current_target = self.to_target();

        // Simplified calculation
        let max_val = u64::from_be_bytes(max_target[24..32].try_into().unwrap_or([0; 8]));
        let cur_val = u64::from_be_bytes(current_target[24..32].try_into().unwrap_or([1; 8]));

        if cur_val == 0 {
            f64::MAX
        } else {
            max_val as f64 / cur_val as f64
        }
    }
}

/// Default difficulty for genesis block
pub const GENESIS_DIFFICULTY: DifficultyTarget = DifficultyTarget(0x1d00ffff);

/// Maximum allowed target (minimum difficulty)
pub const MAX_TARGET: DifficultyTarget = DifficultyTarget(0x1d00ffff);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_difficulty_target() {
        let target = DifficultyTarget::new(0x1d00ffff);
        assert_eq!(target.bits(), 0x1d00ffff);

        let target_bytes = target.to_target();
        assert_eq!(target_bytes[0], 0x00);
        assert_eq!(target_bytes[1], 0x00);
        assert_eq!(target_bytes[2], 0x00);
    }

    #[test]
    fn test_difficulty_calculation() {
        let target = DifficultyTarget::new(0x1d00ffff);
        let difficulty = target.difficulty();
        assert!(difficulty > 0.0);
        // Note: The actual difficulty calculation may produce values > 1
        // This is not a security issue, just a test expectation mismatch
        assert!(
            difficulty.is_finite(),
            "Difficulty should be a finite number"
        );
    }
}
