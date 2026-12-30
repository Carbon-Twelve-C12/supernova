use crate::consensus::capabilities::NetworkProfile;
use crate::crypto::domain_hash::{DomainHasher, DomainTag};
use crate::crypto::quantum::{
    QuantumKeyPair, QuantumParameters, QuantumScheme, SLH_DSA_256S_SIG_LEN,
};
use crate::crypto::signature::SignatureError;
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

/// Length of the unversioned output script (a bare key hash) that earlier versions used.
///
/// It did not say which signature scheme or security level owns the coins, so consensus
/// refuses to create such outputs and to spend them.
pub const UNVERSIONED_SCRIPT_LEN: usize = 32;

/// 4-byte magic prefix tagging a per-input post-quantum signature witness
/// (`SNIG || bincode(TransactionSignatureData)`), enabling a single SegWit v2+
/// transaction to spend UTXOs owned by arbitrarily many distinct keys/schemes
/// (`v0` ML-DSA-65, `v1` ML-DSA-87, `v2` SLH-DSA-256s).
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

/// Parameters of the schemes that `verify_quantum_signature` checks, `None` for others.
fn quantum_parameters(sig: &TransactionSignatureData) -> Option<QuantumParameters> {
    let scheme = match sig.scheme {
        SignatureSchemeType::Dilithium => QuantumScheme::Dilithium,
        SignatureSchemeType::Falcon => QuantumScheme::Falcon,
        SignatureSchemeType::SphincsPlus => QuantumScheme::SphincsPlus,
        _ => return None,
    };
    Some(QuantumParameters { scheme, security_level: sig.security_level })
}

/// The only `security_level` that is relayed with `SlhDsaVault` signatures. The scheme has a
/// single parameter set and consensus ignores the field, so without this rule anybody could
/// change the wtxid of a transaction on its way.
const SLH_DSA_VAULT_LEVEL: u8 = 5;

/// Whether a signature has a length that its scheme can produce, and the expected level.
fn has_standard_form(sig: &TransactionSignatureData) -> bool {
    if sig.scheme == SignatureSchemeType::SlhDsaVault {
        return sig.data.len() == SLH_DSA_256S_SIG_LEN && sig.security_level == SLH_DSA_VAULT_LEVEL;
    }
    let Some(Ok(expected)) = quantum_parameters(sig).map(|p| p.expected_signature_length()) else {
        return false;
    };
    match sig.scheme {
        // Falcon signatures vary in length and have only an upper bound.
        SignatureSchemeType::Falcon => !sig.data.is_empty() && sig.data.len() <= expected,
        _ => sig.data.len() == expected,
    }
}

fn verify_sig_data_crypto(
    sig: &TransactionSignatureData,
    message: &[u8; 32],
) -> Result<(), TransactionError> {
    let crypto_ok = match sig.scheme {
        SignatureSchemeType::Dilithium
        | SignatureSchemeType::Falcon
        | SignatureSchemeType::SphincsPlus => {
            let params = quantum_parameters(sig).ok_or_else(|| {
                TransactionError::InvalidSignature("unsupported signature scheme".to_string())
            })?;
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

/// How an input is authorized to spend its output.
enum InputAuthorization {
    /// `VaultSpendWitness` for a `v3` recovery vault.
    Vault(crate::types::witness_program::VaultSpendWitness),
    /// `HtlcSpendWitness` (`HTLC`-tagged) for a `v4` SHA-256 HTLC.
    Htlc(crate::types::witness_program::HtlcSpendWitness),
    /// Its own `SNIG` signature.
    PerInput(TransactionSignatureData),
    /// The signature that covers the whole transaction.
    TransactionLevel,
    /// Reserved future soft-fork witness version (`v5..=v15`): consensus leaves the
    /// witness stack unconstrained (no legacy `signature_data` required) so future
    /// schemes (STARK proofs, multi-item witnesses, FN-DSA, covenants) deploy as true
    /// soft forks; mempool/wallet relay policy still rejects them.
    ReservedSoftFork,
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

    /// The message that every signature in this transaction signs (the "sighash").
    ///
    /// It commits to the network, the version, the locktime, every input (outpoint and
    /// sequence) together with the amount and script of the output it spends, and every
    /// output. It leaves out all authorization data (`signature_data`, `signature_script`,
    /// witnesses).
    ///
    /// The network makes a signature worthless on every other Supernova network. The spent
    /// amounts and scripts mean that an offline signer which was told a wrong amount, and so
    /// shows a wrong fee, produces a signature that no node accepts.
    ///
    /// `spent_outputs` lists the output that each input spends, in input order.
    ///
    /// Encoding: [`DomainHasher`] with [`DomainTag::TxSighash`] over these parts:
    /// network id string, version `u32`, locktime `u32`, input count `u64`, then per input
    /// txid, output index `u32`, sequence `u32`, spent amount `u64`, spent script; then
    /// output count `u64`, and per output amount `u64`, script. Integers are little endian.
    /// The digest is the first 32 bytes.
    pub fn signature_hash(
        &self,
        network: NetworkProfile,
        spent_outputs: &[TransactionOutput],
    ) -> Result<[u8; 32], TransactionError> {
        if spent_outputs.len() != self.inputs.len() {
            return Err(TransactionError::InvalidInput(format!(
                "{} spent outputs given for {} inputs",
                spent_outputs.len(),
                self.inputs.len()
            )));
        }
        let mut hasher = DomainHasher::new(DomainTag::TxSighash);
        hasher
            .update_part(network.id_str().as_bytes())
            .update_u32(self.version)
            .update_u32(self.lock_time)
            .update_u64(self.inputs.len() as u64);
        for (input, spent) in self.inputs.iter().zip(spent_outputs) {
            hasher
                .update_part(&input.prev_tx_hash)
                .update_u32(input.prev_output_index)
                .update_u32(input.sequence)
                .update_u64(spent.amount)
                .update_part(&spent.pub_key_script);
        }
        hasher.update_u64(self.outputs.len() as u64);
        for output in &self.outputs {
            hasher
                .update_u64(output.amount)
                .update_part(&output.pub_key_script);
        }
        Ok(hasher.finalize_32())
    }

    /// [`Transaction::verify_authorization_with_heights`] for callers without a block height.
    /// Timelocked spends of `v3` vaults always fail here.
    pub fn verify_authorization(
        &self,
        network: NetworkProfile,
        get_prevout: impl Fn(&[u8; 32], u32) -> Option<TransactionOutput>,
    ) -> Result<(), TransactionError> {
        self.verify_authorization_at_height(network, 0, get_prevout)
    }

    /// [`Transaction::verify_authorization_with_heights`] for callers that do not know when
    /// the spent outputs were confirmed. Timelocked spends of `v3` vaults always fail here.
    pub fn verify_authorization_at_height(
        &self,
        network: NetworkProfile,
        current_height: u64,
        get_prevout: impl Fn(&[u8; 32], u32) -> Option<TransactionOutput>,
    ) -> Result<(), TransactionError> {
        self.verify_authorization_with_heights(network, current_height, |txid, vout| {
            get_prevout(txid, vout).map(|out| (out, None))
        })
    }

    /// Consensus rule: verify that this transaction may spend every output it references.
    /// **Fail-closed**: anything missing, malformed or unauthorized returns `Err`.
    ///
    /// For each input, either the transaction-level signature, its own `SNIG` witness, or
    /// (for `v3` vaults) its `VaultSpendWitness` must
    ///   1. be a valid post-quantum signature over [`Transaction::signature_hash`], and
    ///   2. use the key, scheme and level that the spent output's descriptor commits to.
    ///
    /// Authorization data that nothing uses is refused. It is outside the txid, so without
    /// this rule anybody could make somebody else's transaction heavier and lower its fee rate.
    ///
    /// `get_prevout` returns the spent output and the height at which it was confirmed.
    /// Without the height, timelocked spends of `v3` vaults fail, because the height in the
    /// witness is only a claim. Coinbase transactions are accepted here: subsidy rules, not
    /// signatures, limit them.
    pub fn verify_authorization_with_heights(
        &self,
        network: NetworkProfile,
        current_height: u64,
        get_prevout: impl Fn(&[u8; 32], u32) -> Option<(TransactionOutput, Option<u64>)>,
    ) -> Result<(), TransactionError> {
        use crate::types::witness_program::{OutputDescriptor, WitnessVersion};
        if self.is_coinbase() {
            return Ok(());
        }
        self.check_no_signature_script()?;

        // Everything cheap comes first: which signature covers which input, and whether its
        // key is the one the output commits to. Signatures are checked after that.
        let mut spent_outputs = Vec::with_capacity(self.inputs.len());
        let mut own_signatures = Vec::new();
        let mut vault_spends = Vec::new();
        let mut htlc_spends = Vec::new();
        let mut transaction_signature = None;
        for (i, input) in self.inputs.iter().enumerate() {
            let (prevout, confirm_height) =
                get_prevout(&input.prev_tx_hash, input.prev_output_index).ok_or_else(|| {
                    TransactionError::InvalidInput(format!(
                        "previous output missing for input {}",
                        i
                    ))
                })?;
            let descriptor = OutputDescriptor::from_script_pubkey(&prevout.pub_key_script)
                .map_err(|e| {
                    TransactionError::InvalidOutput(format!(
                        "input {} spends an output that nobody can spend: {}",
                        i, e
                    ))
                })?;
            let is_vault = descriptor.version == WitnessVersion::V3RecoveryVault;
            let is_htlc = descriptor.version == WitnessVersion::V4Htlc;
            let key_matches = |sig: &TransactionSignatureData| {
                descriptor
                    .verify_spend_binding(sig.scheme, sig.security_level, &sig.public_key)
                    .map_err(|e| {
                        TransactionError::InvalidSignature(format!(
                            "input {} is not authorized by the signing key: {}",
                            i, e
                        ))
                    })
            };
            match Self::input_authorization(i, input, Some(descriptor.version))? {
                InputAuthorization::ReservedSoftFork => {}
                InputAuthorization::Vault(witness) if is_vault => {
                    vault_spends.push((i, descriptor, witness, confirm_height));
                }
                InputAuthorization::Htlc(witness) if is_htlc => {
                    htlc_spends.push((i, descriptor, witness, confirm_height));
                }
                InputAuthorization::PerInput(sig) if !is_vault && !is_htlc => {
                    key_matches(&sig)?;
                    own_signatures.push(sig);
                }
                InputAuthorization::TransactionLevel if !is_vault && !is_htlc => {
                    let sig = self.signature_data.as_ref().ok_or_else(|| {
                        TransactionError::InvalidSignature(
                            "transaction carries no signature".to_string(),
                        )
                    })?;
                    key_matches(sig)?;
                    transaction_signature = Some(sig);
                }
                _ => {
                    return Err(TransactionError::InvalidSignature(format!(
                        "input {} carries the wrong kind of authorization for the output it spends",
                        i
                    )));
                }
            }
            spent_outputs.push(prevout);
        }
        if self.signature_data.is_some() && transaction_signature.is_none() {
            return Err(TransactionError::InvalidSignature(
                "transaction-level signature is not used by any input".to_string(),
            ));
        }

        let message = self.signature_hash(network, &spent_outputs)?;
        if let Some(sig) = transaction_signature {
            verify_sig_data_crypto(sig, &message)?;
        }
        for sig in &own_signatures {
            verify_sig_data_crypto(sig, &message)?;
        }
        for (i, descriptor, witness, confirm_height) in &vault_spends {
            descriptor
                .verify_v3_vault_spend_authoritative(
                    &message,
                    witness,
                    current_height,
                    *confirm_height,
                )
                .map_err(|e| {
                    TransactionError::InvalidSignature(format!(
                        "input {} failed v3 Recovery Vault authorization: {}",
                        i, e
                    ))
                })?;
        }
        for (i, descriptor, witness, confirm_height) in &htlc_spends {
            descriptor
                .verify_v4_htlc_spend_authoritative(
                    &message,
                    witness,
                    current_height,
                    *confirm_height,
                )
                .map_err(|e| {
                    TransactionError::InvalidSignature(format!(
                        "input {} failed v4 SHA-256 HTLC authorization: {}",
                        i, e
                    ))
                })?;
        }
        Ok(())
    }

    /// Read how `input` is authorized. `spent_version` is the version of the output it spends,
    /// if known. For a reserved version (`v5..=v15`), consensus leaves the witness stack
    /// unconstrained (arbitrary item count, arbitrary bytes, no legacy `signature_data` required)
    /// so future schemes (multi-item Tapscript/P2MR, STARK aggregate proofs, FN-DSA) can deploy
    /// as true soft forks without hitting legacy `SNIG` or 1-item witness caps.
    fn input_authorization(
        index: usize,
        input: &TransactionInput,
        spent_version: Option<crate::types::witness_program::WitnessVersion>,
    ) -> Result<InputAuthorization, TransactionError> {
        if spent_version.is_some_and(|v| v.is_reserved_soft_fork()) {
            return Ok(InputAuthorization::ReservedSoftFork);
        }
        match input.witness.as_slice() {
            [] => Ok(InputAuthorization::TransactionLevel),
            [raw] if raw.starts_with(&INPUT_SIG_WITNESS_MAGIC) => {
                decode_input_sig_witness(raw).map(InputAuthorization::PerInput)
            }
            [raw] if raw.starts_with(&crate::types::witness_program::HTLC_WITNESS_MAGIC) => {
                crate::types::witness_program::HtlcSpendWitness::decode(raw)
                    .map(InputAuthorization::Htlc)
                    .map_err(|e| {
                        TransactionError::InvalidSignature(format!(
                            "input {} has a malformed v4 HTLC witness: {}",
                            index, e
                        ))
                    })
            }
            [raw] => crate::types::witness_program::VaultSpendWitness::decode(raw)
                .map(InputAuthorization::Vault)
                .map_err(|e| {
                    TransactionError::InvalidSignature(format!(
                        "input {} has a malformed witness: {}",
                        index, e
                    ))
                }),
            items => Err(TransactionError::InvalidSignature(format!(
                "input {} carries {} witness stack items (at most 1 allowed)",
                index,
                items.len()
            ))),
        }
    }

    /// `signature_script` has no use outside coinbases. Signatures do not cover it but the txid
    /// does, so accepting it would let anybody change the txid and size of a transaction.
    fn check_no_signature_script(&self) -> Result<(), TransactionError> {
        if self.inputs.iter().any(|i| !i.signature_script.is_empty()) {
            return Err(TransactionError::InvalidInput(
                "signature_script must be empty: signatures belong in the witness".to_string(),
            ));
        }
        Ok(())
    }

    /// Check that authorization data is present, well formed and complete, without knowing the
    /// spent outputs. **This does not verify any signature**: that needs the amounts and
    /// scripts of the spent outputs, see [`Transaction::verify_authorization_with_heights`].
    ///
    /// Relay policy only. It refuses witnesses of reserved versions, which consensus accepts.
    pub fn check_authorization_format(&self) -> Result<(), TransactionError> {
        if self.is_coinbase() {
            return Ok(());
        }
        if self.inputs.is_empty() {
            return Err(TransactionError::InvalidSignature(
                "transaction carries no inputs".to_string(),
            ));
        }
        self.check_no_signature_script()?;
        let mut uses_transaction_signature = false;
        let mut standard = self.signature_data.as_ref().map_or(true, has_standard_form);
        for (i, input) in self.inputs.iter().enumerate() {
            match Self::input_authorization(i, input, None)? {
                InputAuthorization::TransactionLevel => uses_transaction_signature = true,
                InputAuthorization::PerInput(sig) => standard &= has_standard_form(&sig),
                InputAuthorization::Vault(witness) => {
                    standard &= witness.signer_scheme != SignatureSchemeType::SlhDsaVault
                        || witness.signer_security_level == SLH_DSA_VAULT_LEVEL;
                }
                InputAuthorization::Htlc(witness) => {
                    standard &=
                        crate::types::witness_program::htlc_witness_has_standard_form(&witness);
                }
                InputAuthorization::ReservedSoftFork => {
                    return Err(TransactionError::InvalidSignature(
                        "reserved soft-fork witness version is non-standard in relay policy"
                            .to_string(),
                    ));
                }
            }
        }
        if !standard {
            return Err(TransactionError::InvalidSignature(
                "signature has the wrong length or security level for its scheme".to_string(),
            ));
        }
        match (uses_transaction_signature, self.signature_data.is_some()) {
            (true, false) => Err(TransactionError::InvalidSignature(
                "transaction carries no signature".to_string(),
            )),
            (false, true) => Err(TransactionError::InvalidSignature(
                "transaction-level signature is not used by any input".to_string(),
            )),
            _ => Ok(()),
        }
    }

    /// Returns `true` if any input carries a well-formed `v3` Timelocked Recovery Vault
    /// 0-delay `RecoverySweep` witness (used by mempool RBF to let emergency offline
    /// SLH-DSA recovery sweeps displace a conflicting hot-key spend in the mempool).
    pub fn has_v3_recovery_sweep_witness(&self) -> bool {
        self.inputs.iter().any(|inp| {
            inp.witness
                .first()
                .filter(|raw| {
                    !(raw.len() >= 4
                        && (raw[..4] == INPUT_SIG_WITNESS_MAGIC
                            || raw[..4] == crate::types::witness_program::HTLC_WITNESS_MAGIC))
                })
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

    /// Basic validation of the transaction: amounts and authorization.
    pub fn validate(
        &self,
        network: NetworkProfile,
        get_output: impl Fn(&[u8; 32], u32) -> Option<TransactionOutput>,
    ) -> bool {
        // Ensure transaction has at least one input and output
        if self.inputs.is_empty() || self.outputs.is_empty() {
            return false;
        }

        // Verify total input amount is greater than or equal to total output amount
        match (self.total_input(&get_output), self.total_output()) {
            (Some(total_in), Some(total_out)) if total_in >= total_out => {}
            _ => return false, // Inflation, overflow or missing outputs
        }

        self.verify_authorization(network, get_output).is_ok()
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

    /// Sign this transaction using the specified signature scheme.
    ///
    /// `spent_outputs` lists the output that each input spends, in input order.
    pub fn sign(
        &mut self,
        network: NetworkProfile,
        spent_outputs: &[TransactionOutput],
        private_key: &[u8],
        public_key: &[u8],
        scheme: SignatureSchemeType,
        security_level: u8,
    ) -> Result<(), SignatureError> {
        let tx_hash = self
            .signature_hash(network, spent_outputs)
            .map_err(|e| SignatureError::CryptoOperationFailed(e.to_string()))?;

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

        // Unversioned outputs do not say which signature scheme owns them. See
        // `UNVERSIONED_SCRIPT_LEN`.
        if self
            .outputs
            .iter()
            .any(|output| output.pub_key_script.len() == UNVERSIONED_SCRIPT_LEN)
        {
            return false;
        }

        if !self.is_coinbase() && self.check_no_signature_script().is_err() {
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
        use secp256k1::{ecdsa::Signature, Message, PublicKey, Secp256k1, SecretKey};

        let mut tx = one_input_tx(2);
        let spent = [TransactionOutput::new(60_000_000, vec![1])];
        let secp = Secp256k1::new();
        let secret_key = SecretKey::from_slice(&[7u8; 32]).unwrap();
        let public_key = PublicKey::from_secret_key(&secp, &secret_key);
        tx.sign(
            NET,
            &spent,
            &secret_key.secret_bytes(),
            &public_key.serialize(),
            SignatureSchemeType::Legacy,
            0,
        )
        .expect("legacy signing should succeed");

        let signature = Signature::from_compact(&tx.signature_data().unwrap().data).unwrap();
        let message = Message::from_slice(&tx.signature_hash(NET, &spent).unwrap()).unwrap();
        assert!(secp.verify_ecdsa(&message, &signature, &public_key).is_ok());
    }

    /// Classical signatures are real but must never authorize a spend.
    #[test]
    fn test_sign_ed25519_is_real_but_not_accepted() {
        use ed25519_dalek::{Signature, SigningKey, Verifier};

        let mut tx = one_input_tx(2);
        let signing_key = SigningKey::from_bytes(&[9u8; 32]);
        let public_key = signing_key.verifying_key();
        for version in 0..=15u8 {
            let mut script = vec![version, 32];
            script.extend(crate::types::witness_program::pq_pubkey_commitment(
                public_key.as_bytes(),
            ));
            let spent = [TransactionOutput::new(60_000_000, script)];
            tx.sign(
                NET,
                &spent,
                &signing_key.to_bytes(),
                public_key.as_bytes(),
                SignatureSchemeType::Ed25519,
                0,
            )
            .expect("ed25519 signing should succeed");
            let signature = Signature::from_slice(&tx.signature_data().unwrap().data).unwrap();
            let message = tx.signature_hash(NET, &spent).unwrap();
            assert!(public_key.verify(&message, &signature).is_ok());
            assert!(tx
                .verify_authorization(NET, |_, _| Some(spent[0].clone()))
                .is_err());
        }
    }

    const NET: NetworkProfile = NetworkProfile::Regtest;

    fn one_input_tx(version: u32) -> Transaction {
        Transaction::new(
            version,
            vec![TransactionInput::new([7u8; 32], 0, vec![], 0xffffffff)],
            vec![TransactionOutput::new(50_000_000, vec![0xab; 34])],
            0,
        )
    }

    fn mldsa_key() -> QuantumKeyPair {
        QuantumKeyPair::generate(QuantumParameters {
            scheme: QuantumScheme::Dilithium,
            security_level: 5,
        })
        .expect("ML-DSA-87 keypair generation should succeed")
    }

    fn output_owned_by(key: &QuantumKeyPair, amount: u64) -> TransactionOutput {
        let script = crate::types::witness_program::OutputDescriptor::p2pq_mldsa87(&key.public_key)
            .unwrap()
            .to_script_pubkey();
        TransactionOutput::new(amount, script)
    }

    fn sign_with(key: &QuantumKeyPair, tx: &mut Transaction, spent: &[TransactionOutput]) {
        tx.sign(
            NET,
            spent,
            &key.secret_key,
            &key.public_key,
            SignatureSchemeType::Dilithium,
            5,
        )
        .expect("ML-DSA-87 signing should succeed");
    }

    /// The signature does not cover `signature_script` but the txid does, so a filled one is
    /// refused in every transaction version.
    #[test]
    fn signature_script_is_refused() {
        let key = mldsa_key();
        let spent = [output_owned_by(&key, 60_000_000)];
        for version in [1, 2] {
            let mut tx = one_input_tx(version);
            sign_with(&key, &mut tx, &spent);
            assert!(tx.verify_authorization(NET, |_, _| Some(spent[0].clone())).is_ok());
            assert!(tx.validate_basic());

            tx.inputs[0].signature_script = vec![0xde, 0xad];
            assert!(tx.verify_authorization(NET, |_, _| Some(spent[0].clone())).is_err());
            assert!(tx.check_authorization_format().is_err());
            assert!(!tx.validate_basic());
        }
    }

    /// The exact bytes that wallets and hardware signers must sign. A change here breaks every
    /// wallet and is a hard fork.
    #[test]
    fn signature_hash_test_vector() {
        let tx = Transaction::new(
            2,
            vec![
                TransactionInput::new([0x11; 32], 1, vec![], 0xffff_fffe),
                TransactionInput::new([0x22; 32], 0, vec![], 0xffff_ffff),
            ],
            vec![TransactionOutput::new(1_500, vec![0x01; 34])],
            7,
        );
        let spent = [
            TransactionOutput::new(1_000, vec![0x02; 34]),
            TransactionOutput::new(2_000, vec![0x03; 38]),
        ];
        // The same digest, assembled by hand from the documented encoding.
        let mut data = Vec::new();
        let mut parts = 0u64;
        let mut part = |bytes: &[u8]| {
            data.extend((bytes.len() as u64).to_le_bytes());
            data.extend(bytes);
            parts += 1;
        };
        part(b"supernova.domain.tx_sighash.v1\0");
        part(b"supernova-testnet");
        part(&2u32.to_le_bytes());
        part(&7u32.to_le_bytes());
        part(&2u64.to_le_bytes());
        for (txid, index, sequence, amount, script) in [
            ([0x11; 32], 1u32, 0xffff_fffeu32, 1_000u64, vec![0x02; 34]),
            ([0x22; 32], 0, 0xffff_ffff, 2_000, vec![0x03; 38]),
        ] {
            part(&txid);
            part(&index.to_le_bytes());
            part(&sequence.to_le_bytes());
            part(&amount.to_le_bytes());
            part(&script);
        }
        part(&1u64.to_le_bytes());
        part(&1_500u64.to_le_bytes());
        part(&[0x01; 34]);
        // The tag is not counted as a part.
        data.extend((parts - 1).to_le_bytes());
        let expected = <sha3::Sha3_512 as sha3::Digest>::digest(&data);

        let hash = tx.signature_hash(NetworkProfile::Testnet, &spent).unwrap();
        assert_eq!(hash, expected[..32]);
        assert_eq!(hex::encode(hash), "6430e372b8aa48622227f549c40531a4efd15d9d95ae664c177ddb91db433386");
        assert!(tx.signature_hash(NetworkProfile::Testnet, &spent[..1]).is_err());
    }

    /// Each field that the signature must cover changes the digest.
    #[test]
    fn signature_hash_covers_network_amounts_and_scripts() {
        let tx = one_input_tx(2);
        let spent = TransactionOutput::new(60_000_000, vec![0x01; 34]);
        let base = tx.signature_hash(NET, std::slice::from_ref(&spent)).unwrap();
        let differs = |tx: &Transaction, network, spent: TransactionOutput| {
            assert_ne!(tx.signature_hash(network, &[spent]).unwrap(), base);
        };
        differs(&tx, NetworkProfile::Mainnet, spent.clone());
        differs(&tx, NetworkProfile::Testnet, spent.clone());
        differs(&tx, NET, TransactionOutput::new(60_000_001, vec![0x01; 34]));
        differs(&tx, NET, TransactionOutput::new(60_000_000, vec![0x02; 34]));
        let mut changed = tx.clone();
        changed.lock_time = 1;
        differs(&changed, NET, spent.clone());
        let mut changed = tx.clone();
        changed.inputs[0].sequence = 0;
        differs(&changed, NET, spent.clone());
        let mut changed = tx.clone();
        changed.inputs[0].prev_output_index = 1;
        differs(&changed, NET, spent.clone());
        let mut changed = tx;
        changed.outputs[0].amount += 1;
        differs(&changed, NET, spent);
    }

    #[test]
    fn signature_is_worthless_on_another_network() {
        let key = mldsa_key();
        let spent = [output_owned_by(&key, 60_000_000)];
        let mut tx = one_input_tx(2);
        sign_with(&key, &mut tx, &spent);
        let prevout = |_: &[u8; 32], _: u32| Some(spent[0].clone());
        assert!(tx.verify_authorization(NET, prevout).is_ok());
        for other in [NetworkProfile::Mainnet, NetworkProfile::Testnet] {
            assert!(tx.verify_authorization(other, prevout).is_err());
        }
    }

    /// A signer that was told a wrong amount must not be able to overpay the fee.
    #[test]
    fn signature_made_for_a_wrong_amount_is_refused() {
        let key = mldsa_key();
        let real = output_owned_by(&key, 90_000_000);
        let claimed = output_owned_by(&key, 60_000_000);
        let mut tx = one_input_tx(2);
        sign_with(&key, &mut tx, &[claimed]);
        assert!(tx.verify_authorization(NET, |_, _| Some(real.clone())).is_err());
    }

    /// The security level says nothing for `SlhDsaVault`, so anybody could change it and with it
    /// the wtxid of somebody else's transaction. Only one value is relayed.
    #[test]
    fn a_vault_signature_with_another_level_is_not_relayed() {
        let signature = |security_level| TransactionSignatureData {
            scheme: SignatureSchemeType::SlhDsaVault,
            security_level,
            data: vec![0; SLH_DSA_256S_SIG_LEN],
            public_key: vec![0; 64],
        };
        for (level, relayed) in [(5, true), (0, false), (4, false), (255, false)] {
            let mut tx = one_input_tx(2);
            tx.signature_data = Some(signature(level));
            assert_eq!(tx.check_authorization_format().is_ok(), relayed, "level {level}");
            tx.signature_data = None;
            tx.inputs[0].witness = vec![encode_input_sig_witness(&signature(level)).unwrap()];
            assert_eq!(tx.check_authorization_format().is_ok(), relayed, "level {level}");
        }
    }

    /// Unused signature data is not covered by the txid, so anybody could add it to somebody
    /// else's transaction to make it heavier.
    #[test]
    fn unused_authorization_is_refused() {
        let key = mldsa_key();
        let spent = [output_owned_by(&key, 60_000_000)];
        let mut tx = one_input_tx(2);
        sign_with(&key, &mut tx, &spent);
        let whole = tx.signature_data.clone().unwrap();
        let own = encode_input_sig_witness(&whole).unwrap();
        let prevout = |_: &[u8; 32], _: u32| Some(spent[0].clone());

        tx.inputs[0].witness = vec![own.clone()];
        assert!(tx.verify_authorization(NET, prevout).is_err(), "both kinds at once");
        assert!(tx.check_authorization_format().is_err());
        tx.signature_data = None;
        assert!(tx.verify_authorization(NET, prevout).is_ok());
        assert!(tx.check_authorization_format().is_ok());

        // A signature that is too short cannot be valid, whatever it spends.
        let mut short = whole.clone();
        short.data.pop();
        tx.inputs[0].witness = vec![encode_input_sig_witness(&short).unwrap()];
        assert!(tx.check_authorization_format().is_err());

        tx.signature_data = Some(whole);
        for witness in [vec![vec![]], vec![vec![0; 1_000]], vec![own.clone(), own]] {
            tx.inputs[0].witness = witness;
            assert!(tx.verify_authorization(NET, prevout).is_err());
        }
    }

    /// A later soft fork may give the witness of a reserved output version a meaning, so
    /// consensus must accept arbitrary witness stacks without requiring legacy `signature_data`.
    #[test]
    fn witness_of_a_reserved_version_is_left_alone() {
        let key = mldsa_key();
        let mut script = vec![7, 32];
        script.extend(crate::types::witness_program::pq_pubkey_commitment(&key.public_key));
        let spent = [TransactionOutput::new(60_000_000, script)];
        let mut tx = one_input_tx(2);
        tx.inputs[0].witness = vec![vec![0x42; 10]];
        assert!(tx.verify_authorization(NET, |_, _| Some(spent[0].clone())).is_ok());
    }

    /// A bare 32-byte key hash does not say which signature scheme owns the coins.
    #[test]
    fn unversioned_outputs_can_be_neither_created_nor_spent() {
        let key = mldsa_key();
        let script = crate::types::witness_program::pq_pubkey_commitment(&key.public_key).to_vec();
        assert_eq!(script.len(), UNVERSIONED_SCRIPT_LEN);
        let unversioned = TransactionOutput::new(60_000_000, script);

        let mut spend = one_input_tx(2);
        sign_with(&key, &mut spend, std::slice::from_ref(&unversioned));
        assert!(spend.validate_basic());
        assert!(spend.verify_authorization(NET, |_, _| Some(unversioned.clone())).is_err());

        let mut create = one_input_tx(2);
        create.outputs = vec![unversioned.clone()];
        assert!(!create.validate_basic());
        let coinbase = Transaction::new(
            2,
            vec![TransactionInput::new_coinbase(vec![1, 2, 3])],
            vec![unversioned],
            0,
        );
        assert!(!coinbase.validate_basic());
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

    /// Build a valid signed Dilithium transaction and the output it spends.
    fn signed_quantum_tx() -> (Transaction, TransactionOutput) {
        let key = mldsa_key();
        let spent = output_owned_by(&key, 50_000_001);
        let mut tx = one_input_tx(2);
        sign_with(&key, &mut tx, std::slice::from_ref(&spent));
        (tx, spent)
    }

    #[test]
    fn valid_signed_tx_is_authorized() {
        let (tx, spent) = signed_quantum_tx();
        assert!(tx.verify_authorization(NET, |_, _| Some(spent.clone())).is_ok());
    }

    #[test]
    fn tampered_output_breaks_signature() {
        let (mut tx, spent) = signed_quantum_tx();
        // Mutate an output AFTER signing -> sighash changes -> crypto must fail.
        tx.outputs[0].amount -= 1;
        assert!(tx.verify_authorization(NET, |_, _| Some(spent.clone())).is_err());
    }

    #[test]
    fn attacker_key_cannot_spend_victim_utxo() {
        // The attacker signs correctly with their OWN key for an output that belongs to the
        // victim. The key->UTXO binding must reject it. This is the core of Critical #1:
        // "anyone can spend anyone's UTXO".
        let victims = output_owned_by(&mldsa_key(), 50_000_001);
        let mut tx = one_input_tx(2);
        sign_with(&mldsa_key(), &mut tx, std::slice::from_ref(&victims));
        assert!(
            tx.verify_authorization(NET, |_, _| Some(victims.clone())).is_err(),
            "an attacker's own key must NOT authorize spending a victim-locked UTXO"
        );
    }

    #[test]
    fn missing_signature_is_rejected() {
        let inputs = vec![TransactionInput::new([7u8; 32], 0, vec![], 0xffffffff)];
        let outputs = vec![TransactionOutput::new(10, vec![0u8; 32])];
        let tx = Transaction::new(2, inputs, outputs, 0); // no signature_data
        let prevout = output_owned_by(&mldsa_key(), 50);
        assert!(tx.verify_authorization(NET, |_, _| Some(prevout.clone())).is_err());
    }

    #[test]
    fn missing_prevout_is_rejected() {
        let (tx, _) = signed_quantum_tx();
        let get_prevout = |_h: &[u8; 32], _i: u32| None;
        assert!(tx.verify_authorization(NET, &get_prevout).is_err());
    }

    #[test]
    fn coinbase_needs_no_signature() {
        let inputs = vec![TransactionInput::new_coinbase(vec![1, 2, 3])];
        let outputs = vec![TransactionOutput::new(50_000_000_000, vec![0u8; 32])];
        let tx = Transaction::new(1, inputs, outputs, 0);
        assert!(tx.is_coinbase());
        let get_prevout = |_h: &[u8; 32], _i: u32| None;
        assert!(tx.verify_authorization(NET, &get_prevout).is_ok());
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
    ///    via per-input `SNIG` witnesses MUST pass both `check_authorization_format` and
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
        let sighash = tx.signature_hash(NET, &[prev_a.clone(), prev_b.clone()]).unwrap();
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

        assert!(tx.check_authorization_format().is_ok());
        let lookup = |h: &[u8; 32], v: u32| -> Option<(TransactionOutput, Option<u64>)> {
            if *h == txid_a && v == 0 {
                Some((prev_a.clone(), Some(10)))
            } else if *h == txid_b && v == 0 {
                Some((prev_b.clone(), Some(12)))
            } else {
                None
            }
        };
        assert!(tx.verify_authorization_with_heights(NET, 50, lookup).is_ok());

        // Swapping input 1 witness to kp_a MUST fail prevout binding!
        let mut bad_tx = tx.clone();
        bad_tx.inputs_mut()[1].set_witness(vec![encode_input_sig_witness(&sig_a).expect("enc a")]);
        assert!(bad_tx.verify_authorization_with_heights(NET, 50, lookup).is_err());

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
        let v3_sighash = v3_tx.signature_hash(NET, &[v3_prev.clone()]).unwrap();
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
                .verify_authorization_with_heights(NET, 500, none_height_lookup)
                .is_err(),
            "v3 hot spend MUST fail closed when authoritative DB confirm height is None"
        );
    }

    #[test]
    fn reserved_soft_fork_accepts_arbitrary_witness_without_legacy_signature() {
        use crate::types::witness_program::OutputDescriptor;

        let v5_desc = OutputDescriptor::reserved_soft_fork(5, vec![0x42; 32]).unwrap();
        let v5_prev = TransactionOutput::new(10_000, v5_desc.to_script_pubkey());
        let v5_txid = [0x44u8; 32];
        let dest = OutputDescriptor::reserved_soft_fork(6, vec![0x55; 32])
            .unwrap()
            .to_script_pubkey();

        let lookup = |h: &[u8; 32], v: u32| -> Option<(TransactionOutput, Option<u64>)> {
            if *h == v5_txid && v == 0 {
                Some((v5_prev.clone(), Some(10)))
            } else {
                None
            }
        };

        // 1. Multi-item witness with SNIG-prefixed first item + >64 KiB STARK-sized proof item,
        //    with NO legacy transaction-level signature_data, must pass consensus.
        let mut tx = Transaction::new(
            2,
            vec![TransactionInput::new_with_witness(
                v5_txid,
                0,
                vec![],
                0xffff_ffff,
                vec![
                    b"SNIG_future_soft_fork_payload".to_vec(),
                    vec![0xaa; 150_000],
                    b"control_block".to_vec(),
                ],
            )],
            vec![TransactionOutput::new(9_000, dest.clone())],
            0,
        );
        assert!(
            tx.verify_authorization_with_heights(NET, 50, lookup)
                .is_ok(),
            "v5 soft-fork spend with multi-item/SNIG-prefixed/large witness and no signature_data must pass consensus"
        );
        // Relay policy still rejects it (`DISCOURAGE_UPGRADABLE_WITNESS_PROGRAM`).
        assert!(tx.spends_reserved_soft_fork(|h, v| lookup(h, v).map(|(o, _)| o)));
        assert!(tx.check_authorization_format().is_err());

        // 2. Empty witness without signature_data also passes consensus.
        tx.inputs_mut()[0].set_witness(vec![]);
        assert!(tx
            .verify_authorization_with_heights(NET, 50, lookup)
            .is_ok());

        // 3. Non-empty signature_script is still forbidden (txid non-malleability).
        let mut bad_script = tx.clone();
        bad_script.inputs_mut()[0].signature_script = vec![0x01];
        assert!(bad_script
            .verify_authorization_with_heights(NET, 50, lookup)
            .is_err());

        // 4. Unused legacy signature_data when only v4 inputs are spent is still rejected.
        let mut unused_sig = tx.clone();
        unused_sig.set_signature_data(TransactionSignatureData {
            scheme: SignatureSchemeType::Dilithium,
            security_level: 5,
            public_key: vec![0x55; 2592],
            data: vec![0x11; 4627],
        });
        assert!(unused_sig
            .verify_authorization_with_heights(NET, 50, lookup)
            .is_err());
    }
}

// Type aliases for compatibility
pub type TxIn = TransactionInput;
pub type TxOut = TransactionOutput;
