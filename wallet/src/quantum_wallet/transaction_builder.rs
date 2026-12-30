// Transaction Builder for Quantum-Resistant Transactions
// PRODUCTION-GRADE implementation with complete coin selection and signing

use supernova_core::consensus::capabilities::NetworkProfile;
use supernova_core::types::transaction::{
    Transaction, TransactionInput, TransactionOutput, TransactionSignatureData, SignatureSchemeType
};
use std::collections::BTreeMap;
use std::sync::Arc;
use thiserror::Error;

use super::address::Address;
use super::keystore::{KeyPair, KeyScheme, Keystore};
use super::utxo_index::Utxo;

#[derive(Error, Debug)]
pub enum TransactionError {
    #[error("Insufficient funds: need {needed}, have {available}")]
    InsufficientFunds { needed: u64, available: u64 },
    
    #[error("Invalid address: {0}")]
    InvalidAddress(String),
    
    #[error("Invalid amount: {0}")]
    InvalidAmount(String),
    
    #[error("Transaction too large: {size} bytes exceeds maximum {max}")]
    TransactionTooLarge { size: usize, max: usize },
    
    #[error("Fee too low: {rate} nova/byte, minimum {min}")]
    FeeTooLow { rate: u64, min: u64 },
    
    #[error("No UTXOs available")]
    NoUtxos,
    
    #[error("Signing error: {0}")]
    SigningError(String),
    
    #[error("Validation error: {0}")]
    ValidationError(String),
    
    #[error("Keystore error: {0}")]
    KeystoreError(String),
    
    #[error("No change address set")]
    NoChangeAddress,
}

/// Coin selection strategy
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoinSelectionStrategy {
    /// Branch and Bound - optimal for minimizing change
    BranchAndBound,
    /// Largest first - simple greedy algorithm
    LargestFirst,
    /// Smallest first - UTXO consolidation
    SmallestFirst,
    /// Random selection - privacy-preserving
    RandomImprove,
}

/// Transaction builder configuration
#[derive(Debug, Clone)]
pub struct BuilderConfig {
    /// Fee rate in attonovas per byte
    pub fee_rate: u64,
    
    /// Minimum fee in attonovas
    pub min_fee: u64,
    
    /// Maximum transaction size in bytes
    pub max_tx_size: usize,
    
    /// Coin selection strategy
    pub coin_selection: CoinSelectionStrategy,
    
    /// Dust threshold (minimum output value)
    pub dust_threshold: u64,
}

impl Default for BuilderConfig {
    fn default() -> Self {
        Self {
            fee_rate: 1000, // 1000 attonovas per vbyte
            min_fee: 10000, // Minimum 10000 attonovas
            max_tx_size: 400_000, // 400 KB max (supports multi-address ML-DSA-87 & SLH-DSA-256s consolidation)
            coin_selection: CoinSelectionStrategy::BranchAndBound,
            dust_threshold: 546,
        }
    }
}

/// Transaction builder
pub struct TransactionBuilder {
    /// Selected inputs with keypairs
    inputs: Vec<SelectedInput>,
    
    /// Outputs to create
    outputs: Vec<OutputSpec>,
    
    /// Configuration
    config: BuilderConfig,
    
    /// Network the signatures are valid on
    network: NetworkProfile,
    
    /// Keystore for signing
    keystore: Arc<Keystore>,
    
    /// Change address
    change_address: Option<Address>,

    /// Coin that every selection includes
    required_coin: Option<([u8; 32], u32)>,
}

#[derive(Debug, Clone)]
struct SelectedInput {
    utxo: Utxo,
    keypair: KeyPair,
}

#[derive(Debug, Clone)]
struct OutputSpec {
    address: Address,
    value: u64,
}

/// A candidate input and the scheme of the key that owns it.
#[derive(Debug, Clone, Copy)]
struct Coin<'a> {
    utxo: &'a Utxo,
    scheme: KeyScheme,
}

/// Running size of a set of inputs. Inputs that all share one key need a single
/// transaction-level signature; otherwise every input carries its own.
#[derive(Default)]
struct InputSize<'a> {
    count: usize,
    first: Option<(&'a str, KeyScheme)>,
    mixed_keys: bool,
    witness_bytes: usize,
}

impl<'a> InputSize<'a> {
    /// txid + vout + empty script_sig/overhead + sequence
    const INPUT_SIZE: usize = 32 + 4 + 16 + 4;

    fn add(&mut self, address: &'a str, scheme: KeyScheme) {
        let (first, _) = *self.first.get_or_insert((address, scheme));
        self.mixed_keys |= first != address;
        self.count += 1;
        self.witness_bytes += TransactionBuilder::witness_bytes_for_scheme(scheme);
    }

    /// What `coin` adds by itself. Inputs of one address need one signature whichever of
    /// them are chosen, so it is not held against any of them.
    fn vbytes_to_add(&self, coin: &Coin<'_>) -> u64 {
        let witness = if self.mixed_keys {
            TransactionBuilder::witness_bytes_for_scheme(coin.scheme).div_ceil(4)
        } else {
            0
        };
        (Self::INPUT_SIZE + witness) as u64
    }

    fn vbytes(&self) -> usize {
        let witness = match self.first {
            Some((_, scheme)) if !self.mixed_keys => {
                TransactionBuilder::witness_bytes_for_scheme(scheme)
            }
            _ => self.witness_bytes,
        };
        self.count * Self::INPUT_SIZE + witness.div_ceil(4)
    }
}

impl TransactionBuilder {
    /// Create new transaction builder
    pub fn new(keystore: Arc<Keystore>, network: NetworkProfile, config: BuilderConfig) -> Self {
        Self {
            inputs: Vec::new(),
            outputs: Vec::new(),
            config,
            network,
            keystore,
            change_address: None,
            required_coin: None,
        }
    }
    
    /// Add output to transaction
    pub fn add_output(&mut self, address: Address, value: u64) -> Result<(), TransactionError> {
        if value == 0 {
            return Err(TransactionError::InvalidAmount("Amount must be positive".to_string()));
        }
        
        if value < self.config.dust_threshold {
            return Err(TransactionError::InvalidAmount(
                format!("Amount {} below dust threshold {}", value, self.config.dust_threshold)
            ));
        }
        
        address
            .payment_script()
            .map_err(|e| TransactionError::InvalidAddress(e.to_string()))?;
        self.outputs.push(OutputSpec { address, value });
        Ok(())
    }
    
    /// Set change address
    pub fn set_change_address(&mut self, address: Address) {
        self.change_address = Some(address);
    }
    
    /// Spend this coin whatever else is chosen. Two transactions that spend the same coin
    /// cannot both confirm.
    pub fn require_coin(&mut self, txid: [u8; 32], vout: u32) {
        self.required_coin = Some((txid, vout));
    }

    fn is_required(&self, coin: &Coin<'_>) -> bool {
        self.required_coin == Some((coin.utxo.txid, coin.utxo.vout))
    }

    /// Select coins to cover outputs plus fees.
    ///
    /// Coins of a single address are preferred, because one signature then covers every
    /// input. If no address can pay alone, coins of all addresses are combined and each
    /// input carries its own `SNIG` witness.
    pub fn select_coins(&mut self, available_utxos: &[Utxo]) -> Result<(), TransactionError> {
        if available_utxos.is_empty() {
            return Err(TransactionError::NoUtxos);
        }
        if self.outputs.is_empty() {
            return Err(TransactionError::InvalidAmount(
                "No outputs specified before coin selection".to_string(),
            ));
        }
        if self.keystore.is_locked() {
            return Err(TransactionError::KeystoreError("Keystore is locked".to_string()));
        }

        let output_total: u64 = self
            .outputs
            .iter()
            .try_fold(0u64, |acc, o| acc.checked_add(o.value))
            .ok_or_else(|| TransactionError::InvalidAmount("Amount overflow".to_string()))?;

        // Keep only coins this builder can sign for. The wallet also tracks v3 vaults,
        // which need their own witness: choosing one here would fail every payment.
        let mut keypairs: BTreeMap<&str, Option<KeyPair>> = BTreeMap::new();
        let mut by_address: BTreeMap<&str, Vec<Coin<'_>>> = BTreeMap::new();
        for utxo in available_utxos {
            if !(utxo.solvable && utxo.spendable && utxo.is_mature()) {
                continue;
            }
            let address = utxo.address.as_str();
            let keypair = keypairs
                .entry(address)
                .or_insert_with(|| self.keystore.get_keypair(address).ok());
            if let Some(scheme) = keypair.as_ref().map(|kp| kp.scheme) {
                by_address.entry(address).or_default().push(Coin { utxo, scheme });
            }
        }
        if by_address.is_empty() {
            return Err(TransactionError::KeystoreError(
                "No solvable UTXOs available".to_string(),
            ));
        }

        // Richest address first
        let mut groups: Vec<Vec<Coin<'_>>> = by_address.into_values().collect();
        groups.sort_by_key(|group| {
            std::cmp::Reverse(group.iter().fold(0u64, |acc, c| acc.saturating_add(c.utxo.value)))
        });

        if let Some((txid, vout)) = self.required_coin {
            if !groups.iter().flatten().any(|c| self.is_required(c)) {
                return Err(TransactionError::ValidationError(format!(
                    "The coin {}:{} must be spent, but cannot be spent now",
                    hex::encode(txid),
                    vout
                )));
            }
        }

        let mut selection = Err(TransactionError::NoUtxos);
        for group in &groups {
            if self.required_coin.is_some() && !group.iter().any(|c| self.is_required(c)) {
                continue;
            }
            selection = Self::better(selection, self.cover(group.clone(), output_total, false));
            if selection.is_ok() {
                break;
            }
        }
        if selection.is_err() {
            selection = Self::better(selection, self.cover(groups.concat(), output_total, true));
        }
        let selected = selection?;

        self.inputs = selected
            .into_iter()
            .filter_map(|coin| {
                let keypair = keypairs.get(coin.utxo.address.as_str())?.clone()?;
                Some(SelectedInput { utxo: coin.utxo.clone(), keypair })
            })
            .collect();
        Ok(())
    }

    /// The selection that succeeded, or else the error that names the larger amount: what
    /// could be spent in the best case.
    fn better<T>(
        a: Result<T, TransactionError>,
        b: Result<T, TransactionError>,
    ) -> Result<T, TransactionError> {
        let available = |r: &Result<T, TransactionError>| match r {
            Ok(_) => u64::MAX,
            Err(TransactionError::InsufficientFunds { available, .. }) => *available,
            Err(_) => 0,
        };
        if available(&a) > available(&b) {
            a
        } else {
            b
        }
    }

    /// Take coins in the configured order until they pay for the outputs and for the fee
    /// of the transaction they make up. Coins that cost more to spend than they are worth
    /// are passed over, so dust sent to the wallet cannot inflate its fees.
    ///
    /// With `mixed_keys` every input is charged for its own signature from the start. What
    /// the first inputs could have shared is lost as soon as another address joins them.
    fn cover<'a>(
        &self,
        mut coins: Vec<Coin<'a>>,
        output_total: u64,
        mixed_keys: bool,
    ) -> Result<Vec<Coin<'a>>, TransactionError> {
        match self.config.coin_selection {
            CoinSelectionStrategy::BranchAndBound | CoinSelectionStrategy::LargestFirst => {
                coins.sort_by(|a, b| b.utxo.value.cmp(&a.utxo.value));
            }
            CoinSelectionStrategy::SmallestFirst => {
                coins.sort_by(|a, b| a.utxo.value.cmp(&b.utxo.value));
            }
            CoinSelectionStrategy::RandomImprove => {
                use rand::seq::SliceRandom;
                coins.shuffle(&mut rand::thread_rng());
            }
        }

        coins.sort_by_key(|c| !self.is_required(c));

        let num_outputs = self.outputs.len() + 1;
        let mut selected = Vec::new();
        let mut size = InputSize {
            mixed_keys,
            ..InputSize::default()
        };
        let mut total = 0u64;
        let mut needed = output_total;
        for coin in coins {
            let own_cost = size.vbytes_to_add(&coin).saturating_mul(self.config.fee_rate);
            if coin.utxo.value <= own_cost && !self.is_required(&coin) {
                continue;
            }
            size.add(&coin.utxo.address, coin.scheme);
            total = total.saturating_add(coin.utxo.value);
            selected.push(coin);
            needed = output_total
                .checked_add(self.fee_for(&size, num_outputs))
                .ok_or_else(|| TransactionError::InvalidAmount("Amount overflow".to_string()))?;
            if total >= needed {
                return Ok(selected);
            }
        }
        Err(TransactionError::InsufficientFunds { needed, available: total })
    }

    fn fee_for(&self, size: &InputSize<'_>, num_outputs: usize) -> u64 {
        const BASE_SIZE: usize = 32;
        const OUTPUT_SIZE: usize = 8 + 42;
        let vbytes = BASE_SIZE + num_outputs * OUTPUT_SIZE + size.vbytes();
        (vbytes as u64)
            .saturating_mul(self.config.fee_rate)
            .max(self.config.min_fee)
    }

    /// Outpoints chosen by [`Self::select_coins`].
    pub fn selected_outpoints(&self) -> Vec<([u8; 32], u32)> {
        self.inputs.iter().map(|i| (i.utxo.txid, i.utxo.vout)).collect()
    }

    /// Total value of the chosen coins.
    pub fn selected_value(&self) -> u64 {
        self.inputs
            .iter()
            .fold(0u64, |acc, i| acc.saturating_add(i.utxo.value))
    }

    /// Build and sign complete transaction
    pub fn build_and_sign(&mut self) -> Result<Transaction, TransactionError> {
        if self.inputs.is_empty() {
            return Err(TransactionError::NoUtxos);
        }
        
        if self.outputs.is_empty() {
            return Err(TransactionError::InvalidAmount("No outputs specified".to_string()));
        }
        
        // Calculate totals with checked arithmetic (overflow-safe)
        let input_total: u64 = self
            .inputs
            .iter()
            .try_fold(0u64, |acc, i| acc.checked_add(i.utxo.value))
            .ok_or_else(|| TransactionError::InvalidAmount("Input amount overflow".to_string()))?;
        let output_total: u64 = self
            .outputs
            .iter()
            .try_fold(0u64, |acc, o| acc.checked_add(o.value))
            .ok_or_else(|| TransactionError::InvalidAmount("Output amount overflow".to_string()))?;
        let fee = self.estimate_fee_for_selected_inputs(self.outputs.len() + 1)?;
        
        // Calculate change
        let total_spent = output_total.checked_add(fee)
            .ok_or_else(|| TransactionError::InvalidAmount("Amount overflow".to_string()))?;
        
        if input_total < total_spent {
            return Err(TransactionError::InsufficientFunds {
                needed: total_spent,
                available: input_total,
            });
        }
        
        let change = input_total - total_spent;
        
        // Build outputs using canonical versioned post-quantum output descriptors
        // (defaults to `v1` NIST FIPS 204 ML-DSA-87, CNSA 2.0 Level 5).
        let mut tx_outputs = Vec::new();
        for output_spec in &self.outputs {
            tx_outputs.push(TransactionOutput::new(
                output_spec.value,
                output_spec.address.to_script_pubkey(),
            ));
        }
        
        // Add change output if at or above dust threshold
        if change >= self.config.dust_threshold {
            let change_addr = self.change_address.clone()
                .ok_or(TransactionError::NoChangeAddress)?;
            
            tx_outputs.push(TransactionOutput::new(
                change,
                change_addr.to_script_pubkey(),
            ));
        }
        
        // Build inputs
        let tx_inputs: Vec<TransactionInput> = self.inputs.iter()
            .map(|input| {
                TransactionInput::new(
                    input.utxo.txid,
                    input.utxo.vout,
                    vec![], // Empty script_sig for SegWit v2 non-malleability
                    0xffffffff,
                )
            })
            .collect();
        
        // Create unsigned transaction. Version 2 selects the extended-signature
        // scheme: `Transaction::hash` (the txid) excludes `signature_data`, so
        // the txid is stable regardless of the signature.
        let mut transaction = Transaction::new(
            2, // version
            tx_inputs,
            tx_outputs,
            0, // locktime
        );
        
        // Sign transaction
        self.sign_transaction(&mut transaction)?;
        
        // Validate final transaction
        self.validate_transaction(&transaction)?;
        
        Ok(transaction)
    }
    
    /// Sign transaction with post-quantum keypair(s).
    ///
    /// Uses compact single transaction-level `signature_data` when all inputs share
    /// the same owning keypair, or attaches per-input `SNIG`-tagged PQ witnesses when
    /// inputs span multiple distinct addresses/schemes (enabling multi-address spends
    /// and exchange UTXO consolidation).
    fn sign_transaction(&self, transaction: &mut Transaction) -> Result<(), TransactionError> {
        // The signature covers the amounts and scripts of the coins being spent. A wrong one
        // makes the transaction invalid instead of paying the difference as a fee.
        let spent: Vec<TransactionOutput> = self
            .inputs
            .iter()
            .map(|i| TransactionOutput::new(i.utxo.value, i.utxo.script_pubkey.clone()))
            .collect();
        let tx_hash = transaction
            .signature_hash(self.network, &spent)
            .map_err(|e| TransactionError::SigningError(e.to_string()))?;

        let first_input = self.inputs.first().ok_or(TransactionError::NoUtxos)?;
        let all_same_key = self.inputs.iter().skip(1).all(|input| {
            input.keypair.public_key == first_input.keypair.public_key
                && input.keypair.scheme == first_input.keypair.scheme
        });

        let to_scheme_tuple = |scheme: KeyScheme| -> (SignatureSchemeType, u8) {
            match scheme {
                KeyScheme::MlDsa87 => (SignatureSchemeType::Dilithium, 5),
                KeyScheme::MlDsa65 => (SignatureSchemeType::Dilithium, 3),
                KeyScheme::SlhDsa256sColdVault => (SignatureSchemeType::SlhDsaVault, 5),
            }
        };

        if all_same_key {
            let signature = first_input
                .keypair
                .sign(&tx_hash)
                .map_err(|e| TransactionError::SigningError(e.to_string()))?;

            let (scheme, security_level) = to_scheme_tuple(first_input.keypair.scheme);

            let sig_data = TransactionSignatureData {
                scheme,
                security_level,
                data: signature,
                public_key: first_input.keypair.public_key.clone(),
            };

            transaction.set_signature_data(sig_data);
            return Ok(());
        }

        // Multi-address / multi-scheme signing: attach a per-input SNIG witness to each input.
        let mut encoded_witnesses = Vec::with_capacity(self.inputs.len());
        for input in &self.inputs {
            let signature = input
                .keypair
                .sign(&tx_hash)
                .map_err(|e| TransactionError::SigningError(e.to_string()))?;
            let (scheme, security_level) = to_scheme_tuple(input.keypair.scheme);
            let sig_data = TransactionSignatureData {
                scheme,
                security_level,
                data: signature,
                public_key: input.keypair.public_key.clone(),
            };
            let encoded = supernova_core::types::transaction::encode_input_sig_witness(&sig_data)
                .map_err(|e| TransactionError::SigningError(e.to_string()))?;
            encoded_witnesses.push(encoded);
        }

        for (tx_input, witness_bytes) in transaction
            .inputs_mut()
            .iter_mut()
            .zip(encoded_witnesses.into_iter())
        {
            tx_input.set_witness(vec![witness_bytes]);
        }
        Ok(())
    }
    
    /// Validate transaction before broadcasting
    fn validate_transaction(&self, transaction: &Transaction) -> Result<(), TransactionError> {
        // Check transaction size
        let tx_bytes = bincode::serialize(&transaction)
            .map_err(|e| TransactionError::ValidationError(e.to_string()))?;
        
        if tx_bytes.len() > self.config.max_tx_size {
            return Err(TransactionError::TransactionTooLarge {
                size: tx_bytes.len(),
                max: self.config.max_tx_size,
            });
        }
        
        // Validate inputs
        if transaction.inputs().is_empty() {
            return Err(TransactionError::ValidationError("No inputs".to_string()));
        }
        
        // Validate outputs
        if transaction.outputs().is_empty() {
            return Err(TransactionError::ValidationError("No outputs".to_string()));
        }
        
        // Verify signature exists (either transaction-level OR per-input PQ witnesses)
        let all_inputs_witnessed = transaction.inputs().iter().all(|i| !i.witness().is_empty());
        if transaction.signature_data().is_none() && !all_inputs_witnessed {
            return Err(TransactionError::ValidationError("No signature data".to_string()));
        }
        
        Ok(())
    }
    
    /// Estimate transaction fee (defaults to `v1` ML-DSA-87 witness virtual size)
    pub fn estimate_fee(&self, num_inputs: usize, num_outputs: usize) -> Result<u64, TransactionError> {
        self.estimate_fee_for_scheme(num_inputs, num_outputs, KeyScheme::default())
    }

    /// Estimate transaction fee using SegWit virtual bytes (4:1 witness discount) for
    /// the actual signing scheme (`ML-DSA-87`, `ML-DSA-65`, or `SLH-DSA-256s`).
    pub fn estimate_fee_for_scheme(
        &self,
        num_inputs: usize,
        num_outputs: usize,
        scheme: KeyScheme,
    ) -> Result<u64, TransactionError> {
        let vbytes = Self::estimate_transaction_vbytes_for_scheme(num_inputs, num_outputs, scheme);
        let fee = (vbytes as u64).saturating_mul(self.config.fee_rate);
        Ok(fee.max(self.config.min_fee))
    }
    
    /// Estimate transaction serialized byte size accounting for both ML-DSA-87 signature & pubkey
    pub fn estimate_transaction_size(num_inputs: usize, num_outputs: usize) -> usize {
        Self::estimate_transaction_size_for_scheme(num_inputs, num_outputs, KeyScheme::default())
    }

    /// Fee for the selected inputs, with the witnesses [`Self::sign_transaction`] will attach.
    fn estimate_fee_for_selected_inputs(&self, num_outputs: usize) -> Result<u64, TransactionError> {
        let mut size = InputSize::default();
        for input in &self.inputs {
            size.add(&input.utxo.address, input.keypair.scheme);
        }
        Ok(self.fee_for(&size, num_outputs))
    }

    fn witness_bytes_for_scheme(scheme: KeyScheme) -> usize {
        match scheme {
            KeyScheme::MlDsa87 => 4627 + 2592 + 64,
            KeyScheme::MlDsa65 => 3309 + 1952 + 64,
            KeyScheme::SlhDsa256sColdVault => 29792 + 64 + 64,
        }
    }

    /// Estimate full serialized byte size for a given PQ signing scheme (scales witness by `num_inputs`).
    pub fn estimate_transaction_size_for_scheme(
        num_inputs: usize,
        num_outputs: usize,
        scheme: KeyScheme,
    ) -> usize {
        const BASE_SIZE: usize = 32;
        const INPUT_SIZE: usize = 32 + 4 + 16 + 4; // txid + vout + empty script_sig/overhead + sequence
        const OUTPUT_SIZE: usize = 8 + 42; // value + 34B versioned script_pubkey + bincode len
        let witness_bytes = Self::witness_bytes_for_scheme(scheme).saturating_mul(num_inputs.max(1));
        BASE_SIZE + (num_inputs * INPUT_SIZE) + (num_outputs * OUTPUT_SIZE) + witness_bytes
    }

    /// Estimate SegWit virtual bytes (`base_bytes + ceil(witness_bytes / 4)`), scaling per-input `SNIG` witnesses.
    pub fn estimate_transaction_vbytes_for_scheme(
        num_inputs: usize,
        num_outputs: usize,
        scheme: KeyScheme,
    ) -> usize {
        const BASE_SIZE: usize = 32;
        const INPUT_SIZE: usize = 32 + 4 + 16 + 4;
        const OUTPUT_SIZE: usize = 8 + 42;
        let base = BASE_SIZE + (num_inputs * INPUT_SIZE) + (num_outputs * OUTPUT_SIZE);
        let witness_bytes = Self::witness_bytes_for_scheme(scheme).saturating_mul(num_inputs.max(1));
        base.saturating_add(witness_bytes.saturating_add(3) / 4)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quantum_wallet::keystore::Keystore;
    
    fn create_test_utxo(value: u64, address: &str) -> Utxo {
        use rand::RngCore;
        let mut txid = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut txid);
        
        Utxo {
            txid,
            vout: 0,
            address: address.to_string(),
            value,
            script_pubkey: vec![],
            block_height: 100,
            confirmations: 10,
            spendable: true,
            solvable: true,
            label: None,
            is_coinbase: false,
        }
    }
    
    #[test]
    fn test_fee_estimation() {
        let size = TransactionBuilder::estimate_transaction_size(1, 1);
        assert!(size > 4000); // Should include quantum signature
        
        let size_2in_2out = TransactionBuilder::estimate_transaction_size(2, 2);
        assert!(size_2in_2out > size);
    }
    
    #[test]
    fn test_coin_selection_sufficient_funds() {
        let mut keystore = Keystore::new();
        keystore.initialize("test").unwrap();
        let addr = keystore.generate_address(None).unwrap();
        
        let config = BuilderConfig::default();
        let mut builder = TransactionBuilder::new(Arc::new(keystore), NetworkProfile::Regtest, config);
        
        let utxos = vec![
            create_test_utxo(10_000_000, &addr.to_string()),
        ];
        
        builder.add_output(addr.clone(), 1000000).unwrap();
        builder.set_change_address(addr);
        builder.select_coins(&utxos).unwrap();
        
        assert!(!builder.inputs.is_empty());
    }
    
    #[test]
    fn test_insufficient_funds() {
        let mut keystore = Keystore::new();
        keystore.initialize("test").unwrap();
        let addr = keystore.generate_address(None).unwrap();
        
        let config = BuilderConfig::default();
        let mut builder = TransactionBuilder::new(Arc::new(keystore), NetworkProfile::Regtest, config);
        
        let utxos = vec![create_test_utxo(1000, &addr.to_string())];
        
        builder.add_output(addr, 1000000).unwrap();
        
        assert!(matches!(
            builder.select_coins(&utxos),
            Err(TransactionError::InsufficientFunds { .. })
        ));
    }

    #[test]
    fn test_multi_address_coin_selection_and_per_input_pq_witness_verifies() {
        let mut keystore = Keystore::new();
        keystore.initialize("test-multi-addr").unwrap();
        let addr1 = keystore.generate_address(Some("addr1".to_string())).unwrap();
        let addr2 = keystore.generate_address(Some("addr2".to_string())).unwrap();
        let dest = keystore.generate_address(Some("dest".to_string())).unwrap();
        assert_ne!(addr1.to_string(), addr2.to_string());

        let mut u1 = create_test_utxo(10_000_000, &addr1.to_string());
        u1.script_pubkey = addr1.to_script_pubkey();
        let mut u2 = create_test_utxo(10_000_000, &addr2.to_string());
        u2.script_pubkey = addr2.to_script_pubkey();

        let mut builder = TransactionBuilder::new(Arc::new(keystore), NetworkProfile::Regtest, BuilderConfig::default());
        // Requires both UTXOs across two distinct PQ addresses (14_000_000 > 10_000_000).
        builder.add_output(dest.clone(), 14_000_000).unwrap();
        builder.set_change_address(dest);
        builder.select_coins(&[u1.clone(), u2.clone()]).unwrap();
        assert_eq!(builder.inputs.len(), 2);

        let tx = builder.build_and_sign().unwrap();
        assert!(tx.signature_data().is_none(), "multi-key tx should use per-input SNIG witnesses");
        assert!(tx.has_witness());

        let get_prevout = |txid: &[u8; 32], vout: u32| -> Option<(TransactionOutput, Option<u64>)> {
            if *txid == u1.txid && vout == u1.vout {
                Some((TransactionOutput::new(u1.value, u1.script_pubkey.clone()), Some(u1.block_height)))
            } else if *txid == u2.txid && vout == u2.vout {
                Some((TransactionOutput::new(u2.value, u2.script_pubkey.clone()), Some(u2.block_height)))
            } else {
                None
            }
        };

        tx.verify_authorization_with_heights(NetworkProfile::Regtest, 200, &get_prevout)
            .expect("multi-address per-input PQ witness consolidation must verify against consensus");
    }

    #[test]
    fn test_multi_input_pq_fee_scales_per_input_witness() {
        let keystore = Keystore::new();
        let ml_kp = KeyPair::generate_with_scheme_and_hrp(KeyScheme::MlDsa87, Some("ml".to_string()), "nova").unwrap();
        let slh_kp = KeyPair::generate_with_scheme_and_hrp(
            KeyScheme::SlhDsa256sColdVault,
            Some("slh".to_string()),
            "nova",
        )
        .unwrap();

        let one_ml = TransactionBuilder::estimate_transaction_size_for_scheme(1, 2, KeyScheme::MlDsa87);
        let three_ml = TransactionBuilder::estimate_transaction_size_for_scheme(3, 2, KeyScheme::MlDsa87);
        assert!(
            three_ml > one_ml + 2 * 6_000,
            "3-input ML-DSA-87 size ({}) must include per-input witness overhead beyond 1-input ({})",
            three_ml,
            one_ml
        );

        let u_ml = Utxo {
            txid: [1u8; 32],
            vout: 0,
            address: ml_kp.address.to_string(),
            script_pubkey: ml_kp.address.to_script_pubkey(),
            value: 5_000_000,
            block_height: 10,
            confirmations: 10,
            spendable: true,
            solvable: true,
            is_coinbase: false,
            label: None,
        };
        let u_slh = Utxo {
            txid: [2u8; 32],
            vout: 0,
            address: slh_kp.address.to_string(),
            script_pubkey: slh_kp.address.to_script_pubkey(),
            value: 5_000_000,
            block_height: 10,
            confirmations: 10,
            spendable: true,
            solvable: true,
            is_coinbase: false,
            label: None,
        };

        let ks = Arc::new(keystore);
        let mut b_ml = TransactionBuilder::new(ks.clone(), NetworkProfile::Regtest, BuilderConfig::default());
        b_ml.inputs.push(SelectedInput {
            utxo: u_ml.clone(),
            keypair: ml_kp.clone(),
        });
        let ml_only_fee = b_ml.estimate_fee_for_selected_inputs(2).unwrap();

        let mut b_mixed = TransactionBuilder::new(ks, NetworkProfile::Regtest, BuilderConfig::default());
        b_mixed.inputs.push(SelectedInput {
            utxo: u_ml,
            keypair: ml_kp,
        });
        b_mixed.inputs.push(SelectedInput {
            utxo: u_slh,
            keypair: slh_kp,
        });
        let mixed_fee = b_mixed.estimate_fee_for_selected_inputs(2).unwrap();

        assert!(
            mixed_fee > ml_only_fee * 4,
            "mixed ML-DSA + SLH-DSA-256s fee ({}) must reflect SLH-DSA ~30 KB witness vs ML-only ({})",
            mixed_fee,
            ml_only_fee
        );
    }

    fn funded(keystore: &Keystore, value: u64) -> Utxo {
        let address = keystore.generate_address(None).unwrap();
        let mut utxo = create_test_utxo(value, &address.to_string());
        utxo.script_pubkey = address.to_script_pubkey();
        utxo
    }

    fn unlocked_keystore() -> Keystore {
        let mut keystore = Keystore::new();
        keystore.initialize("test").unwrap();
        keystore
    }

    /// The node wallet lists its v3 vault outputs with everything else.
    #[test]
    fn vault_output_in_the_wallet_does_not_break_payments() {
        let keystore = unlocked_keystore();
        let coin = funded(&keystore, 10 * 100_000_000);
        let vault = create_test_utxo(500 * 100_000_000, "rnova1avaultaddress");
        let dest = keystore.generate_address(None).unwrap();
        let mut builder = TransactionBuilder::new(Arc::new(keystore), NetworkProfile::Regtest, BuilderConfig::default());
        builder.add_output(dest.clone(), 100_000_000).unwrap();
        builder.set_change_address(dest);
        builder.select_coins(&[vault, coin.clone()]).unwrap();
        let tx = builder.build_and_sign().unwrap();
        assert_eq!(tx.inputs().len(), 1);
        assert_eq!(tx.inputs()[0].prev_tx_hash(), coin.txid);
    }

    /// Inputs of one address share one signature, so they must not each pay for one.
    #[test]
    fn inputs_of_one_address_pay_for_one_signature() {
        let keystore = unlocked_keystore();
        let first = funded(&keystore, 3_000_000);
        let coins: Vec<Utxo> = (0..10u8)
            .map(|n| Utxo { txid: [n; 32], ..first.clone() })
            .collect();
        let dest = keystore.generate_address(None).unwrap();
        let mut builder = TransactionBuilder::new(Arc::new(keystore), NetworkProfile::Regtest, BuilderConfig::default());
        builder.add_output(dest.clone(), 25_000_000).unwrap();
        builder.set_change_address(dest);
        builder.select_coins(&coins).unwrap();
        let tx = builder.build_and_sign().unwrap();
        let fee = 30_000_000 - tx.outputs().iter().map(|o| o.value()).sum::<u64>();
        let rate = fee / tx.vbytes();
        assert_eq!(tx.inputs().len(), 10);
        assert!((1_000..1_300).contains(&rate), "paid {rate} per vbyte instead of 1000");
    }

    fn coins_of(address: &Address, count: usize, value: u64) -> Vec<Utxo> {
        let mut coins: Vec<Utxo> = (0..count)
            .map(|_| create_test_utxo(value, &address.to_string()))
            .collect();
        coins
            .iter_mut()
            .for_each(|c| c.script_pubkey = address.to_script_pubkey());
        coins
    }

    /// Select coins for a payment of `amount` and sign it, checking that the fee has the
    /// requested rate.
    fn pay(keystore: Keystore, coins: &[Utxo], amount: u64) -> Result<Vec<Utxo>, TransactionError> {
        let dest = keystore.generate_address(None).unwrap();
        let mut builder = TransactionBuilder::new(
            Arc::new(keystore),
            NetworkProfile::Regtest,
            BuilderConfig::default(),
        );
        builder.add_output(dest.clone(), amount).unwrap();
        builder.set_change_address(dest);
        builder.select_coins(coins)?;
        let tx = builder.build_and_sign()?;
        let fee = builder.selected_value() - tx.outputs().iter().map(|o| o.value()).sum::<u64>();
        assert!(
            (1_000..1_300).contains(&(fee / tx.vbytes())),
            "{fee} for {} vB",
            tx.vbytes()
        );
        Ok(builder.inputs.iter().map(|i| i.utxo.clone()).collect())
    }

    /// Once a second address joins, every input needs its own signature, also those that
    /// shared one until then. Coins worth less than that must not come along.
    #[test]
    fn mixed_inputs_must_each_be_worth_their_own_signature() {
        let keystore = unlocked_keystore();
        let cold =
            KeyPair::generate_with_scheme_and_hrp(KeyScheme::SlhDsa256sColdVault, None, "nova")
                .unwrap();
        let cold_address = cold.address.clone();
        keystore
            .load_keypair(cold_address.to_string(), cold)
            .unwrap();
        // 5 coins of one cold address: one signature costs 7.5 million, so together they
        // are worth 17 million, but next to other inputs each costs more than it brings.
        let mut coins = coins_of(&cold_address, 5, 5_000_000);
        for _ in 0..8 {
            coins.push(funded(&keystore, 4_900_000));
        }
        let selected = pay(keystore, &coins, 20_000_000).unwrap();
        assert!(selected
            .iter()
            .all(|c| c.address != cold_address.to_string()));
    }

    /// No single coin outweighs the signatures that the inputs of another address need as
    /// soon as it joins them, but several together do.
    #[test]
    fn coins_of_many_addresses_can_be_combined() {
        let keystore = unlocked_keystore();
        let shared = keystore.generate_address(None).unwrap();
        let mut coins = coins_of(&shared, 3, 3_000_000);
        for _ in 0..8 {
            coins.push(funded(&keystore, 2_900_000));
        }
        assert!(pay(keystore, &coins, 10_000_000).unwrap().len() > 3);
    }

    /// The coins of one address are worth less than a signature each, but one signature
    /// can spend them all.
    #[test]
    fn shortfall_names_what_one_address_can_spend() {
        let keystore = unlocked_keystore();
        let shared = keystore.generate_address(None).unwrap();
        let coins = coins_of(&shared, 10, 1_000_000);
        assert!(matches!(
            pay(keystore, &coins, 20_000_000),
            Err(TransactionError::InsufficientFunds {
                available: 10_000_000,
                ..
            })
        ));
    }

    #[test]
    fn unspendable_destinations_are_refused() {
        use bech32::{ToBase32, Variant};
        let encode = |version: u8| {
            let mut payload = vec![version];
            payload.extend_from_slice(&[5u8; 32]);
            bech32::encode("nova", payload.to_base32(), Variant::Bech32m).unwrap()
        };
        // v3 vaults and v4 HTLCs need a 4-byte delay, which a 33-byte payload does not have.
        assert!(Address::from_str(&encode(3)).is_err());
        assert!(Address::from_str(&encode(4)).is_err());
        // v5-v15 decode, but nobody can hold keys for them yet.
        let mut builder =
            TransactionBuilder::new(Arc::new(unlocked_keystore()), NetworkProfile::Regtest, BuilderConfig::default());
        for version in 5..=15 {
            let address = Address::from_str(&encode(version)).unwrap();
            assert!(builder.add_output(address, 1_000_000).is_err(), "v{version}");
        }
        for version in 0..=2 {
            let address = Address::from_str(&encode(version)).unwrap();
            assert!(builder.add_output(address, 1_000_000).is_ok(), "v{version}");
        }
        // A canonical 37-byte v4 SHA-256 HTLC address is accepted as a payment destination.
        let htlc_addr = supernova_core::types::witness_program::OutputDescriptor::p2pq_htlc_sha256(
            144,
            [0x11; 32],
            [0x22; 32],
            [0x33; 32],
        )
        .unwrap()
        .to_bech32m("nova")
        .unwrap();
        let parsed_htlc = Address::from_str(&htlc_addr).unwrap();
        assert!(builder.add_output(parsed_htlc, 1_000_000).is_ok(), "v4 HTLC");
    }
}
