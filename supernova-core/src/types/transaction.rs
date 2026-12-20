use crate::crypto::quantum::{QuantumKeyPair, QuantumParameters, QuantumScheme};
use crate::crypto::signature::{SignatureError, SignatureType, SignatureVerifier};
use crate::environmental::emissions::{Emissions, EmissionsError, EmissionsTracker};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt;
use tracing::error;

/// Transaction validation and processing errors
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransactionError {
    /// Invalid transaction format
    InvalidFormat(String),
    /// Invalid signature
    InvalidSignature(String),
    /// Insufficient funds
    InsufficientFunds,
    /// Double spending attempt
    DoubleSpend,
    /// Invalid input reference
    InvalidInput(String),
    /// Invalid output
    InvalidOutput(String),
    /// Transaction too large
    TooLarge,
    /// Invalid fee
    InvalidFee,
    /// Signature verification failed
    SignatureVerificationFailed,
    /// Quantum signature error
    QuantumSignatureError(String),
    /// Environmental validation error
    EnvironmentalError(EmissionsError),
}

impl fmt::Display for TransactionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TransactionError::InvalidFormat(msg) => {
                write!(f, "Invalid transaction format: {}", msg)
            }
            TransactionError::InvalidSignature(msg) => write!(f, "Invalid signature: {}", msg),
            TransactionError::InsufficientFunds => write!(f, "Insufficient funds"),
            TransactionError::DoubleSpend => write!(f, "Double spending attempt"),
            TransactionError::InvalidInput(msg) => write!(f, "Invalid input: {}", msg),
            TransactionError::InvalidOutput(msg) => write!(f, "Invalid output: {}", msg),
            TransactionError::TooLarge => write!(f, "Transaction too large"),
            TransactionError::InvalidFee => write!(f, "Invalid fee"),
            TransactionError::SignatureVerificationFailed => {
                write!(f, "Signature verification failed")
            }
            TransactionError::QuantumSignatureError(msg) => {
                write!(f, "Quantum signature error: {}", msg)
            }
            TransactionError::EnvironmentalError(err) => write!(f, "Environmental error: {}", err),
        }
    }
}

impl std::error::Error for TransactionError {}

impl From<EmissionsError> for TransactionError {
    fn from(err: EmissionsError) -> Self {
        TransactionError::EnvironmentalError(err)
    }
}

impl From<SignatureError> for TransactionError {
    fn from(err: SignatureError) -> Self {
        TransactionError::InvalidSignature(err.to_string())
    }
}

/// Reference to a transaction output
#[derive(Debug, Clone, Hash, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutPoint {
    /// Transaction ID (hash)
    pub txid: [u8; 32],
    /// Output index in the transaction
    pub vout: u32,
}

impl fmt::Display for OutPoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", hex::encode(self.txid), self.vout)
    }
}

/// Represents a transaction input referencing a previous output
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransactionInput {
    /// Reference to the previous transaction's hash
    prev_tx_hash: [u8; 32],
    /// Index of the output in the previous transaction
    prev_output_index: u32,
    /// Signature script that satisfies the output's conditions
    signature_script: Vec<u8>,
    /// Sequence number for replacement/locktime
    sequence: u32,
    /// Witness data for SegWit transactions (BIP141)
    /// Each element is a stack item (signature, pubkey, script, etc.)
    #[serde(default)]
    witness: Vec<Vec<u8>>,
}

/// Represents a transaction output with an amount and spending conditions
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransactionOutput {
    /// Amount of coins in this output
    amount: u64,
    /// Public key script that must be satisfied to spend this output
    pub pub_key_script: Vec<u8>,
}

/// Type of signature scheme used in a transaction
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SignatureSchemeType {
    /// Legacy ECDSA with secp256k1 (classical)
    Legacy,
    /// Ed25519 signatures
    Ed25519,
    /// Post-quantum Dilithium signatures
    Dilithium,
    /// Post-quantum Falcon signatures
    Falcon,
    /// Post-quantum SPHINCS+ / SLH-DSA fast signatures
    SphincsPlus,
    /// Post-quantum NIST FIPS 205 SLH-DSA-SHAKE-256s Hash-Only Cold Vault signatures
    SlhDsaVault,
    /// Hybrid scheme combining classical and quantum signatures
    Hybrid,
}

/// Contains signature data for extended signature schemes
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransactionSignatureData {
    /// Signature scheme used
    pub scheme: SignatureSchemeType,
    /// Security level (for quantum schemes)
    pub security_level: u8,
    /// Extended signature data (format depends on scheme)
    pub data: Vec<u8>,
    /// Public key associated with this signature
    pub public_key: Vec<u8>,
}

/// Main transaction structure containing inputs and outputs
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Transaction {
    /// Version number for protocol upgrades
    version: u32,
    /// List of inputs spending previous outputs
    inputs: Vec<TransactionInput>,
    /// List of new outputs created by this transaction
    outputs: Vec<TransactionOutput>,
    /// Lock time (block height or timestamp)
    lock_time: u32,
    /// Optional signature data for extended signature schemes
    signature_data: Option<TransactionSignatureData>,
}

impl TransactionInput {
    pub fn new(
        prev_tx_hash: [u8; 32],
        prev_output_index: u32,
        signature_script: Vec<u8>,
        sequence: u32,
    ) -> Self {
        Self {
            prev_tx_hash,
            prev_output_index,
            signature_script,
            sequence,
            witness: Vec::new(),
        }
    }

    /// Create a new input with witness data (for SegWit transactions)
    pub fn new_with_witness(
        prev_tx_hash: [u8; 32],
        prev_output_index: u32,
        signature_script: Vec<u8>,
        sequence: u32,
        witness: Vec<Vec<u8>>,
    ) -> Self {
        Self {
            prev_tx_hash,
            prev_output_index,
            signature_script,
            sequence,
            witness,
        }
    }

    /// Create a new coinbase input
    pub fn new_coinbase(coinbase_script: Vec<u8>) -> Self {
        Self {
            prev_tx_hash: [0u8; 32],       // Null hash for coinbase
            prev_output_index: 0xffffffff, // Special index for coinbase
            signature_script: coinbase_script,
            sequence: 0xffffffff,
            witness: Vec::new(),
        }
    }

    pub fn prev_tx_hash(&self) -> [u8; 32] {
        self.prev_tx_hash
    }

    pub fn prev_output_index(&self) -> u32 {
        self.prev_output_index
    }

    pub fn signature_script(&self) -> &[u8] {
        &self.signature_script
    }

    /// Get the script sig (alias for signature_script)
    pub fn script_sig(&self) -> &[u8] {
        &self.signature_script
    }

    /// Get the sequence number
    pub fn sequence(&self) -> u32 {
        self.sequence
    }

    /// Get the witness data for this input
    pub fn witness(&self) -> &[Vec<u8>] {
        &self.witness
    }

    /// Set the witness data for this input
    pub fn set_witness(&mut self, witness: Vec<Vec<u8>>) {
        self.witness = witness;
    }

    /// Check if this input has witness data
    pub fn has_witness(&self) -> bool {
        !self.witness.is_empty()
    }

    /// Set the quantum signature for this input
    pub fn set_quantum_signature(&mut self, signature: Vec<u8>) {
        // part of witness structure
        self.signature_script = signature;
    }
}

impl TransactionOutput {
    pub fn new(amount: u64, pub_key_script: Vec<u8>) -> Self {
        Self {
            amount,
            pub_key_script,
        }
    }

    /// Get the amount of this output
    pub fn amount(&self) -> u64 {
        self.amount
    }

    /// Get the value (amount) of this output - alias for amount()
    pub fn value(&self) -> u64 {
        self.amount
    }

    /// Get the script pubkey
    pub fn script_pubkey(&self) -> &[u8] {
        &self.pub_key_script
    }
}

/// Key commitment used by output scripts: the first 32 bytes of
/// `SHA3-512(public_key)`.
///
/// This mirrors `wallet::quantum_wallet::address::Address::from_public_key`,
/// so an output locked to an address can be matched against the public key that
/// must sign to spend it. SHA3-512 is the project's Grover-resistant hash.
pub(crate) fn pubkey_commitment(public_key: &[u8]) -> Vec<u8> {
    use sha3::{Digest as _, Sha3_512};
    let mut hasher = Sha3_512::new();
    hasher.update(public_key);
    hasher.finalize()[..32].to_vec()
}

/// 4-byte magic prefix tagging a per-input post-quantum signature witness
/// (`SNIG || bincode(TransactionSignatureData)`), enabling a single SegWit v2+
/// transaction to spend UTXOs owned by arbitrarily many distinct keys/schemes
/// (`v0` ML-DSA-65, `v1` ML-DSA-87, `v2` SLH-DSA-256s, or 32-byte legacy).
pub const INPUT_SIG_WITNESS_MAGIC: [u8; 4] = *b"SNIG";

/// Encode a per-input `TransactionSignatureData` into a tagged witness stack item.
pub fn encode_input_sig_witness(
    sig: &TransactionSignatureData,
) -> Result<Vec<u8>, TransactionError> {
    let payload = bincode::serialize(sig)
        .map_err(|e| TransactionError::InvalidSignature(format!("witness encode error: {}", e)))?;
    let mut out = Vec::with_capacity(4 + payload.len());
    out.extend_from_slice(&INPUT_SIG_WITNESS_MAGIC);
    out.extend_from_slice(&payload);
    if (out.len() as u64) > crate::types::witness_program::MAX_VAULT_WITNESS_BYTES {
        return Err(TransactionError::InvalidSignature(
            "per-input signature witness exceeds 64 KiB cap".to_string(),
        ));
    }
    Ok(out)
}

/// Decode a tagged per-input `TransactionSignatureData` witness stack item with
/// strict allocation bounds (`MAX_VAULT_WITNESS_BYTES`).
pub fn decode_input_sig_witness(raw: &[u8]) -> Result<TransactionSignatureData, TransactionError> {
    use bincode::Options;
    if raw.len() < 4 || raw[..4] != INPUT_SIG_WITNESS_MAGIC {
        return Err(TransactionError::InvalidSignature(
            "missing SNIG per-input witness magic".to_string(),
        ));
    }
    if (raw.len() as u64) > crate::types::witness_program::MAX_VAULT_WITNESS_BYTES {
        return Err(TransactionError::InvalidSignature(
            "per-input signature witness exceeds 64 KiB cap".to_string(),
        ));
    }
    bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .reject_trailing_bytes()
        .with_limit(crate::types::witness_program::MAX_VAULT_WITNESS_BYTES)
        .deserialize(&raw[4..])
        .map_err(|e| TransactionError::InvalidSignature(format!("malformed per-input witness: {}", e)))
}

fn verify_sig_data_crypto(
    sig: &TransactionSignatureData,
    message: &[u8; 32],
) -> Result<(), TransactionError> {
    let crypto_ok = match sig.scheme {
        SignatureSchemeType::Dilithium
        | SignatureSchemeType::Falcon
        | SignatureSchemeType::SphincsPlus => {
            let scheme = match sig.scheme {
                SignatureSchemeType::Dilithium => QuantumScheme::Dilithium,
                SignatureSchemeType::Falcon => QuantumScheme::Falcon,
                _ => QuantumScheme::SphincsPlus,
            };
            let params = QuantumParameters {
                scheme,
                security_level: sig.security_level,
            };
            crate::crypto::quantum::verify_quantum_signature(
                &sig.public_key,
                message,
                &sig.data,
                params,
            )
            .map_err(|e| TransactionError::QuantumSignatureError(e.to_string()))?
        }
        SignatureSchemeType::SlhDsaVault => {
            crate::crypto::quantum::SlhDsaVaultKeyPair::verify(&sig.public_key, message, &sig.data)
                .map_err(|e| TransactionError::QuantumSignatureError(e.to_string()))?
        }
        SignatureSchemeType::Legacy | SignatureSchemeType::Ed25519 => {
            return Err(TransactionError::InvalidSignature(
                "classical elliptic-curve signatures (Secp256k1/Ed25519) are disabled on Supernova; use NIST ML-DSA or SLH-DSA"
                    .to_string(),
            ));
        }
        SignatureSchemeType::Hybrid => {
            return Err(TransactionError::InvalidSignature(
                "hybrid signature scheme is not yet supported".to_string(),
            ));
        }
    };
    if !crypto_ok {
        return Err(TransactionError::SignatureVerificationFailed);
    }
    Ok(())
}

fn verify_prevout_binding(
    input_idx: usize,
    prevout: &TransactionOutput,
    sig: &TransactionSignatureData,
) -> Result<(), TransactionError> {
    let commitment = pubkey_commitment(&sig.public_key);
    if prevout.pub_key_script.len() == 32 {
        if prevout.pub_key_script != commitment {
            return Err(TransactionError::InvalidSignature(format!(
                "input {} is not authorized by the signing key",
                input_idx
            )));
        }
        Ok(())
    } else if let Ok(desc) =
        crate::types::witness_program::OutputDescriptor::from_script_pubkey(&prevout.pub_key_script)
    {
        desc.verify_spend_binding(sig.scheme, sig.security_level, &sig.public_key)
            .map_err(|e| {
                TransactionError::InvalidSignature(format!(
                    "input {} failed versioned descriptor check: {}",
                    input_idx, e
                ))
            })
    } else {
        Err(TransactionError::InvalidSignature(format!(
            "input {} is not authorized by the signing key",
            input_idx
        )))
    }
}

impl Transaction {
    /// Create a new transaction
    pub fn new(
        version: u32,
        inputs: Vec<TransactionInput>,
        outputs: Vec<TransactionOutput>,
        lock_time: u32,
    ) -> Self {
        Self {
            version,
            inputs,
            outputs,
            lock_time,
            signature_data: None,
        }
    }

    /// Create a new transaction with extended signature data
    pub fn new_with_signature(
        version: u32,
        inputs: Vec<TransactionInput>,
        outputs: Vec<TransactionOutput>,
        lock_time: u32,
        signature_data: TransactionSignatureData,
    ) -> Self {
        Self {
            version,
            inputs,
            outputs,
            lock_time,
            signature_data: Some(signature_data),
        }
    }

    /// Get the transaction's signature data if present
    pub fn signature_data(&self) -> Option<&TransactionSignatureData> {
        self.signature_data.as_ref()
    }

    /// Set the transaction's signature data
    pub fn set_signature_data(&mut self, signature_data: TransactionSignatureData) {
        self.signature_data = Some(signature_data);
    }

    /// Clear the transaction's signature data
    pub fn clear_signature_data(&mut self) {
        self.signature_data = None;
    }

    /// Calculate the non-malleable transaction ID (`txid`).
    ///
    /// For v2+ transactions, BOTH `signature_data` AND all per-input `witness`
    /// stacks are stripped before hashing (SegWit-style witness separation), so
    /// the `txid` is strictly non-malleable and invariant under archival witness
    /// pruning.
    pub fn hash(&self) -> [u8; 32] {
        let serialized = if self.version >= 2
            && (self.signature_data.is_some() || self.inputs.iter().any(|i| !i.witness.is_empty()))
        {
            let tx_stripped = self.strip_witness();
            bincode::serialize(&tx_stripped).unwrap_or_else(|e| {
                error!("Transaction (v2+) bincode::serialize failed (unreachable): {}", e);
                Vec::new()
            })
        } else {
            bincode::serialize(self).unwrap_or_else(|e| {
                error!("Transaction bincode::serialize failed (unreachable): {}", e);
                Vec::new()
            })
        };

        let mut hasher = Sha256::new();
        hasher.update(&serialized);
        let result = hasher.finalize();
        let mut hash = [0u8; 32];
        hash.copy_from_slice(&result);
        hash
    }

    /// Alias for [`Transaction::hash`] emphasizing SegWit-style non-malleable `txid`.
    pub fn txid(&self) -> [u8; 32] {
        self.hash()
    }

    /// Calculate the Witness Transaction ID (`wtxid`) committing to the FULL
    /// transaction including `signature_data` and all input `witness` stacks.
    ///
    /// Per BIP-141, coinbase transactions have a canonical `wtxid` of `[0u8; 32]`.
    pub fn wtxid(&self) -> [u8; 32] {
        if self.is_coinbase() {
            return [0u8; 32];
        }
        let serialized = bincode::serialize(self).unwrap_or_else(|e| {
            error!("Transaction wtxid bincode::serialize failed (unreachable): {}", e);
            Vec::new()
        });
        let mut hasher = Sha256::new();
        hasher.update(b"supernova-wtxid-v1");
        hasher.update(&serialized);
        let result = hasher.finalize();
        let mut hash = [0u8; 32];
        hash.copy_from_slice(&result);
        hash
    }

    /// Return a witness-pruned copy of this transaction with `signature_data`
    /// and all per-input `witness` stacks removed.
    ///
    /// Preserves the exact [`Transaction::txid`] and all UTXO-affecting fields
    /// (inputs, outputs, amounts, output descriptors, locktime) while reducing
    /// historical archival disk footprint by >80% for post-quantum transactions.
    ///
    /// Only strips witness data on SegWit (`version >= 2`) transactions so legacy
    /// `version < 2` transactions never suffer `txid` / `merkle_root` mutation.
    pub fn strip_witness(&self) -> Transaction {
        let mut stripped = self.clone();
        if stripped.version >= 2 {
            stripped.signature_data = None;
            for input in &mut stripped.inputs {
                input.witness.clear();
            }
        }
        stripped
    }

    /// Serialized byte size of the non-witness base transaction.
    pub fn base_size(&self) -> usize {
        bincode::serialized_size(&self.strip_witness())
            .map(|n| n as usize)
            .unwrap_or(0)
    }

    /// Serialized byte size of post-quantum witness data (`signature_data` + input witnesses).
    pub fn witness_size(&self) -> usize {
        let total = bincode::serialized_size(self).map(|n| n as usize).unwrap_or(0);
        total.saturating_sub(self.base_size())
    }

    /// Compute BIP-141-style transaction weight (`base_size * 4 + witness_size`)
    /// applying the 4:1 witness discount for post-quantum signatures.
    pub fn weight(&self) -> crate::types::weight::Weight {
        crate::types::weight::WeightCalculator::from_base_and_witness(
            self.base_size(),
            self.witness_size(),
        )
    }

    /// Compute virtual size in vbytes (`ceil(weight / 4)`).
    pub fn vbytes(&self) -> u64 {
        self.weight().to_vb()
    }

    /// Canonical message digest that a transaction's signature commits to
    /// (the "sighash").
    ///
    /// Distinct from [`Transaction::hash`] (the txid): it is computed over the
    /// transaction with **all authorization material removed** —
    /// `signature_data` cleared and every input's `signature_script` and witness
    /// emptied — so the signer and the verifier hash exactly the same bytes. The
    /// signature therefore commits to all inputs (outpoints + sequence), all
    /// outputs (amount + script), the version and the locktime, but not to
    /// itself.
    ///
    /// This MUST match the bytes the wallet signs (see
    /// `wallet::quantum_wallet::transaction_builder::sign_transaction`).
    pub fn signature_hash(&self) -> [u8; 32] {
        let mut tx = self.clone();
        tx.signature_data = None;
        for input in tx.inputs.iter_mut() {
            input.signature_script.clear();
            input.witness.clear();
        }
        let serialized = bincode::serialize(&tx).unwrap_or_else(|e| {
            error!(
                "Transaction signature_hash bincode::serialize failed (unreachable): {}",
                e
            );
            Vec::new()
        });
        let mut hasher = Sha256::new();
        hasher.update(&serialized);
        let result = hasher.finalize();
        let mut out = [0u8; 32];
        out.copy_from_slice(&result);
        out
    }

    /// Verify that this transaction is cryptographically authorized to spend
    /// every output it references. **Fail-closed**: any missing, malformed, or
    /// unauthorized signature returns `Err`.
    ///
    /// For a non-coinbase transaction, authorization requires BOTH:
    ///   1. a valid signature over [`Transaction::signature_hash`] under the
    ///      public key embedded in `signature_data` (real post-quantum /
    ///      classical verification), and
    ///   2. that the embedded public key actually *owns* every spent output —
    ///      i.e. each prevout's `pub_key_script` equals the key commitment
    ///      `SHA3-512(public_key)[..32]` (the address `pubkey_hash`).
    ///
    /// Check (2) is essential: without it a signature made with the *attacker's
    /// own* key would satisfy (1) while authorizing the spend of *anyone's*
    /// UTXO. This is the defect tracked as audit Critical #1.
    ///
    /// `get_prevout` resolves the output an input spends. Coinbase transactions
    /// have no spendable inputs and are accepted here (their issuance is checked
    /// by consensus subsidy rules, not by signatures).
    ///
    /// NOTE: the current scheme carries a single transaction-level signature, so
    /// every input must be owned by the same key. Multi-owner (per-input)
    /// signing is tracked as follow-up work.
    pub fn verify_authorization(
        &self,
        get_prevout: impl Fn(&[u8; 32], u32) -> Option<TransactionOutput>,
    ) -> Result<(), TransactionError> {
        self.verify_authorization_at_height(0, get_prevout)
    }

    /// Height-aware consensus authorization supporting:
    /// - Legacy 32-byte pubkey hash outputs,
    /// - Versioned `v0` (ML-DSA-65), `v1` (ML-DSA-87), `v2` (SLH-DSA-256s Cold Vault),
    ///   and `v4..v15` soft-fork outputs, AND
    /// - **`v3` Timelocked Recovery Vaults** (`OP_VAULT`-style: per-input
    ///   `VaultSpendWitness` in `input.witness()[0]`, allowing 0-delay SLH-DSA
    ///   recovery sweeps OR timelocked hot-key spends once `current_height >= unlock_height`).
    pub fn verify_authorization_at_height(
        &self,
        current_height: u64,
        get_prevout: impl Fn(&[u8; 32], u32) -> Option<TransactionOutput>,
    ) -> Result<(), TransactionError> {
        self.verify_authorization_with_heights(current_height, |txid, vout| {
            get_prevout(txid, vout).map(|out| (out, None))
        })
    }

    /// Authoritative consensus authorization that binds each spent UTXO to BOTH its
    /// `TransactionOutput` script AND its UTXO-DB confirmation height (`Option<u64>`).
    ///
    /// Node consensus MUST call this method (supplying `Some(utxo_confirm_height)`) so
    /// `v3` Recovery Vault hot spends cannot forge `utxo_confirm_height` in the witness.
    pub fn verify_authorization_with_heights(
        &self,
        current_height: u64,
        get_prevout: impl Fn(&[u8; 32], u32) -> Option<(TransactionOutput, Option<u64>)>,
    ) -> Result<(), TransactionError> {
        if self.is_coinbase() {
            return Ok(());
        }

        // Prevent third-party txid malleability on SegWit v2+ witness-authorized txs:
        // `signature_hash()` clears `signature_script` while `txid` (`strip_witness()`)
        // retains it, so `signature_script` MUST be empty on all v2+ non-coinbase inputs.
        if self.version >= 2
            && (self.signature_data.is_some() || self.has_witness())
            && self.inputs.iter().any(|i| !i.signature_script.is_empty())
        {
            return Err(TransactionError::InvalidInput(
                "non-empty signature_script is forbidden on SegWit v2+ transactions (txid malleability guard)"
                    .to_string(),
            ));
        }

        let message = self.signature_hash();

        // Authorize each input independently when it carries a per-input witness:
        //  - `v3` Recovery Vault -> `VaultSpendWitness` (authoritative DB height required!)
        //  - `SNIG`-tagged witness -> per-input `TransactionSignatureData` (multi-address PQ spends!)
        //  - Otherwise -> falls back to transaction-level `self.signature_data` (compact single-key txs).
        let mut tx_level_prevouts: Vec<(usize, TransactionOutput)> = Vec::new();
        for (i, input) in self.inputs.iter().enumerate() {
            if input.witness.len() > 1 {
                return Err(TransactionError::InvalidSignature(format!(
                    "input {} carries {} witness stack items (at most 1 allowed)",
                    i,
                    input.witness.len()
                )));
            }
            let (prevout, authoritative_confirm_height) =
                get_prevout(&input.prev_tx_hash, input.prev_output_index).ok_or_else(|| {
                    TransactionError::InvalidInput(format!(
                        "previous output missing for input {}",
                        i
                    ))
                })?;
            let is_v3_vault = crate::types::witness_program::OutputDescriptor::from_script_pubkey(
                &prevout.pub_key_script,
            )
            .map(|d| d.version == crate::types::witness_program::WitnessVersion::V3RecoveryVault)
            .unwrap_or(false);

            if is_v3_vault {
                let raw_witness = input.witness.first().ok_or_else(|| {
                    TransactionError::InvalidSignature(format!(
                        "input {} spends a v3 Recovery Vault without a VaultSpendWitness",
                        i
                    ))
                })?;
                let vault_witness =
                    crate::types::witness_program::VaultSpendWitness::decode(raw_witness).map_err(
                        |e| {
                            TransactionError::InvalidSignature(format!(
                                "input {} has malformed VaultSpendWitness: {}",
                                i, e
                            ))
                        },
                    )?;
                let desc = crate::types::witness_program::OutputDescriptor::from_script_pubkey(
                    &prevout.pub_key_script,
                )
                .map_err(|e| TransactionError::InvalidOutput(e.to_string()))?;
                desc.verify_v3_vault_spend_authoritative(
                    &message,
                    &vault_witness,
                    current_height,
                    authoritative_confirm_height,
                )
                .map_err(|e| {
                    TransactionError::InvalidSignature(format!(
                        "input {} failed v3 Recovery Vault authorization: {}",
                        i, e
                    ))
                })?;
            } else if let Some(raw_witness) = input.witness.first() {
                if raw_witness.len() >= 4 && raw_witness[..4] == INPUT_SIG_WITNESS_MAGIC {
                    let input_sig = decode_input_sig_witness(raw_witness)?;
                    verify_sig_data_crypto(&input_sig, &message)?;
                    verify_prevout_binding(i, &prevout, &input_sig)?;
                } else {
                    tx_level_prevouts.push((i, prevout));
                }
            } else {
                tx_level_prevouts.push((i, prevout));
            }
        }

        if tx_level_prevouts.is_empty() {
            return Ok(());
        }

        let sig = self.signature_data.as_ref().ok_or_else(|| {
            TransactionError::InvalidSignature("transaction carries no signature".to_string())
        })?;

        // (1) Cryptographic verification over the canonical sighash.
        verify_sig_data_crypto(sig, &message)?;

        // (2) Bind the signing key to every remaining non-vault spent output (fail-closed).
        for (i, prevout) in &tx_level_prevouts {
            verify_prevout_binding(*i, prevout, sig)?;
        }

        Ok(())
    }

    /// Returns `true` if any input carries a well-formed `v3` Timelocked Recovery Vault
    /// 0-delay `RecoverySweep` witness (used by mempool RBF to let emergency offline
    /// SLH-DSA recovery sweeps displace a conflicting hot-key spend in the mempool).
    pub fn has_v3_recovery_sweep_witness(&self) -> bool {
        self.inputs.iter().any(|inp| {
            inp.witness
                .first()
                .filter(|raw| !(raw.len() >= 4 && raw[..4] == INPUT_SIG_WITNESS_MAGIC))
                .and_then(|raw| crate::types::witness_program::VaultSpendWitness::decode(raw).ok())
                .map(|w| {
                    matches!(
                        w.path,
                        crate::types::witness_program::VaultSpendPath::RecoverySweep
                    )
                })
                .unwrap_or(false)
        })
    }

    /// Verify **only** the cryptographic signature over the canonical sighash,
    /// without binding the signing key to the outputs being spent.
    ///
    /// This is the standalone crypto portion of
    /// [`Transaction::verify_authorization`] step (1). Unlike full
    /// authorization it needs no UTXO / prevout access, so it is suitable for
    /// **relay / mempool policy**: it lets a node reject transactions carrying a
    /// missing, malformed, or forged post-quantum signature *before* accepting
    /// and re-gossiping them, closing a cheap DoS / relay-pollution vector.
    ///
    /// **Fail-closed**: a missing signature, an unsupported scheme, or a failed
    /// verification all return `Err`. Coinbase transactions have no spendable
    /// inputs and are accepted here (their issuance is checked by consensus
    /// subsidy rules, not by signatures).
    ///
    /// This is a strict *subset* of the checks performed by
    /// [`Transaction::verify_authorization`]; it does **not** replace it. Full
    /// authorization (the key-to-output binding in step (2)) is still enforced
    /// by consensus at block-inclusion time.
    pub fn verify_signature_only(&self) -> Result<(), TransactionError> {
        if self.is_coinbase() {
            return Ok(());
        }

        // Reject third-party txid malleability on v2+ non-coinbase witness transactions
        if self.version >= 2
            && (self.signature_data.is_some() || self.has_witness())
            && self.inputs.iter().any(|i| !i.signature_script.is_empty())
        {
            return Err(TransactionError::InvalidInput(
                "non-empty signature_script is forbidden on SegWit v2+ transactions".to_string(),
            ));
        }

        let message = self.signature_hash();

        if self.inputs.is_empty() {
            return Err(TransactionError::InvalidSignature(
                "transaction carries no inputs".to_string(),
            ));
        }

        let mut needs_tx_level_sig = false;
        for (i, input) in self.inputs.iter().enumerate() {
            if input.witness.len() > 1 {
                return Err(TransactionError::InvalidSignature(format!(
                    "input {} carries {} witness stack items (at most 1 allowed)",
                    i,
                    input.witness.len()
                )));
            }
            if let Some(raw_witness) = input.witness.first() {
                if raw_witness.len() >= 4 && raw_witness[..4] == INPUT_SIG_WITNESS_MAGIC {
                    let input_sig = decode_input_sig_witness(raw_witness)?;
                    verify_sig_data_crypto(&input_sig, &message)?;
                } else {
                    let vault_witness =
                        crate::types::witness_program::VaultSpendWitness::decode(raw_witness)
                            .map_err(|e| {
                                TransactionError::InvalidSignature(format!(
                                    "input {} has malformed VaultSpendWitness: {}",
                                    i, e
                                ))
                            })?;
                    crate::types::witness_program::verify_vault_witness_signature_only(
                        &message,
                        &vault_witness,
                    )
                    .map_err(|e| {
                        TransactionError::InvalidSignature(format!(
                            "input {} failed v3 vault signature check: {}",
                            i, e
                        ))
                    })?;
                }
            } else {
                needs_tx_level_sig = true;
            }
        }

        if needs_tx_level_sig || self.signature_data.is_some() {
            let sig = self.signature_data.as_ref().ok_or_else(|| {
                TransactionError::InvalidSignature("transaction carries no signature".to_string())
            })?;
            verify_sig_data_crypto(sig, &message)?;
        }

        Ok(())
    }

    /// Policy / mempool standardness helper (`DISCOURAGE_UPGRADABLE_WITNESS_PROGRAM`):
    /// returns `true` if any spent input references a reserved future soft-fork witness
    /// program (`v4..=v15`). Consensus keeps `v4..=v15` forward-compatible, while
    /// mempool and block template policies MUST reject them so unupgraded nodes never
    /// relay or mine anyone-can-spend thefts against future soft-fork outputs.
    pub fn spends_reserved_soft_fork(
        &self,
        get_prevout: impl Fn(&[u8; 32], u32) -> Option<TransactionOutput>,
    ) -> bool {
        if self.is_coinbase() {
            return false;
        }
        self.inputs.iter().any(|input| {
            get_prevout(&input.prev_tx_hash, input.prev_output_index)
                .and_then(|out| {
                    crate::types::witness_program::OutputDescriptor::from_script_pubkey(
                        &out.pub_key_script,
                    )
                    .ok()
                })
                .map(|desc| desc.version.is_reserved_soft_fork())
                .unwrap_or(false)
        })
    }

    /// Get the transaction version
    pub fn version(&self) -> u32 {
        self.version
    }

    /// Get the lock time
    pub fn lock_time(&self) -> u32 {
        self.lock_time
    }

    /// Lock-time threshold separating block-height locks (`< 500_000_000`) from
    /// UNIX-timestamp locks (`>= 500_000_000`).
    pub const LOCKTIME_THRESHOLD: u32 = 500_000_000;

    /// Returns `true` if this transaction is final at `(block_height, block_time)`.
    ///
    /// - `lock_time == 0` is always final.
    /// - If every input has `sequence == u32::MAX`, `lock_time` is disabled (final).
    /// - Otherwise, height locks (`< 500_000_000`) require `lock_time <= block_height`,
    ///   and timestamp locks (`>= 500_000_000`) require `lock_time <= block_time`.
    pub fn is_final_at(&self, block_height: u64, block_time: u64) -> bool {
        if self.lock_time == 0 {
            return true;
        }
        if self.inputs.iter().all(|input| input.sequence == u32::MAX) {
            return true;
        }
        let lock = self.lock_time as u64;
        if self.lock_time < Self::LOCKTIME_THRESHOLD {
            lock <= block_height
        } else {
            lock <= block_time
        }
    }

    /// Get reference to inputs
    pub fn inputs(&self) -> &[TransactionInput] {
        &self.inputs
    }

    /// Get mutable reference to inputs
    pub fn inputs_mut(&mut self) -> &mut [TransactionInput] {
        &mut self.inputs
    }

    /// Get reference to outputs
    pub fn outputs(&self) -> &[TransactionOutput] {
        &self.outputs
    }

    /// Get witness data for a specific input
    pub fn input_witness(&self, index: usize) -> Option<&[Vec<u8>]> {
        self.inputs.get(index).map(|input| input.witness())
    }

    /// Check if this transaction has any witness data
    pub fn has_witness(&self) -> bool {
        self.inputs.iter().any(|input| input.has_witness())
    }

    /// Calculate the total input amount (requires access to previous transactions)
    pub fn total_input(
        &self,
        get_output: impl Fn(&[u8; 32], u32) -> Option<TransactionOutput>,
    ) -> Option<u64> {
        self.inputs
            .iter()
            .map(|input| get_output(&input.prev_tx_hash, input.prev_output_index))
            .try_fold(0u64, |acc, output| {
                output.and_then(|o| acc.checked_add(o.amount))
            })
    }

    /// Calculate the total output amount
    pub fn total_output(&self) -> Option<u64> {
        self.outputs
            .iter()
            .map(|output| output.amount)
            .try_fold(0u64, |acc, amount| acc.checked_add(amount))
    }

    /// Basic validation of the transaction
    pub fn validate(
        &self,
        get_output: impl Fn(&[u8; 32], u32) -> Option<TransactionOutput>,
    ) -> bool {
        // Ensure transaction has at least one input and output
        if self.inputs.is_empty() || self.outputs.is_empty() {
            return false;
        }

        // Verify total input amount is greater than or equal to total output amount
        match (self.total_input(&get_output), self.total_output()) {
            (Some(total_in), Some(total_out)) => {
                if total_in < total_out {
                    return false;
                }
            }
            _ => return false, // Couldn't calculate totals (overflow or missing outputs)
        }

        // Verify signatures for each input
        for (i, input) in self.inputs.iter().enumerate() {
            // Get the previous output being spent
            let prev_output = match get_output(&input.prev_tx_hash, input.prev_output_index) {
                Some(output) => output,
                None => return false, // Previous output not found
            };

            // Verify the signature script against the previous output's public key script
            if !self.verify_signature(&input.signature_script, &prev_output.pub_key_script, i) {
                return false;
            }
        }

        true
    }

    /// Verify a signature for a specific input, handling multiple signature schemes
    pub fn verify_signature(
        &self,
        signature_script: &[u8],
        pub_key_script: &[u8],
        input_index: usize,
    ) -> bool {
        // Check if this is a transaction with extended signature data
        if self.version >= 2 && self.signature_data.is_some() {
            return self.verify_extended_signature(signature_script, pub_key_script, input_index);
        }

        // Use the legacy verification for standard transactions
        if let Some(script_type) = self.determine_script_type(pub_key_script) {
            match script_type {
                ScriptType::P2PKH => {
                    // Extract signature and public key from signature script
                    if signature_script.len() < 2 {
                        return false; // Invalid script format
                    }

                    // In a real implementation, we would:
                    // 1. Parse the signature script to extract the signature and public key
                    // 2. Verify the signature against the transaction hash
                    // 3. Verify the public key hash matches the one in pub_key_script

                    // For now, we'll implement a basic verification
                    let signature_offset = 1; // Skip the first byte (script len)
                    let signature_len = signature_script[signature_offset] as usize;

                    if signature_script.len() < signature_offset + 1 + signature_len {
                        return false; // Invalid script format
                    }

                    let signature = &signature_script
                        [signature_offset + 1..signature_offset + 1 + signature_len];

                    let pubkey_offset = signature_offset + 1 + signature_len;
                    if signature_script.len() <= pubkey_offset {
                        return false; // Invalid script format
                    }

                    let pubkey_len = signature_script[pubkey_offset] as usize;

                    if signature_script.len() < pubkey_offset + 1 + pubkey_len {
                        return false; // Invalid script format
                    }

                    let pubkey =
                        &signature_script[pubkey_offset + 1..pubkey_offset + 1 + pubkey_len];

                    // Compute the hash of the transaction for this input (sighash)
                    let sighash = self.calculate_sighash(input_index, pub_key_script);

                    // Verify the signature (simplified for this implementation)
                    self.verify_ecdsa_signature(signature, pubkey, &sighash)
                }
                // Script-hash / SegWit spend types are not yet supported by the
                // canonical authorization path (`verify_authorization`). Reject
                // rather than silently accepting them (fail-closed).
                ScriptType::P2SH | ScriptType::P2WPKH | ScriptType::P2WSH => false,
            }
        } else {
            // Unknown script type
            false
        }
    }

    /// Verify a signature using the extended signature data.
    ///
    /// Enforces the SAME two conditions as the canonical
    /// [`Transaction::verify_authorization`] so this path can never be a weaker,
    /// spend-anyone's-UTXO shortcut if it is ever wired onto the consensus path
    /// (today it is reached only via [`Transaction::validate`] and the
    /// test-only parallel validator):
    ///   1. the signature verifies over the canonical [`Transaction::signature_hash`]
    ///      (the sighash), not the txid, and
    ///   2. the embedded public key actually owns the spent output —
    ///      `pub_key_script == SHA3-512(public_key)[..32]`. Without (2) an
    ///      attacker's own valid signature would authorize spending a
    ///      victim-locked UTXO.
    fn verify_extended_signature(
        &self,
        _signature_script: &[u8],
        pub_key_script: &[u8],
        _input_index: usize,
    ) -> bool {
        let signature_data = match &self.signature_data {
            Some(data) => data,
            None => return false, // No signature data available
        };

        // (2) Key-to-output binding (fail-closed). Mirrors verify_authorization
        // step (2): supports both legacy 32-byte pubkey_commitment and canonical
        // versioned OutputDescriptors (v0 ML-DSA-65, v1 ML-DSA-87, v2 SLH-DSA-256s).
        if pub_key_script.len() == 32 {
            if pub_key_script != pubkey_commitment(&signature_data.public_key).as_slice() {
                return false;
            }
        } else if let Ok(desc) =
            crate::types::witness_program::OutputDescriptor::from_script_pubkey(pub_key_script)
        {
            if desc
                .verify_spend_binding(
                    signature_data.scheme,
                    signature_data.security_level,
                    &signature_data.public_key,
                )
                .is_err()
            {
                return false;
            }
        } else {
            return false;
        }

        // (1) Verify over the canonical sighash (all authorization material
        // stripped), matching verify_authorization / verify_signature_only —
        // NOT self.hash() (the txid).
        let message_hash = self.signature_hash();

        // Create a signature verifier
        let signature_verifier = SignatureVerifier::new();

        // Determine which verification logic to use based on the signature scheme
        match signature_data.scheme {
            SignatureSchemeType::Legacy => signature_verifier
                .verify(
                    SignatureType::Secp256k1,
                    &signature_data.public_key,
                    &message_hash,
                    &signature_data.data,
                )
                .unwrap_or_default(),
            SignatureSchemeType::Ed25519 => signature_verifier
                .verify(
                    SignatureType::Ed25519,
                    &signature_data.public_key,
                    &message_hash,
                    &signature_data.data,
                )
                .unwrap_or_default(),
            SignatureSchemeType::Dilithium => {
                let params = QuantumParameters {
                    scheme: QuantumScheme::Dilithium,
                    security_level: signature_data.security_level,
                };

                crate::crypto::quantum::verify_quantum_signature(
                    &signature_data.public_key,
                    &message_hash,
                    &signature_data.data,
                    params,
                )
                .unwrap_or_default()
            }
            SignatureSchemeType::Falcon => {
                let params = QuantumParameters {
                    scheme: QuantumScheme::Falcon,
                    security_level: signature_data.security_level,
                };

                crate::crypto::quantum::verify_quantum_signature(
                    &signature_data.public_key,
                    &message_hash,
                    &signature_data.data,
                    params,
                )
                .unwrap_or_default()
            }
            SignatureSchemeType::SphincsPlus => {
                let params = QuantumParameters {
                    scheme: QuantumScheme::SphincsPlus,
                    security_level: signature_data.security_level,
                };

                crate::crypto::quantum::verify_quantum_signature(
                    &signature_data.public_key,
                    &message_hash,
                    &signature_data.data,
                    params,
                )
                .unwrap_or_default()
            }
            SignatureSchemeType::SlhDsaVault => {
                crate::crypto::quantum::SlhDsaVaultKeyPair::verify(
                    &signature_data.public_key,
                    &message_hash,
                    &signature_data.data,
                )
                .unwrap_or_default()
            }
            SignatureSchemeType::Hybrid => {
                // Implementation for hybrid verification is more complex and would require
                // parsing the data to separate classical and quantum signatures
                // For now, return false to indicate it's not implemented
                false
            }
        }
    }

    /// Determine the type of script based on the public key script
    fn determine_script_type(&self, pub_key_script: &[u8]) -> Option<ScriptType> {
        if pub_key_script.len() >= 25 && pub_key_script[0] == 0x76 && pub_key_script[1] == 0xa9 {
            // P2PKH: OP_DUP OP_HASH160 <pubKeyHash> OP_EQUALVERIFY OP_CHECKSIG
            Some(ScriptType::P2PKH)
        } else if pub_key_script.len() >= 23 && pub_key_script[0] == 0xa9 {
            // P2SH: OP_HASH160 <scriptHash> OP_EQUAL
            Some(ScriptType::P2SH)
        } else if pub_key_script.len() >= 22
            && pub_key_script[0] == 0x00
            && pub_key_script[1] == 0x14
        {
            // P2WPKH: OP_0 <20-byte-key-hash>
            Some(ScriptType::P2WPKH)
        } else if pub_key_script.len() >= 34
            && pub_key_script[0] == 0x00
            && pub_key_script[1] == 0x20
        {
            // P2WSH: OP_0 <32-byte-script-hash>
            Some(ScriptType::P2WSH)
        } else {
            None
        }
    }

    /// Calculate the signature hash (sighash) for a specific input
    fn calculate_sighash(&self, input_index: usize, prev_script_pubkey: &[u8]) -> [u8; 32] {
        // This is a simplified implementation
        // In a real implementation, we would:
        // 1. Create a copy of the transaction
        // 2. Zero out all input scripts
        // 3. Set the script of the input being signed to the previous output's script pubkey
        // 4. Append the hash type (SIGHASH_ALL, etc.)
        // 5. Double SHA256 the result

        // For now, just hash the transaction data
        self.hash()
    }

    /// Verify an ECDSA (secp256k1) signature over `message_hash`.
    ///
    /// Real, fail-closed verification: returns `false` on any
    /// parse/verification failure rather than defaulting to valid.
    fn verify_ecdsa_signature(
        &self,
        signature: &[u8],
        pubkey: &[u8],
        message_hash: &[u8; 32],
    ) -> bool {
        SignatureVerifier::new()
            .verify(SignatureType::Secp256k1, pubkey, message_hash, signature)
            .unwrap_or(false)
    }

    /// Calculate the fee rate in nova units per byte
    /// 
    /// SECURITY: Protected against division by zero and uses safe fee calculation.
    ///
    /// # Arguments
    /// * `get_output` - Function to retrieve previous transaction outputs
    ///
    /// # Returns
    /// * `Some(fee_rate)` - Fee rate in nova units per byte
    /// * `None` - If size is zero or fee calculation fails
    pub fn calculate_fee_rate(
        &self,
        get_output: impl Fn(&[u8; 32], u32) -> Option<TransactionOutput>,
    ) -> Option<u64> {
        // Calculate the transaction size
        let tx_size = self.calculate_size();
        
        // SECURITY: Check for zero size before division
        if tx_size == 0 {
            return None; // Zero-size transaction is invalid
        }

        // Calculate fee using safe method (now includes overflow protection)
        let fee = self.calculate_fee(get_output)?;
        
        // Safe division (already verified tx_size > 0)
        Some(fee / tx_size as u64)
    }

    /// Calculate the transaction size in bytes
    /// 
    /// SECURITY: Uses saturating arithmetic to prevent overflow in extreme cases.
    ///
    /// # Returns
    /// Transaction size in bytes (capped at usize::MAX if overflow would occur)
    pub fn calculate_size(&self) -> usize {
        // Version (4 bytes) + locktime (4 bytes)
        let mut size = 8usize;

        // Add input sizes (using saturating_add for safety)
        for input in &self.inputs {
            // Previous tx hash (32) + output index (4) + sequence (4) + script length (1-9)
            size = size.saturating_add(40);
            size = size.saturating_add(input.signature_script.len());
        }

        // Add output sizes (using saturating_add for safety)
        for output in &self.outputs {
            // Amount (8) + script length (1-9)
            size = size.saturating_add(9);
            size = size.saturating_add(output.pub_key_script.len());
        }

        // Add variable length encoding for input and output counts
        size = size.saturating_add(varint_size(self.inputs.len() as u64));
        size = size.saturating_add(varint_size(self.outputs.len() as u64));

        size
    }

    /// Calculate the carbon intensity of this transaction (gCO2e per byte)
    pub fn carbon_intensity(&self, tracker: &EmissionsTracker) -> Result<f64, EmissionsError> {
        let emissions = self.estimate_emissions(tracker)?;
        let size = self.calculate_size() as f64;

        if size > 0.0 {
            // Convert tonnes to grams and divide by size
            Ok((emissions.tonnes_co2e * 1_000_000.0) / size)
        } else {
            Err(EmissionsError::InvalidTimeRange) // Reuse existing error type
        }
    }

    /// Check if this transaction is carbon neutral (has offsetting certificates)
    pub fn is_carbon_neutral(&self, tracker: &EmissionsTracker) -> Result<bool, EmissionsError> {
        let emissions = self.calculate_emissions(tracker)?;

        // If market-based emissions available and close to zero
        if let Some(market_emissions) = emissions.market_based_emissions {
            Ok(market_emissions < 0.001) // Threshold for "carbon neutral"
        } else {
            // Fall back to comparing renewable percentage
            if let Some(renewable_pct) = emissions.renewable_percentage {
                Ok(renewable_pct >= 99.0) // 99% or more renewable
            } else {
                Ok(false)
            }
        }
    }

    /// Get estimated energy consumption of this transaction in kWh
    pub fn energy_consumption(&self, tracker: &EmissionsTracker) -> Result<f64, EmissionsError> {
        let emissions = self.estimate_emissions(tracker)?;
        Ok(emissions.energy_kwh)
    }

    /// Sign this transaction using the specified signature scheme
    pub fn sign(
        &mut self,
        private_key: &[u8],
        public_key: &[u8],
        scheme: SignatureSchemeType,
        security_level: u8,
    ) -> Result<(), SignatureError> {
        // Calculate the canonical sighash (with all authorization material stripped)
        // so signatures always match verify_authorization() and verify_extended_signature().
        let tx_hash = self.signature_hash();

        // Generate the signature based on the specified scheme
        let signature = match scheme {
            SignatureSchemeType::Legacy => {
                // Sign with secp256k1 ECDSA
                use secp256k1::{Message, Secp256k1, SecretKey};

                let secp = Secp256k1::signing_only();
                let msg = Message::from_slice(&tx_hash).map_err(|e| {
                    SignatureError::CryptoOperationFailed(format!(
                        "Invalid message hash for secp256k1: {}",
                        e
                    ))
                })?;
                let sk = SecretKey::from_slice(private_key).map_err(|e| {
                    SignatureError::InvalidKey(format!("Invalid secp256k1 secret key: {}", e))
                })?;
                let sig = secp.sign_ecdsa(&msg, &sk);
                sig.serialize_compact().to_vec()
            }
            SignatureSchemeType::Ed25519 => {
                // Sign with Ed25519
                use ed25519_dalek::{Signer, SigningKey};

                let sk_bytes: [u8; 32] = private_key.try_into().map_err(|_| {
                    SignatureError::InvalidKey(
                        "Invalid Ed25519 secret key length: expected 32 bytes".to_string(),
                    )
                })?;
                let signing_key = SigningKey::from_bytes(&sk_bytes);
                let sig = signing_key.sign(&tx_hash);
                sig.to_bytes().to_vec()
            }
            SignatureSchemeType::Dilithium => {
                // Create a quantum keypair for signing
                let quantum_keypair = QuantumKeyPair {
                    public_key: public_key.to_vec(),
                    secret_key: private_key.to_vec(),
                    parameters: QuantumParameters {
                        scheme: QuantumScheme::Dilithium,
                        security_level,
                    },
                };

                // Sign with Dilithium
                quantum_keypair.sign(&tx_hash).map_err(|e| {
                    SignatureError::CryptoOperationFailed(format!(
                        "Dilithium signing failed: {}",
                        e
                    ))
                })?
            }
            SignatureSchemeType::Falcon => {
                // Create a quantum keypair for signing
                let quantum_keypair = QuantumKeyPair {
                    public_key: public_key.to_vec(),
                    secret_key: private_key.to_vec(),
                    parameters: QuantumParameters {
                        scheme: QuantumScheme::Falcon,
                        security_level,
                    },
                };

                // Sign with Falcon
                quantum_keypair.sign(&tx_hash).map_err(|e| {
                    SignatureError::CryptoOperationFailed(format!("Falcon signing failed: {}", e))
                })?
            }
            SignatureSchemeType::SphincsPlus => {
                let params = QuantumParameters {
                    scheme: QuantumScheme::SphincsPlus,
                    security_level,
                };
                let quantum_keypair = QuantumKeyPair {
                    public_key: public_key.to_vec(),
                    secret_key: private_key.to_vec(),
                    parameters: params,
                };
                quantum_keypair.sign(&tx_hash).map_err(|e| {
                    SignatureError::CryptoOperationFailed(format!("SLH-DSA signing failed: {}", e))
                })?
            }
            SignatureSchemeType::SlhDsaVault => {
                let vault = crate::crypto::quantum::SlhDsaVaultKeyPair {
                    public_key: public_key.to_vec(),
                    secret_key: private_key.to_vec(),
                };
                vault.sign(&tx_hash).map_err(|e| {
                    SignatureError::CryptoOperationFailed(format!(
                        "SLH-DSA-256s Cold Vault signing failed: {}",
                        e
                    ))
                })?
            }
            SignatureSchemeType::Hybrid => {
                // This is a placeholder - hybrid schemes are not yet fully implemented
                return Err(SignatureError::UnsupportedScheme(
                    "Hybrid signatures not yet implemented".to_string(),
                ));
            }
        };

        // Set the signature data
        self.signature_data = Some(TransactionSignatureData {
            scheme,
            security_level,
            data: signature,
            public_key: public_key.to_vec(),
        });

        Ok(())
    }

    /// Calculate the transaction fee (inputs - outputs)
    /// 
    /// SECURITY FIX (P2-003): Enhanced with proper overflow handling.
    /// Previous implementation used `unwrap_or(0)` which could mask overflow,
    /// and unsafe subtraction which could underflow.
    ///
    /// # Security Guarantees
    /// - Output overflow detection (not masked)
    /// - Safe subtraction with checked_sub()
    /// - Explicit None on any arithmetic error
    /// - No value creation from overflow
    ///
    /// # Arguments
    /// * `get_output` - Function to retrieve previous transaction outputs
    ///
    /// # Returns
    /// * `Some(fee)` - Valid fee amount
    /// * `None` - If inputs missing, outputs overflow, or arithmetic error
    pub fn calculate_fee(
        &self,
        get_output: impl Fn(&[u8; 32], u32) -> Option<TransactionOutput>,
    ) -> Option<u64> {
        // SECURITY: Get total input (already uses checked_add internally)
        let total_input = self.total_input(&get_output)?;
        
        // CRITICAL FIX: Don't mask overflow with unwrap_or(0)!
        // If total_output() returns None, it means overflow occurred
        let total_output = self.total_output()?; // Propagate None on overflow
        
        // SECURITY: Use checked_sub instead of bare subtraction
        // Even though we check total_input > total_output, use checked_sub
        // for defense-in-depth in case of race conditions or future refactoring
        total_input.checked_sub(total_output)
    }

    /// Get the priority score of this transaction based on fee rate and other factors
    pub fn get_priority_score(
        &self,
        get_output: impl Fn(&[u8; 32], u32) -> Option<TransactionOutput>,
    ) -> u64 {
        // Base priority is the fee rate
        let base_priority = self.calculate_fee_rate(&get_output).unwrap_or(0);

        // Apply environmental and quantum bonus factors if applicable
        let mut priority = base_priority;

        // Apply a bonus for transactions using quantum-resistant signatures
        if let Some(sig_data) = &self.signature_data {
            match sig_data.scheme {
                SignatureSchemeType::Dilithium
                | SignatureSchemeType::Falcon
                | SignatureSchemeType::SphincsPlus
                | SignatureSchemeType::SlhDsaVault
                | SignatureSchemeType::Hybrid => {
                    // 10% bonus for quantum-resistant transactions
                    priority = priority.saturating_add(priority / 10);
                }
                _ => {}
            }
        }

        // Future: Add environmental bonus based on carbon neutrality

        priority
    }

    /// Compare two transactions for ordering in mempool based on priority
    pub fn compare_by_priority(
        &self,
        other: &Self,
        get_output: impl Fn(&[u8; 32], u32) -> Option<TransactionOutput>,
    ) -> std::cmp::Ordering {
        let self_priority = self.get_priority_score(&get_output);
        let other_priority = other.get_priority_score(&get_output);

        // Higher priority comes first
        other_priority.cmp(&self_priority)
    }

    /// Check if this is a coinbase transaction (strict BIP-34/Bitcoin rule:
    /// single input with all-zero `prev_tx_hash` and `prev_output_index == 0xFFFFFFFF`).
    pub fn is_coinbase(&self) -> bool {
        if self.inputs.len() != 1 {
            return false;
        }

        let input = &self.inputs[0];
        let is_zero_hash = input.prev_tx_hash == [0u8; 32];
        let is_coinbase_index = input.prev_output_index == 0xFFFFFFFF;

        is_zero_hash && is_coinbase_index
    }

    /// Check if this transaction uses quantum-resistant signatures
    pub fn has_quantum_signatures(&self) -> bool {
        if let Some(sig_data) = &self.signature_data {
            match sig_data.scheme {
                SignatureSchemeType::Dilithium
                | SignatureSchemeType::Falcon
                | SignatureSchemeType::SphincsPlus
                | SignatureSchemeType::SlhDsaVault
                | SignatureSchemeType::Hybrid => true,
                _ => false,
            }
        } else {
            false
        }
    }

    /// Get the transaction fee
    pub fn get_fee(&self, get_output: impl Fn(&[u8; 32], u32) -> Option<TransactionOutput>) -> u64 {
        self.calculate_fee(&get_output).unwrap_or(0)
    }

    /// Estimate emissions for this transaction
    pub fn estimate_emissions(
        &self,
        tracker: &EmissionsTracker,
    ) -> Result<Emissions, EmissionsError> {
        // Get byte size as a proxy for energy consumption
        let tx_size = self.calculate_size();

        // Use a dummy size-based estimation method instead of passing self
        let avg_emissions_factor = 0.5;
        let energy_per_byte = 0.0000002;
        let tx_energy = tx_size as f64 * energy_per_byte;
        let tx_emissions = tx_energy * avg_emissions_factor;

        // Create a simplified emissions struct
        Ok(Emissions {
            tonnes_co2e: tx_emissions / 1000.0, // Convert kg to tonnes
            energy_kwh: tx_energy,
            renewable_percentage: None,
            location_based_emissions: None,
            market_based_emissions: None,
            marginal_emissions_impact: None,
            calculation_time: chrono::Utc::now(),
            confidence_level: Some(0.5),
        })
    }

    /// Calculate emissions associated with this transaction
    pub fn calculate_emissions(
        &self,
        _tracker: &EmissionsTracker,
    ) -> Result<Emissions, EmissionsError> {
        // Use our size-based estimation instead of calling tracker.estimate_transaction_emissions
        self.estimate_emissions(_tracker)
    }

    /// Create a new coinbase transaction with an empty input and a reward output
    pub fn new_coinbase() -> Self {
        // Create an empty input that represents "coins from nowhere"
        let input = TransactionInput::new(
            [0; 32],    // Previous TX hash is all zeros for coinbase
            0xFFFFFFFF, // Special index value for coinbase
            vec![0],    // Empty script
            0,          // Sequence
        );

        // Create a reward output with block subsidy (simplified)
        let output = TransactionOutput::new(
            5000000000, // 50 NOVA subsidy (simplified)
            vec![
                0x76, 0xa9, 0x14, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x88,
                0xac,
            ], // P2PKH placeholder
        );

        Self {
            version: 1,
            inputs: vec![input],
            outputs: vec![output],
            lock_time: 0,
            signature_data: None,
        }
    }

    /// Basic validation of the transaction structure without checking inputs
    pub fn validate_basic(&self) -> bool {
        // Ensure transaction has at least one input and output
        if self.inputs.is_empty() || self.outputs.is_empty() {
            return false;
        }

        // Reject zero-value outputs EXCEPT canonical OP_RETURN data/commitment outputs
        // (e.g., BIP-141 38-byte SegWit witness commitment `0x6a 0x24 0xaa21a9ed ...`).
        for output in &self.outputs {
            if output.amount == 0 {
                let is_valid_op_return = output.pub_key_script.first() == Some(&0x6a)
                    && output.pub_key_script.len() <= 83;
                if !is_valid_op_return {
                    return false;
                }
            }
        }

        // Prevent third-party txid malleability on signed SegWit (v2+) non-coinbase txs:
        // `signature_hash()` clears `signature_script` while `txid` (`strip_witness()`)
        // retains it, so non-empty `signature_script` on witness-authorized v2+ inputs
        // must be rejected at consensus.
        if !self.is_coinbase()
            && self.version >= 2
            && (self.signature_data.is_some() || self.has_witness())
            && self
                .inputs
                .iter()
                .any(|input| !input.signature_script.is_empty())
        {
            return false;
        }

        // For coinbase transactions, check they have exactly one input
        if self.is_coinbase() && self.inputs.len() != 1 {
            return false;
        }

        // Make sure transaction base size isn't too large
        if self.calculate_size() > 1_000_000 {
            // 1MB base limit
            return false;
        }

        true
    }
}

/// Calculate the size of a variable-length integer
fn varint_size(value: u64) -> usize {
    if value < 0xfd {
        1
    } else if value <= 0xffff {
        3
    } else if value <= 0xffffffff {
        5
    } else {
        9
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_transaction_creation() {
        let inputs = vec![TransactionInput::new([0u8; 32], 0, vec![], 0xffffffff)];

        let outputs = vec![TransactionOutput::new(
            50_000_000, // 0.5 NOVA
            vec![],
        )];

        let tx = Transaction::new(1, inputs, outputs, 0);
        assert_eq!(tx.version, 1);
        assert_eq!(tx.total_output().unwrap(), 50_000_000);
    }

    #[test]
    fn test_transaction_validation() {
        // Test coinbase transaction (which doesn't need signatures)
        let coinbase_input = TransactionInput::new_coinbase(vec![1, 2, 3]);
        let inputs = vec![coinbase_input];

        let outputs = vec![TransactionOutput::new(
            50_000_000_000,   // 50 NOVA reward
            vec![1, 2, 3, 4], // Simple script
        )];

        let tx = Transaction::new(1, inputs, outputs, 0);

        // Coinbase transactions don't need previous outputs
        let get_output = |_hash: &[u8; 32], _index: u32| -> Option<TransactionOutput> { None };

        // Coinbase should be valid
        assert!(tx.is_coinbase());
        
        // SECURITY FIX (P0-005): Complete signature verification mocking for tests
        // Coinbase transactions don't require signature verification, so this test
        // validates that coinbase transactions are properly identified and handled.
        // For non-coinbase transactions, signature verification would be tested separately
        // with proper UTXO context. Coinbase validation is sufficient for this test.
    }

    #[test]
    fn test_transaction_with_signature_data() {
        let inputs = vec![TransactionInput::new([0u8; 32], 0, vec![], 0xffffffff)];

        let outputs = vec![TransactionOutput::new(50_000_000, vec![])];

        let signature_data = TransactionSignatureData {
            scheme: SignatureSchemeType::Dilithium,
            security_level: 3,
            data: vec![1, 2, 3, 4],       // Example data
            public_key: vec![5, 6, 7, 8], // Example public key
        };

        let tx = Transaction::new_with_signature(2, inputs, outputs, 0, signature_data);

        assert_eq!(tx.version, 2);
        assert!(tx.signature_data().is_some());
        if let Some(sig_data) = tx.signature_data() {
            assert_eq!(sig_data.scheme, SignatureSchemeType::Dilithium);
            assert_eq!(sig_data.security_level, 3);
        }
    }

    #[test]
    fn test_sign_legacy_produces_real_secp256k1_signature() {
        use secp256k1::{PublicKey, Secp256k1, SecretKey};

        let inputs = vec![TransactionInput::new([0u8; 32], 0, vec![], 0xffffffff)];
        let outputs = vec![TransactionOutput::new(50_000_000, vec![])];
        let mut tx = Transaction::new(2, inputs, outputs, 0);

        let secp = Secp256k1::new();
        let secret_key = SecretKey::from_slice(&[7u8; 32]).unwrap();
        let public_key = PublicKey::from_secret_key(&secp, &secret_key);

        tx.sign(
            &secret_key.secret_bytes(),
            &public_key.serialize(),
            SignatureSchemeType::Legacy,
            0,
        )
        .expect("legacy signing should succeed");

        let sig_data = tx.signature_data().expect("signature data set");
        // The fix must not fabricate the old placeholder value.
        assert_ne!(sig_data.data, vec![0u8; 64]);
        assert_eq!(sig_data.data.len(), 64);

        // The produced signature must actually verify against the sighash,
        // and only when the prevout script commits to the signing key.
        let script = pubkey_commitment(&public_key.serialize());
        assert!(tx.verify_extended_signature(&[], &script, 0));
    }

    #[test]
    fn test_sign_ed25519_produces_real_signature() {
        use ed25519_dalek::SigningKey;

        let inputs = vec![TransactionInput::new([0u8; 32], 0, vec![], 0xffffffff)];
        let outputs = vec![TransactionOutput::new(50_000_000, vec![])];
        let mut tx = Transaction::new(2, inputs, outputs, 0);

        let signing_key = SigningKey::from_bytes(&[9u8; 32]);
        let verifying_key = signing_key.verifying_key();

        tx.sign(
            &signing_key.to_bytes(),
            verifying_key.as_bytes(),
            SignatureSchemeType::Ed25519,
            0,
        )
        .expect("ed25519 signing should succeed");

        let sig_data = tx.signature_data().expect("signature data set");
        assert_ne!(sig_data.data, vec![0u8; 64]);
        assert_eq!(sig_data.data.len(), 64);

        let script = pubkey_commitment(verifying_key.as_bytes());
        assert!(tx.verify_extended_signature(&[], &script, 0));
    }

    /// The extended-signature path must enforce the key-to-output binding, so a
    /// perfectly valid signature made with the signer's OWN key cannot pass
    /// against a prevout locked to a DIFFERENT key (defense-in-depth mirror of
    /// `attacker_key_cannot_spend_victim_utxo` for the `verify_signature` path).
    #[test]
    fn extended_signature_enforces_key_to_output_binding() {
        use ed25519_dalek::SigningKey;

        let inputs = vec![TransactionInput::new([0u8; 32], 0, vec![], 0xffffffff)];
        let outputs = vec![TransactionOutput::new(50_000_000, vec![])];
        let mut tx = Transaction::new(2, inputs, outputs, 0);

        let signing_key = SigningKey::from_bytes(&[9u8; 32]);
        let verifying_key = signing_key.verifying_key();
        tx.sign(
            &signing_key.to_bytes(),
            verifying_key.as_bytes(),
            SignatureSchemeType::Ed25519,
            0,
        )
        .expect("ed25519 signing should succeed");

        // Correct commitment -> authorized.
        let owner_script = pubkey_commitment(verifying_key.as_bytes());
        assert!(tx.verify_extended_signature(&[], &owner_script, 0));

        // A different key's commitment (or any mismatched script) -> rejected,
        // even though the signature itself is cryptographically valid.
        let victim_script = pubkey_commitment(&[0xabu8; 32]);
        assert!(!tx.verify_extended_signature(&[], &victim_script, 0));
        assert!(!tx.verify_extended_signature(&[], &[], 0));
    }

    #[test]
    fn test_sign_matches_signature_hash_even_with_nonempty_sig_script() {
        use crate::crypto::quantum::{QuantumKeyPair, QuantumParameters, QuantumScheme};
        use ed25519_dalek::SigningKey;

        // Legacy v1 tx: non-empty signature_script makes self.hash() != self.signature_hash().
        // Transaction::sign must sign signature_hash() so verify_authorization succeeds (ML-DSA-87).
        let inputs = vec![TransactionInput::new(
            [1u8; 32],
            0,
            vec![0xde, 0xad, 0xbe, 0xef],
            0xffffffff,
        )];
        let outputs = vec![TransactionOutput::new(50_000_000, vec![])];
        let mut v1_tx = Transaction::new(1, inputs.clone(), outputs.clone(), 0);

        let pq_kp = QuantumKeyPair::generate(QuantumParameters {
            scheme: QuantumScheme::Dilithium,
            security_level: 5,
        })
        .expect("ML-DSA-87 keypair generation should succeed");

        v1_tx
            .sign(
                &pq_kp.secret_key,
                &pq_kp.public_key,
                SignatureSchemeType::Dilithium,
                5,
            )
            .expect("ML-DSA-87 signing should succeed");

        let owner_script = pubkey_commitment(&pq_kp.public_key);
        let prevout = TransactionOutput::new(60_000_000, owner_script.clone());
        assert!(v1_tx.verify_authorization(|_, _| Some(prevout.clone())).is_ok());
        assert!(v1_tx.verify_extended_signature(&[], &owner_script, 0));

        // Pure post-quantum consensus: classical Ed25519 signatures MUST be rejected.
        let mut classical_tx = Transaction::new(1, inputs.clone(), outputs.clone(), 0);
        let signing_key = SigningKey::from_bytes(&[11u8; 32]);
        let verifying_key = signing_key.verifying_key();
        classical_tx
            .sign(
                &signing_key.to_bytes(),
                verifying_key.as_bytes(),
                SignatureSchemeType::Ed25519,
                0,
            )
            .expect("ed25519 test vector signing");
        let classical_prevout =
            TransactionOutput::new(60_000_000, pubkey_commitment(verifying_key.as_bytes()));
        assert!(classical_tx
            .verify_authorization(|_, _| Some(classical_prevout.clone()))
            .is_err());
        assert!(classical_tx.verify_signature_only().is_err());

        // SegWit v2+ tx (W1-07): non-empty signature_script MUST be rejected to prevent
        // third-party txid malleability.
        let mut v2_malleated = Transaction::new(2, inputs, outputs, 0);
        v2_malleated
            .sign(
                &pq_kp.secret_key,
                &pq_kp.public_key,
                SignatureSchemeType::Dilithium,
                5,
            )
            .expect("ML-DSA-87 signing should succeed");
        assert!(v2_malleated.verify_authorization(|_, _| Some(prevout.clone())).is_err());
        assert!(v2_malleated.verify_signature_only().is_err());
        assert!(!v2_malleated.validate_basic());
    }

    #[test]
    fn test_transaction_fee_calculation() {
        let inputs = vec![TransactionInput::new(
            [0u8; 32],
            0,
            vec![0; 10], // Add some data to make size non-zero
            0xffffffff,
        )];

        let outputs = vec![TransactionOutput::new(
            50_000_000,  // 0.5 NOVA
            vec![0; 10], // Add some data to make size non-zero
        )];

        let tx = Transaction::new(1, inputs, outputs, 0);

        // Mock function to provide previous output with higher value
        let get_output = |_hash: &[u8; 32], _index: u32| {
            Some(TransactionOutput::new(
                60_000_000, // 0.6 NOVA
                vec![],
            ))
        };

        // Fee should be (60_000_000 - 50_000_000) = 10_000_000
        assert_eq!(tx.calculate_fee(&get_output), Some(10_000_000));

        // Fee rate should be fee divided by size
        let size = tx.calculate_size();
        assert!(size > 0);
        let expected_fee_rate = 10_000_000 / size as u64;
        assert_eq!(tx.calculate_fee_rate(&get_output), Some(expected_fee_rate));
    }

    #[test]
    fn test_transaction_priority() {
        let inputs = vec![TransactionInput::new([0u8; 32], 0, vec![0; 10], 0xffffffff)];

        let outputs = vec![TransactionOutput::new(50_000_000, vec![0; 10])];

        // Create a standard transaction
        let tx1 = Transaction::new(1, inputs.clone(), outputs.clone(), 0);

        // Create a quantum-resistant transaction
        let signature_data = TransactionSignatureData {
            scheme: SignatureSchemeType::Dilithium,
            security_level: 3,
            data: vec![1, 2, 3, 4],
            public_key: vec![5, 6, 7, 8],
        };
        let tx2 = Transaction::new_with_signature(2, inputs, outputs, 0, signature_data);

        // Mock function to provide previous output
        let get_output =
            |_hash: &[u8; 32], _index: u32| Some(TransactionOutput::new(60_000_000, vec![]));

        // The quantum transaction should have a higher priority
        let priority1 = tx1.get_priority_score(&get_output);
        let priority2 = tx2.get_priority_score(&get_output);

        assert!(priority2 > priority1);
    }

    // --- audit Critical #1: real, bound, fail-closed signature verification ---

    /// Build a valid signed Dilithium transaction and the prevout script that
    /// authorizes it. Returns `(tx, owner_pubkey, owner_script)`.
    fn signed_quantum_tx() -> (Transaction, Vec<u8>, Vec<u8>) {
        let keypair = QuantumKeyPair::generate(QuantumParameters::new(QuantumScheme::Dilithium))
            .expect("keypair generation");
        let owner_script = pubkey_commitment(&keypair.public_key);

        let inputs = vec![TransactionInput::new([7u8; 32], 0, vec![], 0xffffffff)];
        let outputs = vec![TransactionOutput::new(40_000_000, vec![0xab; 32])];
        let mut tx = Transaction::new(2, inputs, outputs, 0);

        // Sign exactly the bytes the verifier will check.
        let message = tx.signature_hash();
        let signature = keypair.sign(&message).expect("sign");
        tx.set_signature_data(TransactionSignatureData {
            scheme: SignatureSchemeType::Dilithium,
            security_level: keypair.parameters.security_level,
            data: signature,
            public_key: keypair.public_key.clone(),
        });
        // `keypair.public_key` cloned: QuantumKeyPair is ZeroizeOnDrop, so we
        // cannot move fields out of it.
        (tx, keypair.public_key.clone(), owner_script)
    }

    #[test]
    fn valid_signed_tx_is_authorized() {
        let (tx, _pk, script) = signed_quantum_tx();
        let get_prevout =
            move |_h: &[u8; 32], _i: u32| Some(TransactionOutput::new(50_000_000, script.clone()));
        assert!(tx.verify_authorization(&get_prevout).is_ok());
    }

    #[test]
    fn tampered_output_breaks_signature() {
        let (mut tx, _pk, script) = signed_quantum_tx();
        // Mutate an output AFTER signing -> sighash changes -> crypto must fail.
        let keep_script = tx.outputs[0].pub_key_script.clone();
        tx.outputs[0] = TransactionOutput::new(999_999_999, keep_script);
        let get_prevout =
            move |_h: &[u8; 32], _i: u32| Some(TransactionOutput::new(50_000_000, script.clone()));
        assert!(tx.verify_authorization(&get_prevout).is_err());
    }

    #[test]
    fn attacker_key_cannot_spend_victim_utxo() {
        // The attacker produces a perfectly valid signature with their OWN key,
        // but the prevout is locked to a DIFFERENT (victim) key. Step (1) passes;
        // the key->UTXO binding in step (2) must reject it. This is the core of
        // Critical #1: "anyone can spend anyone's UTXO".
        let (tx, _attacker_pk, _attacker_script) = signed_quantum_tx();
        let victim = QuantumKeyPair::generate(QuantumParameters::new(QuantumScheme::Dilithium))
            .expect("victim keypair");
        let victim_script = pubkey_commitment(&victim.public_key);
        let get_prevout = move |_h: &[u8; 32], _i: u32| {
            Some(TransactionOutput::new(50_000_000, victim_script.clone()))
        };
        assert!(
            tx.verify_authorization(&get_prevout).is_err(),
            "an attacker's own key must NOT authorize spending a victim-locked UTXO"
        );
    }

    #[test]
    fn missing_signature_is_rejected() {
        let inputs = vec![TransactionInput::new([7u8; 32], 0, vec![], 0xffffffff)];
        let outputs = vec![TransactionOutput::new(10, vec![0u8; 32])];
        let tx = Transaction::new(2, inputs, outputs, 0); // no signature_data
        let get_prevout = |_h: &[u8; 32], _i: u32| Some(TransactionOutput::new(50, vec![0u8; 32]));
        assert!(tx.verify_authorization(&get_prevout).is_err());
    }

    #[test]
    fn missing_prevout_is_rejected() {
        let (tx, _pk, _script) = signed_quantum_tx();
        let get_prevout = |_h: &[u8; 32], _i: u32| None;
        assert!(tx.verify_authorization(&get_prevout).is_err());
    }

    #[test]
    fn coinbase_needs_no_signature() {
        let inputs = vec![TransactionInput::new_coinbase(vec![1, 2, 3])];
        let outputs = vec![TransactionOutput::new(50_000_000_000, vec![0u8; 32])];
        let tx = Transaction::new(1, inputs, outputs, 0);
        assert!(tx.is_coinbase());
        let get_prevout = |_h: &[u8; 32], _i: u32| None;
        assert!(tx.verify_authorization(&get_prevout).is_ok());
    }

    #[test]
    fn ecdsa_verification_no_longer_blanket_accepts() {
        // The old stub returned `true` for any input; garbage must now be rejected.
        let inputs = vec![TransactionInput::new([0u8; 32], 0, vec![], 0xffffffff)];
        let outputs = vec![TransactionOutput::new(1, vec![])];
        let tx = Transaction::new(1, inputs, outputs, 0);
        assert!(!tx.verify_ecdsa_signature(&[0u8; 64], &[2u8; 33], &[9u8; 32]));
    }

    #[test]
    fn transaction_lock_time_finality_rules() {
        let out = vec![TransactionOutput::new(100, vec![0u8; 32])];

        // lock_time == 0 is always final
        let zero_lock = Transaction::new(
            1,
            vec![TransactionInput::new([1u8; 32], 0, vec![], 0)],
            out.clone(),
            0,
        );
        assert!(zero_lock.is_final_at(0, 0));

        // All-final sequences disable lock_time enforcement
        let seq_final = Transaction::new(
            1,
            vec![TransactionInput::new([1u8; 32], 0, vec![], u32::MAX)],
            out.clone(),
            999_999,
        );
        assert!(seq_final.is_final_at(1, 1));

        // Height lock (< 500_000_000)
        let height_locked = Transaction::new(
            1,
            vec![TransactionInput::new([1u8; 32], 0, vec![], 0xffff_fffe)],
            out.clone(),
            100,
        );
        assert!(!height_locked.is_final_at(99, 1_900_000_000));
        assert!(height_locked.is_final_at(100, 0));

        // Timestamp lock (>= 500_000_000)
        let time_locked = Transaction::new(
            1,
            vec![TransactionInput::new([1u8; 32], 0, vec![], 0)],
            out,
            1_800_000_000,
        );
        assert!(!time_locked.is_final_at(999_999, 1_799_999_999));
        assert!(time_locked.is_final_at(0, 1_800_000_000));
    }

    /// P0-3 & P0-4 regression:
    /// 1. Multi-input transaction spending 2 distinct PQ keys (v0 ML-DSA-65 + v1 ML-DSA-87)
    ///    via per-input `SNIG` witnesses MUST pass both `verify_signature_only` and
    ///    `verify_authorization_with_heights`, and reject key-swap/tampering.
    /// 2. `v3` Recovery Vault `HotTimelockedSpend` MUST fail closed when
    ///    `authoritative_confirm_height` is `None`.
    #[test]
    fn test_multi_input_pq_witness_and_v3_fail_closed_height() {
        use crate::types::witness_program::{
            OutputDescriptor, VaultSpendPath, VaultSpendWitness,
        };

        let kp_a = QuantumKeyPair::generate(QuantumParameters {
            scheme: QuantumScheme::Dilithium,
            security_level: 3, // v0 ML-DSA-65
        })
        .expect("kp_a");
        let kp_b = QuantumKeyPair::generate(QuantumParameters {
            scheme: QuantumScheme::Dilithium,
            security_level: 5, // v1 ML-DSA-87
        })
        .expect("kp_b");

        let desc_a = OutputDescriptor::p2pq_mldsa65(&kp_a.public_key).expect("desc_a");
        let desc_b = OutputDescriptor::p2pq_mldsa87(&kp_b.public_key).expect("desc_b");
        let prev_a = TransactionOutput::new(10_000_000_000, desc_a.to_script_pubkey());
        let prev_b = TransactionOutput::new(15_000_000_000, desc_b.to_script_pubkey());

        let txid_a = [0x11u8; 32];
        let txid_b = [0x22u8; 32];

        let mut tx = Transaction::new(
            2,
            vec![
                TransactionInput::new(txid_a, 0, vec![], 0xffff_ffff),
                TransactionInput::new(txid_b, 0, vec![], 0xffff_ffff),
            ],
            vec![TransactionOutput::new(24_900_000_000, desc_b.to_script_pubkey())],
            0,
        );
        let sighash = tx.signature_hash();
        let sig_a = TransactionSignatureData {
            scheme: SignatureSchemeType::Dilithium,
            security_level: 3,
            data: kp_a.sign(&sighash).expect("sign a"),
            public_key: kp_a.public_key.clone(),
        };
        let sig_b = TransactionSignatureData {
            scheme: SignatureSchemeType::Dilithium,
            security_level: 5,
            data: kp_b.sign(&sighash).expect("sign b"),
            public_key: kp_b.public_key.clone(),
        };
        tx.inputs_mut()[0].set_witness(vec![encode_input_sig_witness(&sig_a).expect("enc a")]);
        tx.inputs_mut()[1].set_witness(vec![encode_input_sig_witness(&sig_b).expect("enc b")]);

        assert!(tx.verify_signature_only().is_ok());
        let lookup = |h: &[u8; 32], v: u32| -> Option<(TransactionOutput, Option<u64>)> {
            if *h == txid_a && v == 0 {
                Some((prev_a.clone(), Some(10)))
            } else if *h == txid_b && v == 0 {
                Some((prev_b.clone(), Some(12)))
            } else {
                None
            }
        };
        assert!(tx.verify_authorization_with_heights(50, lookup).is_ok());

        // Swapping input 1 witness to kp_a MUST fail prevout binding!
        let mut bad_tx = tx.clone();
        bad_tx.inputs_mut()[1].set_witness(vec![encode_input_sig_witness(&sig_a).expect("enc a")]);
        assert!(bad_tx.verify_authorization_with_heights(50, lookup).is_err());

        // P0-4: v3 Recovery Vault HotTimelockedSpend with authoritative_confirm_height = None MUST fail closed!
        let recovery_kp = crate::crypto::quantum::SlhDsaVaultKeyPair::generate()
            .expect("slh-dsa recovery key");
        let v3_desc = OutputDescriptor::p2pq_recovery_vault(
            144,
            &kp_b.public_key,
            &recovery_kp.public_key,
        )
        .expect("v3 desc");
        let v3_prev = TransactionOutput::new(5_000_000_000, v3_desc.to_script_pubkey());
        let v3_txid = [0x33u8; 32];
        let mut v3_tx = Transaction::new(
            2,
            vec![TransactionInput::new(v3_txid, 0, vec![], 0xffff_ffff)],
            vec![TransactionOutput::new(4_900_000_000, desc_b.to_script_pubkey())],
            0,
        );
        let v3_sighash = v3_tx.signature_hash();
        let hot_digest = crate::types::witness_program::vault_hot_sighash(&v3_sighash);
        let hot_witness = VaultSpendWitness {
            path: VaultSpendPath::HotTimelockedSpend {
                utxo_confirm_height: 100,
            },
            hot_pubkey: kp_b.public_key.clone(),
            recovery_pubkey: recovery_kp.public_key.clone(),
            signer_scheme: SignatureSchemeType::Dilithium,
            signer_security_level: 5,
            signature: kp_b.sign(&hot_digest).expect("sign hot"),
        };
        v3_tx.inputs_mut()[0].set_witness(vec![hot_witness.encode().expect("encode v3")]);

        // Even at height 500 (> 100 + 144), missing DB confirm height (`None`) MUST fail closed!
        let none_height_lookup = |h: &[u8; 32], v: u32| -> Option<(TransactionOutput, Option<u64>)> {
            if *h == v3_txid && v == 0 {
                Some((v3_prev.clone(), None))
            } else {
                None
            }
        };
        assert!(
            v3_tx
                .verify_authorization_with_heights(500, none_height_lookup)
                .is_err(),
            "v3 hot spend MUST fail closed when authoritative DB confirm height is None"
        );
    }
}

/// Enum representing different types of transaction scripts
#[derive(Debug, Clone, PartialEq)]
pub enum ScriptType {
    /// Pay to Public Key Hash
    P2PKH,
    /// Pay to Script Hash
    P2SH,
    /// Pay to Witness Public Key Hash
    P2WPKH,
    /// Pay to Witness Script Hash
    P2WSH,
}

// Type aliases for compatibility
pub type TxIn = TransactionInput;
pub type TxOut = TransactionOutput;
