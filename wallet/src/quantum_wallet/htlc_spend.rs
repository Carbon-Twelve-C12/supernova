//! Building spends of consensus `v4` SHA-256 HTLC outputs (Claim and Refund paths)
//! and extracting revealed 32-byte preimages from confirmed claim transactions.
//!
//! All production paths are strictly panic-free (`ADR-0009`).

use supernova_core::consensus::capabilities::NetworkProfile;
use supernova_core::types::transaction::{
    SignatureSchemeType, Transaction, TransactionInput, TransactionOutput,
};
use supernova_core::types::witness_program::{
    htlc_claim_sighash, htlc_refund_sighash, htlc_sha256_hashlock, htlc_v4_commitment,
    pq_pubkey_commitment, HtlcSpendPath, HtlcSpendWitness, OutputDescriptor, WitnessVersion,
};

use super::keystore::{KeyPair, KeyScheme};
use super::transaction_builder::TransactionError;

const MIN_FEE: u64 = 10_000;
const DUST: u64 = 546;

/// An on-chain `v4` SHA-256 HTLC output to claim or refund.
#[derive(Debug, Clone)]
pub struct HtlcCoin {
    pub txid: [u8; 32],
    pub vout: u32,
    pub value: u64,
    pub confirm_height: u64,
}

/// Which authorization branch of a `v4` SHA-256 HTLC is being exercised.
#[derive(Debug, Clone, Copy)]
pub enum HtlcSpendMode {
    /// Immediate claim by revealing the 32-byte preimage whose SHA-256 matches the hashlock.
    Claim {
        preimage: [u8; 32],
        refund_pubkey_hash: [u8; 32],
    },
    /// Post-timeout refund after `utxo_confirm_height + refund_delay_blocks`.
    Refund {
        hashlock: [u8; 32],
        claim_pubkey_hash: [u8; 32],
    },
}

/// Parameters required to sign a `v4` SHA-256 HTLC claim or refund transaction.
pub struct HtlcSigner<'a> {
    pub network: NetworkProfile,
    pub descriptor: &'a OutputDescriptor,
    pub signer_key: &'a KeyPair,
    pub mode: HtlcSpendMode,
}

/// A signed `v4` HTLC spend transaction and the fee it pays.
#[derive(Debug, Clone)]
pub struct HtlcSpend {
    pub transaction: Transaction,
    pub fee: u64,
}

impl HtlcSigner<'_> {
    fn scheme_and_level(&self) -> (SignatureSchemeType, u8, usize) {
        match self.signer_key.scheme {
            KeyScheme::MlDsa65 => (SignatureSchemeType::Dilithium, 3, fips204::ml_dsa_65::SIG_LEN),
            KeyScheme::MlDsa87 => (SignatureSchemeType::Dilithium, 5, fips204::ml_dsa_87::SIG_LEN),
            KeyScheme::SlhDsa256sColdVault => (
                SignatureSchemeType::SlhDsaVault,
                5,
                fips205::slh_dsa_shake_256s::SIG_LEN,
            ),
        }
    }

    /// Verify locally before signing that the signer key + preimage/hashlock + counterparty
    /// key hash match the `v4` HTLC output descriptor's immutable commitment.
    fn verify_commitment_match(&self) -> Result<(), TransactionError> {
        if self.descriptor.version != WitnessVersion::V4Htlc {
            return Err(TransactionError::ValidationError(format!(
                "Expected v4 HTLC descriptor, got {:?}",
                self.descriptor.version
            )));
        }
        let expected = self.descriptor.htlc_commitment_bytes().ok_or_else(|| {
            TransactionError::ValidationError("Malformed v4 HTLC descriptor".to_string())
        })?;
        let signer_pk_hash = pq_pubkey_commitment(&self.signer_key.public_key);
        let actual = match self.mode {
            HtlcSpendMode::Claim {
                preimage,
                refund_pubkey_hash,
            } => {
                let hashlock = htlc_sha256_hashlock(&preimage);
                htlc_v4_commitment(&hashlock, &signer_pk_hash, &refund_pubkey_hash)
            }
            HtlcSpendMode::Refund {
                hashlock,
                claim_pubkey_hash,
            } => htlc_v4_commitment(&hashlock, &claim_pubkey_hash, &signer_pk_hash),
        };
        if actual != expected {
            return Err(TransactionError::ValidationError(
                "HTLC commitment mismatch: check preimage/hashlock, signer key, and counterparty pubkey hash".to_string(),
            ));
        }
        Ok(())
    }

    fn attach(
        &self,
        tx: &mut Transaction,
        coins: &[HtlcCoin],
        signature: &[u8],
    ) -> Result<(), TransactionError> {
        let (scheme, level, _) = self.scheme_and_level();
        for (input, coin) in tx.inputs_mut().iter_mut().zip(coins) {
            let path = match self.mode {
                HtlcSpendMode::Claim {
                    preimage,
                    refund_pubkey_hash,
                } => HtlcSpendPath::Claim {
                    preimage,
                    refund_pubkey_hash,
                },
                HtlcSpendMode::Refund {
                    hashlock,
                    claim_pubkey_hash,
                } => HtlcSpendPath::Refund {
                    hashlock,
                    claim_pubkey_hash,
                    utxo_confirm_height: coin.confirm_height,
                },
            };
            let witness = HtlcSpendWitness {
                path,
                signer_pubkey: self.signer_key.public_key.clone(),
                signer_scheme: scheme,
                signer_security_level: level,
                signature: signature.to_vec(),
            };
            let encoded = witness
                .encode()
                .map_err(|e| TransactionError::SigningError(e.to_string()))?;
            input.set_witness(vec![encoded]);
        }
        Ok(())
    }

    fn unsigned(&self, coins: &[HtlcCoin], value: u64, destination: &[u8]) -> Transaction {
        let inputs = coins
            .iter()
            .map(|c| TransactionInput::new(c.txid, c.vout, vec![], 0xffff_ffff))
            .collect();
        let outputs = vec![TransactionOutput::new(value, destination.to_vec())];
        Transaction::new(2, inputs, outputs, 0)
    }

    fn measure_vbytes(
        &self,
        coins: &[HtlcCoin],
        destination: &[u8],
    ) -> Result<u64, TransactionError> {
        let (_, _, sig_len) = self.scheme_and_level();
        let mut tx = self.unsigned(coins, 0, destination);
        self.attach(&mut tx, coins, &vec![0u8; sig_len])?;
        Ok(tx.vbytes())
    }
}

/// Build and sign a single `v4` SHA-256 HTLC claim or refund transaction moving `coins`
/// to `destination` at `fee_rate` base units per vbyte.
pub fn build_htlc_spend(
    coins: Vec<HtlcCoin>,
    signer: &HtlcSigner<'_>,
    destination: &[u8],
    fee_rate: u64,
) -> Result<HtlcSpend, TransactionError> {
    if coins.is_empty() {
        return Err(TransactionError::NoUtxos);
    }
    signer.verify_commitment_match()?;

    let total = coins
        .iter()
        .try_fold(0u64, |acc, c| acc.checked_add(c.value))
        .ok_or_else(|| TransactionError::InvalidAmount("HTLC input sum overflow".into()))?;
    let vbytes = signer.measure_vbytes(&coins, destination)?;
    let fee = vbytes.saturating_mul(fee_rate).max(MIN_FEE);
    let value = total.checked_sub(fee).filter(|&v| v >= DUST).ok_or(
        TransactionError::InsufficientFunds {
            needed: fee.saturating_add(DUST),
            available: total,
        },
    )?;

    let mut transaction = signer.unsigned(&coins, value, destination);
    let htlc_script = signer.descriptor.to_script_pubkey();
    let spent: Vec<TransactionOutput> = coins
        .iter()
        .map(|c| TransactionOutput::new(c.value, htlc_script.clone()))
        .collect();
    let tx_sighash = transaction
        .signature_hash(signer.network, &spent)
        .map_err(|e| TransactionError::SigningError(e.to_string()))?;
    let digest = match signer.mode {
        HtlcSpendMode::Claim { preimage, .. } => htlc_claim_sighash(&tx_sighash, &preimage),
        HtlcSpendMode::Refund { hashlock, .. } => htlc_refund_sighash(&tx_sighash, &hashlock),
    };
    let signature = signer
        .signer_key
        .sign(&digest)
        .map_err(|e| TransactionError::SigningError(e.to_string()))?;
    signer.attach(&mut transaction, &coins, &signature)?;

    Ok(HtlcSpend { transaction, fee })
}

/// Extract all 32-byte SHA-256 preimages revealed by `v4` HTLC `Claim` witnesses in a
/// serialized Supernova transaction.
pub fn extract_htlc_preimages_from_raw_tx(raw_tx: &[u8]) -> Result<Vec<[u8; 32]>, TransactionError> {
    use bincode::Options;
    let tx: Transaction = bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .allow_trailing_bytes()
        .with_limit(supernova_core::types::block::MAX_BLOCK_SIZE as u64)
        .deserialize(raw_tx)
        .map_err(|e| TransactionError::ValidationError(format!("invalid transaction: {}", e)))?;

    let mut preimages = Vec::new();
    for input in tx.inputs() {
        for item in input.witness() {
            if let Some(preimage) = HtlcSpendWitness::extract_claimed_preimage(item) {
                if !preimages.contains(&preimage) {
                    preimages.push(preimage);
                }
            }
        }
    }
    Ok(preimages)
}

/// Minimum asymmetric timelock safety margin: `T_btc >= T_snv + 6 hours`.
pub const MIN_TIMELOCK_SAFETY_MARGIN_SECS: u64 = 6 * 3600;
/// Default Supernova `v4` HTLC refund timeout (12 hours = 288 blocks at 150s/block).
pub const DEFAULT_SNV_TIMEOUT_SECS: u64 = 12 * 3600;
/// Default Bitcoin P2WSH HTLC CLTV refund timeout (24 hours).
pub const DEFAULT_BTC_TIMEOUT_SECS: u64 = 24 * 3600;
/// Base units per BTC or SNV (`10^8`).
pub const SATS_PER_BTC: u64 = 100_000_000;

/// Build the canonical Bitcoin P2WSH HTLC redeem script compatible with Bitcoin Core,
/// Sparrow, Electrum, Ledger, and Trezor:
/// `OP_IF OP_SIZE 0x20 OP_EQUALVERIFY OP_SHA256 <hashlock> OP_EQUALVERIFY <maker_pk> OP_CHECKSIG
///  OP_ELSE <locktime> OP_CHECKLOCKTIMEVERIFY OP_DROP <user_pk> OP_CHECKSIG OP_ENDIF`
pub fn build_bitcoin_p2wsh_htlc_script(
    hash_lock: &[u8; 32],
    maker_btc_pubkey: &[u8],
    user_btc_refund_pubkey: &[u8],
    btc_refund_timeout: u64,
) -> Result<(Vec<u8>, [u8; 32]), TransactionError> {
    use sha2::{Digest, Sha256};

    if maker_btc_pubkey.len() != 33 || user_btc_refund_pubkey.len() != 33 {
        return Err(TransactionError::ValidationError(
            "Bitcoin HTLC requires 33-byte compressed secp256k1 public keys".to_string(),
        ));
    }

    let mut locktime_bytes = Vec::with_capacity(8);
    let mut v = btc_refund_timeout;
    while v > 0 {
        locktime_bytes.push((v & 0xff) as u8);
        v >>= 8;
    }
    if locktime_bytes.last().is_some_and(|&b| (b & 0x80) != 0) {
        locktime_bytes.push(0x00);
    }

    let mut script = Vec::with_capacity(124);
    script.push(0x63); // OP_IF
    script.push(0x82); // OP_SIZE
    script.push(0x01); // PUSH 1 byte
    script.push(0x20); // 32 bytes (matches Supernova [u8; 32] preimage)
    script.push(0x88); // OP_EQUALVERIFY
    script.push(0xa8); // OP_SHA256
    script.push(0x20); // PUSH 32 bytes
    script.extend_from_slice(hash_lock);
    script.push(0x88); // OP_EQUALVERIFY
    script.push(0x21); // PUSH 33 bytes
    script.extend_from_slice(maker_btc_pubkey);
    script.push(0xac); // OP_CHECKSIG
    script.push(0x67); // OP_ELSE
    script.push(locktime_bytes.len() as u8);
    script.extend_from_slice(&locktime_bytes);
    script.push(0xb1); // OP_CHECKLOCKTIMEVERIFY
    script.push(0x75); // OP_DROP
    script.push(0x21); // PUSH 33 bytes
    script.extend_from_slice(user_btc_refund_pubkey);
    script.push(0xac); // OP_CHECKSIG
    script.push(0x68); // OP_ENDIF

    let digest = Sha256::digest(&script);
    let mut witness_script_hash = [0u8; 32];
    witness_script_hash.copy_from_slice(&digest);
    Ok((script, witness_script_hash))
}

/// Encode a Bitcoin BIP-173 SegWit v0 P2WSH Bech32 address (`bc1q...`, `tb1q...`, or `bcrt1q...`).
pub fn encode_bitcoin_p2wsh_address(
    hrp: &str,
    witness_script_hash: &[u8; 32],
) -> Result<String, TransactionError> {
    use bech32::{ToBase32, Variant};
    let mut data = Vec::with_capacity(53);
    data.push(
        bech32::u5::try_from_u8(0)
            .map_err(|e| TransactionError::ValidationError(e.to_string()))?,
    );
    data.extend_from_slice(&witness_script_hash.to_base32());
    bech32::encode(hrp, data, Variant::Bech32)
        .map_err(|e| TransactionError::ValidationError(format!("Bitcoin Bech32 encode error: {e}")))
}

/// Build a Bitcoin P2WSH HTLC deposit address, redeem script, script hash, and BIP-21 payment URI.
pub fn build_bitcoin_p2wsh_funding_uri(
    btc_hrp: &str,
    hash_lock: &[u8; 32],
    maker_btc_pubkey: &[u8],
    user_btc_refund_pubkey: &[u8],
    btc_refund_timeout: u64,
    btc_amount_sats: u64,
) -> Result<(String, Vec<u8>, [u8; 32], String), TransactionError> {
    let (redeem_script, script_hash) = build_bitcoin_p2wsh_htlc_script(
        hash_lock,
        maker_btc_pubkey,
        user_btc_refund_pubkey,
        btc_refund_timeout,
    )?;
    let btc_address = encode_bitcoin_p2wsh_address(btc_hrp, &script_hash)?;
    let btc_whole = btc_amount_sats / SATS_PER_BTC;
    let btc_frac = btc_amount_sats % SATS_PER_BTC;
    let uri = format!(
        "bitcoin:{}?amount={}.{:08}&label=Supernova%20PQ%20Migration",
        btc_address, btc_whole, btc_frac
    );
    Ok((btc_address, redeem_script, script_hash, uri))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_keys() -> (KeyPair, KeyPair) {
        let claimer =
            KeyPair::from_seed_with_hrp(&[0x11; 32], KeyScheme::MlDsa87, None, None, "rnova")
                .unwrap();
        let refunder =
            KeyPair::from_seed_with_hrp(&[0x22; 32], KeyScheme::MlDsa65, None, None, "rnova")
                .unwrap();
        (claimer, refunder)
    }

    #[test]
    fn htlc_claim_and_refund_pass_consensus_and_extract_preimage() {
        let (claimer, refunder) = test_keys();
        let preimage = [0x42u8; 32];
        let hashlock = htlc_sha256_hashlock(&preimage);
        let delay = 6u32;
        let confirm_height = 100u64;

        let desc = OutputDescriptor::p2pq_htlc_sha256_from_pubkeys(
            delay,
            hashlock,
            &claimer.public_key,
            &refunder.public_key,
        )
        .unwrap();
        let dest = claimer.address.to_script_pubkey();
        let htlc_prevout = TransactionOutput::new(500_000_000, desc.to_script_pubkey());
        let coin = HtlcCoin {
            txid: [0xaa; 32],
            vout: 0,
            value: 500_000_000,
            confirm_height,
        };
        let lookup = |txid: &[u8; 32], vout: u32| {
            if *txid == [0xaa; 32] && vout == 0 {
                Some((htlc_prevout.clone(), Some(confirm_height)))
            } else {
                None
            }
        };

        // 1. Claim succeeds immediately at confirm_height and reveals preimage on wire
        let claim_signer = HtlcSigner {
            network: NetworkProfile::Regtest,
            descriptor: &desc,
            signer_key: &claimer,
            mode: HtlcSpendMode::Claim {
                preimage,
                refund_pubkey_hash: pq_pubkey_commitment(&refunder.public_key),
            },
        };
        let claim = build_htlc_spend(vec![coin.clone()], &claim_signer, &dest, 1_000).unwrap();
        assert!(claim.transaction.check_authorization_format().is_ok());
        assert!(claim
            .transaction
            .verify_authorization_with_heights(NetworkProfile::Regtest, confirm_height, lookup)
            .is_ok());
        assert_eq!(claim.fee, claim.transaction.vbytes() * 1_000);

        let raw = bincode::serialize(&claim.transaction).unwrap();
        assert_eq!(extract_htlc_preimages_from_raw_tx(&raw).unwrap(), vec![preimage]);

        // 2. Wrong preimage rejected before signing
        let bad_signer = HtlcSigner {
            network: NetworkProfile::Regtest,
            descriptor: &desc,
            signer_key: &claimer,
            mode: HtlcSpendMode::Claim {
                preimage: [0x99; 32],
                refund_pubkey_hash: pq_pubkey_commitment(&refunder.public_key),
            },
        };
        assert!(build_htlc_spend(vec![coin.clone()], &bad_signer, &dest, 1_000).is_err());

        // 3. Refund fails before delay, succeeds at confirm_height + delay
        let refund_signer = HtlcSigner {
            network: NetworkProfile::Regtest,
            descriptor: &desc,
            signer_key: &refunder,
            mode: HtlcSpendMode::Refund {
                hashlock,
                claim_pubkey_hash: pq_pubkey_commitment(&claimer.public_key),
            },
        };
        let refund = build_htlc_spend(vec![coin], &refund_signer, &dest, 1_000).unwrap();
        assert!(refund.transaction.check_authorization_format().is_ok());
        assert!(refund
            .transaction
            .verify_authorization_with_heights(
                NetworkProfile::Regtest,
                confirm_height + u64::from(delay) - 1,
                lookup,
            )
            .is_err());
        assert!(refund
            .transaction
            .verify_authorization_with_heights(
                NetworkProfile::Regtest,
                confirm_height + u64::from(delay),
                lookup,
            )
            .is_ok());
        let raw_refund = bincode::serialize(&refund.transaction).unwrap();
        assert!(extract_htlc_preimages_from_raw_tx(&raw_refund).unwrap().is_empty());
    }
}
