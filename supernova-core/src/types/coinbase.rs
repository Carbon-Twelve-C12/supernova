use crate::types::transaction::{Transaction, TransactionInput, TransactionOutput};

/// Minimum allowed length (in bytes) of a non-genesis coinbase `signature_script` (BIP-34).
pub const MIN_COINBASE_SCRIPT_LEN: usize = 2;

/// Maximum allowed length (in bytes) of a non-genesis coinbase `signature_script` (BIP-34).
pub const MAX_COINBASE_SCRIPT_LEN: usize = 100;

/// Encode a block height using Supernova's canonical minimal BIP-34 little-endian push format:
/// `[len: 1..=8][le_bytes...]`, where height `0` encodes as `[0x01, 0x00]` and every `height > 0`
/// uses the fewest little-endian bytes with no trailing zero byte.
pub fn encode_height(height: u64) -> Vec<u8> {
    if height == 0 {
        return vec![0x01, 0x00];
    }
    let le = height.to_le_bytes();
    let len = 8 - (height.leading_zeros() / 8) as usize;
    let mut out = Vec::with_capacity(1 + len);
    out.push(len as u8);
    out.extend_from_slice(&le[..len]);
    out
}

/// Coinbase transaction builder
pub struct CoinbaseBuilder {
    /// Block height
    height: u64,
    /// Extra nonce
    extra_nonce: u64,
    /// Coinbase message
    message: Vec<u8>,
}

impl CoinbaseBuilder {
    /// Create a new coinbase builder
    pub fn new(height: u64) -> Self {
        Self {
            height,
            extra_nonce: 0,
            message: Vec::new(),
        }
    }

    /// Set the extra nonce
    pub fn with_extra_nonce(mut self, extra_nonce: u64) -> Self {
        self.extra_nonce = extra_nonce;
        self
    }

    /// Set the coinbase message
    pub fn with_message(mut self, message: Vec<u8>) -> Self {
        self.message = message;
        self
    }

    /// Build the coinbase transaction
    pub fn build(self, reward: u64, recipient_script: Vec<u8>) -> Transaction {
        // Canonical BIP-34 block height prefix
        let mut script_sig = encode_height(self.height);

        // Add extra nonce
        script_sig.push(0x08); // Push 8 bytes
        script_sig.extend_from_slice(&self.extra_nonce.to_le_bytes());

        // Add message if any, respecting MAX_COINBASE_SCRIPT_LEN
        if !self.message.is_empty() && script_sig.len() + 1 < MAX_COINBASE_SCRIPT_LEN {
            let max_msg = MAX_COINBASE_SCRIPT_LEN - script_sig.len() - 1;
            let msg_len = self.message.len().min(max_msg);
            script_sig.push(msg_len as u8);
            script_sig.extend_from_slice(&self.message[..msg_len]);
        }

        // Create coinbase input using the proper constructor
        let coinbase_input = TransactionInput::new(
            [0u8; 32],  // Null txid for coinbase
            0xFFFFFFFF, // Null output index
            script_sig, 0xFFFFFFFF, // Sequence
        );

        // Create output using the proper constructor
        let output = TransactionOutput::new(reward, recipient_script);

        // Create transaction using the proper constructor
        Transaction::new(
            2, // version
            vec![coinbase_input],
            vec![output],
            0, // lock_time
        )
    }
}

/// Check if a transaction is a coinbase transaction
pub fn is_coinbase(tx: &Transaction) -> bool {
    let inputs = tx.inputs();
    inputs.len() == 1
        && inputs[0].prev_tx_hash() == [0u8; 32]
        && inputs[0].prev_output_index() == 0xFFFFFFFF
}

/// Extract block height from a coinbase transaction (canonical BIP-34 encoding).
///
/// Enforces:
/// - `tx` is a coinbase transaction,
/// - `MIN_COINBASE_SCRIPT_LEN <= script_sig.len() <= MAX_COINBASE_SCRIPT_LEN` (`2..=100` bytes),
/// - `script_sig[0]` is a length byte in `1..=8` with at least `1 + len` bytes present,
/// - minimal little-endian encoding (no trailing zero byte when `len > 1`).
pub fn extract_height(tx: &Transaction) -> Option<u64> {
    if !is_coinbase(tx) {
        return None;
    }

    let script_sig = tx.inputs()[0].script_sig();
    if !(MIN_COINBASE_SCRIPT_LEN..=MAX_COINBASE_SCRIPT_LEN).contains(&script_sig.len()) {
        return None;
    }

    let height_len = script_sig[0] as usize;
    if !(1..=8).contains(&height_len) || script_sig.len() < height_len + 1 {
        return None;
    }

    // Reject non-minimal encodings with trailing zero bytes (e.g. `[0x02, 0x01, 0x00]`).
    if height_len > 1 && script_sig[height_len] == 0 {
        return None;
    }

    let mut height_bytes = [0u8; 8];
    height_bytes[..height_len].copy_from_slice(&script_sig[1..height_len + 1]);

    Some(u64::from_le_bytes(height_bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_coinbase_builder() {
        let coinbase = CoinbaseBuilder::new(123456)
            .with_extra_nonce(42)
            .with_message(b"Hello, Supernova!".to_vec())
            .build(5000000000, vec![0x76, 0xa9, 0x14]); // P2PKH script prefix

        assert!(is_coinbase(&coinbase));
        assert_eq!(coinbase.outputs()[0].value(), 5000000000);
        assert_eq!(extract_height(&coinbase), Some(123456));
    }

    #[test]
    fn test_height_extraction_full_range_and_canon() {
        for height in [
            0u64,
            1,
            16,
            255,
            256,
            65_535,
            65_536,
            123_456,
            16_777_216, // previously truncated by 3-byte encoding
            u32::MAX as u64,
            u64::MAX,
        ] {
            let coinbase = CoinbaseBuilder::new(height).build(5_000_000_000, vec![]);
            assert_eq!(extract_height(&coinbase), Some(height), "height={height}");
        }

        // Non-minimal encoding (trailing 0 byte) must be rejected.
        let non_minimal = Transaction::new(
            2,
            vec![TransactionInput::new_coinbase(vec![0x02, 0x01, 0x00])],
            vec![TransactionOutput::new(5_000_000_000, vec![])],
            0,
        );
        assert_eq!(extract_height(&non_minimal), None);

        // Too-short (<2) and oversized (>100) scripts must be rejected.
        let too_short = Transaction::new(
            2,
            vec![TransactionInput::new_coinbase(vec![0x01])],
            vec![TransactionOutput::new(5_000_000_000, vec![])],
            0,
        );
        assert_eq!(extract_height(&too_short), None);

        let mut too_long_script = encode_height(5);
        too_long_script.resize(MAX_COINBASE_SCRIPT_LEN + 1, b'x');
        let too_long = Transaction::new(
            2,
            vec![TransactionInput::new_coinbase(too_long_script)],
            vec![TransactionOutput::new(5_000_000_000, vec![])],
            0,
        );
        assert_eq!(extract_height(&too_long), None);
    }
}
