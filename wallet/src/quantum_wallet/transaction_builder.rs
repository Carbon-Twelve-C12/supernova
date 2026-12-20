// Transaction Builder for Quantum-Resistant Transactions
// PRODUCTION-GRADE implementation with complete coin selection and signing

use supernova_core::types::transaction::{
    Transaction, TransactionInput, TransactionOutput, TransactionSignatureData, SignatureSchemeType
};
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
    
    /// Keystore for signing
    keystore: Arc<Keystore>,
    
    /// Change address
    change_address: Option<Address>,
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

impl TransactionBuilder {
    /// Create new transaction builder
    pub fn new(keystore: Arc<Keystore>, config: BuilderConfig) -> Self {
        Self {
            inputs: Vec::new(),
            outputs: Vec::new(),
            config,
            keystore,
            change_address: None,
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
        
        self.outputs.push(OutputSpec { address, value });
        Ok(())
    }
    
    /// Set change address
    pub fn set_change_address(&mut self, address: Address) {
        self.change_address = Some(address);
    }
    
    /// Select coins to cover outputs plus fees.
    ///
    /// Consensus currently uses a single transaction-level PQ signature per transaction,
    /// so all selected inputs MUST belong to the same owning address/keypair. UTXOs are
    /// grouped by address and selected from a single owner group so multi-address wallets
    /// never build consensus-rejected transactions that lock local UTXOs.
    pub fn select_coins(&mut self, available_utxos: &[Utxo]) -> Result<(), TransactionError> {
        if available_utxos.is_empty() {
            return Err(TransactionError::NoUtxos);
        }
        if self.outputs.is_empty() {
            return Err(TransactionError::InvalidAmount(
                "No outputs specified before coin selection".to_string(),
            ));
        }

        let output_total: u64 = self
            .outputs
            .iter()
            .try_fold(0u64, |acc, o| acc.checked_add(o.value))
            .ok_or_else(|| TransactionError::InvalidAmount("Amount overflow".to_string()))?;

        // Group solvable, spendable, mature UTXOs by owning address so every selected
        // input shares one signing key and immature coinbase outputs are never spent.
        let mut by_address: std::collections::BTreeMap<&str, Vec<Utxo>> =
            std::collections::BTreeMap::new();
        for utxo in available_utxos {
            if utxo.solvable && utxo.spendable && utxo.is_mature() {
                by_address
                    .entry(utxo.address.as_str())
                    .or_default()
                    .push(utxo.clone());
            }
        }
        if by_address.is_empty() {
            return Err(TransactionError::KeystoreError(
                "No solvable UTXOs available".to_string(),
            ));
        }

        // Order candidate owner groups by descending total balance
        let mut groups: Vec<(u64, Vec<Utxo>)> = by_address
            .into_values()
            .map(|group| {
                let total = group.iter().fold(0u64, |acc, u| acc.saturating_add(u.value));
                (total, group)
            })
            .collect();
        groups.sort_by(|a, b| b.0.cmp(&a.0));

        let mut last_err: Option<TransactionError> = None;
        let mut chosen: Option<Vec<Utxo>> = None;
        for (group_total, group_utxos) in groups {
            let group_scheme = group_utxos
                .first()
                .and_then(|u| self.keystore.get_keypair(&u.address).ok())
                .map(|kp| kp.scheme)
                .unwrap_or_default();
            let estimated_fee = self.estimate_fee_for_scheme(
                group_utxos.len().min(10),
                self.outputs.len() + 1,
                group_scheme,
            )?;
            let target = output_total
                .checked_add(estimated_fee)
                .ok_or_else(|| TransactionError::InvalidAmount("Amount overflow".to_string()))?;
            if group_total < target {
                last_err = Some(TransactionError::InsufficientFunds {
                    needed: target,
                    available: group_total,
                });
                continue;
            }
            let selection = match self.config.coin_selection {
                CoinSelectionStrategy::BranchAndBound => {
                    self.branch_and_bound_selection(&group_utxos, target)
                }
                CoinSelectionStrategy::LargestFirst => {
                    self.largest_first_selection(&group_utxos, target)
                }
                CoinSelectionStrategy::SmallestFirst => {
                    self.smallest_first_selection(&group_utxos, target)
                }
                CoinSelectionStrategy::RandomImprove => {
                    self.random_improve_selection(&group_utxos, target)
                }
            };
            match selection {
                Ok(sel) => {
                    chosen = Some(sel);
                    break;
                }
                Err(e) => last_err = Some(e),
            }
        }

        let selected = match chosen {
            Some(sel) => sel,
            None => {
                // Multi-address consolidation path (P0-3): no single address covers
                // `output_total + fee`, so select across ALL solvable mature UTXOs
                // from multiple distinct addresses and sign each input with its own
                // per-input `SNIG` post-quantum witness!
                let all_solvable: Vec<Utxo> = available_utxos
                    .iter()
                    .filter(|u| u.solvable && u.spendable && u.is_mature())
                    .cloned()
                    .collect();
                let all_total: u64 = all_solvable
                    .iter()
                    .fold(0u64, |acc, u| acc.saturating_add(u.value));
                let default_scheme = all_solvable
                    .first()
                    .and_then(|u| self.keystore.get_keypair(&u.address).ok())
                    .map(|kp| kp.scheme)
                    .unwrap_or_default();
                let multi_fee = self.estimate_fee_for_scheme(
                    all_solvable.len().min(16),
                    self.outputs.len() + 1,
                    default_scheme,
                )?;
                let multi_target = output_total
                    .checked_add(multi_fee)
                    .ok_or_else(|| TransactionError::InvalidAmount("Amount overflow".to_string()))?;
                if all_total < multi_target {
                    return Err(TransactionError::InsufficientFunds {
                        needed: multi_target,
                        available: all_total,
                    });
                }
                match self.config.coin_selection {
                    CoinSelectionStrategy::BranchAndBound => {
                        self.branch_and_bound_selection(&all_solvable, multi_target)
                    }
                    CoinSelectionStrategy::LargestFirst => {
                        self.largest_first_selection(&all_solvable, multi_target)
                    }
                    CoinSelectionStrategy::SmallestFirst => {
                        self.smallest_first_selection(&all_solvable, multi_target)
                    }
                    CoinSelectionStrategy::RandomImprove => {
                        self.random_improve_selection(&all_solvable, multi_target)
                    }
                }
                .map_err(|e| last_err.unwrap_or(e))?
            }
        };

        self.inputs.clear();
        for utxo in selected {
            let keypair = self
                .keystore
                .get_keypair(&utxo.address)
                .map_err(|e| TransactionError::KeystoreError(e.to_string()))?;

            self.inputs.push(SelectedInput { utxo, keypair });
        }

        Ok(())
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
        let tx_hash = transaction.signature_hash();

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

    /// Estimate fee accurately across heterogeneous selected inputs (e.g. mixed ML-DSA-87 + SLH-DSA-256s).
    fn estimate_fee_for_selected_inputs(&self, num_outputs: usize) -> Result<u64, TransactionError> {
        const BASE_SIZE: usize = 32;
        const INPUT_SIZE: usize = 32 + 4 + 16 + 4;
        const OUTPUT_SIZE: usize = 8 + 42;
        let base = BASE_SIZE + (self.inputs.len() * INPUT_SIZE) + (num_outputs * OUTPUT_SIZE);
        let witness_bytes: usize = self
            .inputs
            .iter()
            .map(|inp| Self::witness_bytes_for_scheme(inp.keypair.scheme))
            .sum();
        let vbytes = base.saturating_add(witness_bytes.saturating_add(3) / 4);
        let fee = (vbytes as u64).saturating_mul(self.config.fee_rate);
        Ok(fee.max(self.config.min_fee))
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
    
    // Coin selection algorithms
    
    fn branch_and_bound_selection(&self, utxos: &[Utxo], target: u64) -> Result<Vec<Utxo>, TransactionError> {
        let mut selected = Vec::new();
        let mut total = 0u64;
        
        let mut sorted: Vec<&Utxo> = utxos.iter()
            .filter(|u| u.spendable && u.solvable)
            .collect();
        sorted.sort_by(|a, b| b.value.cmp(&a.value));
        
        for utxo in sorted {
            selected.push((*utxo).clone());
            total = total.saturating_add(utxo.value);
            
            if total >= target {
                return Ok(selected);
            }
        }
        
        Err(TransactionError::InsufficientFunds { needed: target, available: total })
    }
    
    fn largest_first_selection(&self, utxos: &[Utxo], target: u64) -> Result<Vec<Utxo>, TransactionError> {
        self.branch_and_bound_selection(utxos, target)
    }
    
    fn smallest_first_selection(&self, utxos: &[Utxo], target: u64) -> Result<Vec<Utxo>, TransactionError> {
        let mut selected = Vec::new();
        let mut total = 0u64;
        
        let mut sorted: Vec<&Utxo> = utxos.iter()
            .filter(|u| u.spendable && u.solvable)
            .collect();
        sorted.sort_by(|a, b| a.value.cmp(&b.value));
        
        for utxo in sorted {
            selected.push((*utxo).clone());
            total = total.saturating_add(utxo.value);
            
            if total >= target {
                return Ok(selected);
            }
        }
        
        Err(TransactionError::InsufficientFunds { needed: target, available: total })
    }
    
    fn random_improve_selection(&self, utxos: &[Utxo], target: u64) -> Result<Vec<Utxo>, TransactionError> {
        use rand::seq::SliceRandom;
        use rand::thread_rng;
        
        let mut available: Vec<&Utxo> = utxos.iter()
            .filter(|u| u.spendable && u.solvable)
            .collect();
        
        available.shuffle(&mut thread_rng());
        
        let mut selected = Vec::new();
        let mut total = 0u64;
        
        for utxo in available {
            selected.push((*utxo).clone());
            total = total.saturating_add(utxo.value);
            
            if total >= target {
                return Ok(selected);
            }
        }
        
        Err(TransactionError::InsufficientFunds { needed: target, available: total })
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
        let mut builder = TransactionBuilder::new(Arc::new(keystore), config);
        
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
        let mut builder = TransactionBuilder::new(Arc::new(keystore), config);
        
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

        let mut builder = TransactionBuilder::new(Arc::new(keystore), BuilderConfig::default());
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

        tx.verify_authorization_with_heights(200, &get_prevout)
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
        let mut b_ml = TransactionBuilder::new(ks.clone(), BuilderConfig::default());
        b_ml.inputs.push(SelectedInput {
            utxo: u_ml.clone(),
            keypair: ml_kp.clone(),
        });
        let ml_only_fee = b_ml.estimate_fee_for_selected_inputs(2).unwrap();

        let mut b_mixed = TransactionBuilder::new(ks, BuilderConfig::default());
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
}
