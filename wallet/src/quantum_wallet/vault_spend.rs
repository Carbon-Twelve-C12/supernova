//! Building spends of v3 Timelocked Recovery Vaults, and checking what a node says about
//! the coins being spent.
//!
//! Anyone can pay into a vault address, so a vault can hold coins its owner never asked
//! for. Nothing here may let such a coin delay or enlarge the spend of the others.

use supernova_core::consensus::capabilities::NetworkProfile;
use supernova_core::types::transaction::{
    SignatureSchemeType, Transaction, TransactionInput, TransactionOutput,
};
use supernova_core::types::witness_program::{
    vault_hot_sighash, vault_recovery_sighash, VaultSpendPath, VaultSpendWitness,
};

use super::keystore::{KeyPair, KeyScheme};
use super::transaction_builder::TransactionError;

/// Serialized size at which a spend is split. Nodes refuse transactions above 1 MiB.
const MAX_SPEND_BYTES: usize = 1_000_000;
const MIN_FEE: u64 = 10_000;
const DUST: u64 = 546;

/// An output and whether a coinbase created it, taken from its own transaction.
#[derive(Debug, Clone)]
pub struct VerifiedOutput {
    pub output: TransactionOutput,
    pub is_coinbase: bool,
}

/// Read output `vout` out of the raw previous transaction.
///
/// A node that understates an amount makes the signer show a wrong fee and sign a transaction
/// that no node accepts. The txid commits to the amounts: a transaction that hashes to `txid`
/// proves them.
pub fn verify_previous_output(
    raw_tx: &[u8],
    txid: &[u8; 32],
    vout: u32,
) -> Result<VerifiedOutput, TransactionError> {
    let invalid = |why: &str| {
        TransactionError::ValidationError(format!("{}:{}: {}", hex::encode(txid), vout, why))
    };
    use bincode::Options;
    let tx: Transaction = bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .allow_trailing_bytes()
        .with_limit(supernova_core::types::block::MAX_BLOCK_SIZE as u64)
        .deserialize(raw_tx)
        .map_err(|_| invalid("not a valid transaction"))?;
    if tx.hash() != *txid {
        return Err(invalid("the node returned a different transaction"));
    }
    let output = tx
        .outputs()
        .get(vout as usize)
        .cloned()
        .ok_or_else(|| invalid("the transaction has no such output"))?;
    Ok(VerifiedOutput {
        output,
        is_coinbase: tx.is_coinbase(),
    })
}

/// A vault output to spend.
#[derive(Debug, Clone)]
pub struct VaultCoin {
    pub txid: [u8; 32],
    pub vout: u32,
    pub value: u64,
    pub confirm_height: u64,
}

/// The two keys of a vault, and which one signs.
pub struct VaultSigner<'a> {
    /// Network the signatures are valid on.
    pub network: NetworkProfile,
    /// Output script of the vault.
    pub script: &'a [u8],
    pub hot: &'a KeyPair,
    pub recovery: &'a KeyPair,
    /// Sign with the recovery key, which skips the timelock.
    pub recovery_sweep: bool,
}

/// A signed spend and the fee it pays.
#[derive(Debug, Clone)]
pub struct VaultSpend {
    pub transaction: Transaction,
    pub fee: u64,
}

impl VaultSigner<'_> {
    fn key(&self) -> &KeyPair {
        if self.recovery_sweep {
            self.recovery
        } else {
            self.hot
        }
    }

    fn scheme(&self) -> Result<SignatureSchemeType, TransactionError> {
        match (self.recovery_sweep, self.key().scheme) {
            (true, KeyScheme::SlhDsa256sColdVault) => Ok(SignatureSchemeType::SlhDsaVault),
            (false, KeyScheme::MlDsa87) => Ok(SignatureSchemeType::Dilithium),
            (_, other) => Err(TransactionError::SigningError(format!(
                "{other:?} is not a valid scheme for this vault path"
            ))),
        }
    }

    fn signature_len(&self) -> usize {
        if self.recovery_sweep {
            fips205::slh_dsa_shake_256s::SIG_LEN
        } else {
            fips204::ml_dsa_87::SIG_LEN
        }
    }

    fn attach(
        &self,
        tx: &mut Transaction,
        coins: &[VaultCoin],
        signature: Vec<u8>,
    ) -> Result<(), TransactionError> {
        let scheme = self.scheme()?;
        for (input, coin) in tx.inputs_mut().iter_mut().zip(coins) {
            let witness = VaultSpendWitness {
                path: if self.recovery_sweep {
                    VaultSpendPath::RecoverySweep
                } else {
                    VaultSpendPath::HotTimelockedSpend {
                        utxo_confirm_height: coin.confirm_height,
                    }
                },
                hot_pubkey: self.hot.public_key.clone(),
                recovery_pubkey: self.recovery.public_key.clone(),
                signer_scheme: scheme,
                signer_security_level: 5,
                signature: signature.clone(),
            };
            let encoded = witness
                .encode()
                .map_err(|e| TransactionError::SigningError(e.to_string()))?;
            input.set_witness(vec![encoded]);
        }
        Ok(())
    }

    fn unsigned(&self, coins: &[VaultCoin], value: u64, destination: &[u8]) -> Transaction {
        let inputs = coins
            .iter()
            .map(|c| TransactionInput::new(c.txid, c.vout, vec![], 0xffff_ffff))
            .collect();
        let outputs = vec![TransactionOutput::new(value, destination.to_vec())];
        Transaction::new(2, inputs, outputs, 0)
    }

    /// Serialized and virtual size of a spend of `coins`, before signing it. Amounts have
    /// a fixed width, so a placeholder signature gives the exact final size.
    fn measure(
        &self,
        coins: &[VaultCoin],
        destination: &[u8],
    ) -> Result<(usize, u64), TransactionError> {
        let mut tx = self.unsigned(coins, 0, destination);
        self.attach(&mut tx, coins, vec![0u8; self.signature_len()])?;
        let bytes = bincode::serialized_size(&tx)
            .map_err(|e| TransactionError::ValidationError(e.to_string()))?;
        Ok((bytes as usize, tx.vbytes()))
    }

    /// Size of a spend of one coin, and what each further coin adds to it.
    fn input_sizes(&self, destination: &[u8]) -> Result<((usize, u64), (usize, u64)), TransactionError> {
        let coin = VaultCoin { txid: [0; 32], vout: 0, value: 0, confirm_height: 0 };
        let one = self.measure(std::slice::from_ref(&coin), destination)?;
        let two = self.measure(&[coin.clone(), coin], destination)?;
        Ok((one, (two.0 - one.0, two.1 - one.1)))
    }

    /// What adding a coin to a spend costs. A coin worth no more than this is left behind.
    pub fn input_fee(&self, destination: &[u8], fee_rate: u64) -> Result<u64, TransactionError> {
        let (_, (_, vbytes)) = self.input_sizes(destination)?;
        Ok(vbytes.saturating_mul(fee_rate))
    }
}

/// Build the spends that move `coins` to `destination`, most valuable coins first.
///
/// Coins worth less than the fee for including them are left behind. If the rest do not
/// fit in one relayable transaction, they are split over several.
pub fn build_vault_spends(
    mut coins: Vec<VaultCoin>,
    signer: &VaultSigner<'_>,
    destination: &[u8],
    fee_rate: u64,
) -> Result<Vec<VaultSpend>, TransactionError> {
    if coins.is_empty() {
        return Err(TransactionError::NoUtxos);
    }
    let ((one_bytes, one_vbytes), (added_bytes, _)) = signer.input_sizes(destination)?;
    let input_fee = signer.input_fee(destination, fee_rate)?;
    let max_inputs = 1 + MAX_SPEND_BYTES.saturating_sub(one_bytes) / added_bytes.max(1);

    let available = coins.iter().fold(0u64, |a, c| a.saturating_add(c.value));
    coins.retain(|c| c.value > input_fee);
    coins.sort_by(|a, b| b.value.cmp(&a.value));

    let mut spends = Vec::new();
    for batch in coins.chunks(max_inputs) {
        let total = batch
            .iter()
            .try_fold(0u64, |acc, c| acc.checked_add(c.value))
            .ok_or_else(|| TransactionError::InvalidAmount("Vault input sum overflow".into()))?;
        let fee = signer
            .measure(batch, destination)?
            .1
            .saturating_mul(fee_rate)
            .max(MIN_FEE);
        let value = match total.checked_sub(fee) {
            Some(v) if v >= DUST => v,
            // Later batches are worth less still.
            _ => break,
        };
        let mut transaction = signer.unsigned(batch, value, destination);
        let spent: Vec<TransactionOutput> = batch
            .iter()
            .map(|c| TransactionOutput::new(c.value, signer.script.to_vec()))
            .collect();
        let sighash = transaction
            .signature_hash(signer.network, &spent)
            .map_err(|e| TransactionError::SigningError(e.to_string()))?;
        let digest = if signer.recovery_sweep {
            vault_recovery_sighash(&sighash)
        } else {
            vault_hot_sighash(&sighash)
        };
        let signature = signer
            .key()
            .sign(&digest)
            .map_err(|e| TransactionError::SigningError(e.to_string()))?;
        signer.attach(&mut transaction, batch, signature)?;
        spends.push(VaultSpend { transaction, fee });
    }
    if spends.is_empty() {
        return Err(TransactionError::InsufficientFunds {
            needed: one_vbytes
                .saturating_mul(fee_rate)
                .max(MIN_FEE)
                .saturating_add(DUST),
            available,
        });
    }
    Ok(spends)
}

#[cfg(test)]
mod tests {
    use super::*;
    use supernova_core::types::witness_program::OutputDescriptor;

    fn keys() -> (KeyPair, KeyPair) {
        let hot = KeyPair::from_seed_with_hrp(&[1; 32], KeyScheme::MlDsa87, None, None, "rnova");
        let recovery = KeyPair::from_seed_with_hrp(
            &[2; 32],
            KeyScheme::SlhDsa256sColdVault,
            None,
            None,
            "rnova",
        );
        (hot.unwrap(), recovery.unwrap())
    }

    fn coin(n: u8, value: u64) -> VaultCoin {
        VaultCoin {
            txid: [n; 32],
            vout: 0,
            value,
            confirm_height: 10,
        }
    }

    /// The fee must match the requested rate for the bytes really broadcast.
    #[test]
    fn fee_matches_the_signed_size_on_both_paths() {
        let (hot, recovery) = keys();
        for recovery_sweep in [false, true] {
            let script =
                OutputDescriptor::p2pq_recovery_vault(5, &hot.public_key, &recovery.public_key)
                    .unwrap()
                    .to_script_pubkey();
            let signer = VaultSigner {
                network: NetworkProfile::Regtest,
                script: &script,
                hot: &hot,
                recovery: &recovery,
                recovery_sweep,
            };
            let coins = vec![coin(1, 500_000_000), coin(2, 900_000_000)];
            let spends = build_vault_spends(coins, &signer, &[7; 34], 1_500).unwrap();
            assert_eq!(spends.len(), 1);
            assert_eq!(spends[0].fee, spends[0].transaction.vbytes() * 1_500);
            assert_eq!(
                spends[0].transaction.outputs()[0].value(),
                1_400_000_000 - spends[0].fee
            );
            // Highest value first.
            assert_eq!(spends[0].transaction.inputs()[0].prev_tx_hash(), [2; 32]);
            // Consensus accepts it once the timelock has passed, or at once for a sweep.
            let prevout = |txid: &[u8; 32], _: u32| {
                let value = if *txid == [1; 32] {
                    500_000_000
                } else {
                    900_000_000
                };
                Some((TransactionOutput::new(value, script.clone()), Some(10)))
            };
            let tx = &spends[0].transaction;
            tx.verify_authorization_with_heights(NetworkProfile::Regtest, 100, &prevout)
                .unwrap();
            assert_eq!(
                tx.verify_authorization_with_heights(NetworkProfile::Regtest, 12, &prevout)
                    .is_ok(),
                recovery_sweep
            );
        }
    }

    #[test]
    fn only_dust_is_reported_as_insufficient() {
        let (hot, recovery) = keys();
        let signer = VaultSigner {
            network: NetworkProfile::Regtest,
            script: &[],
            hot: &hot,
            recovery: &recovery,
            recovery_sweep: true,
        };
        let result = build_vault_spends(vec![coin(1, 546), coin(2, 546)], &signer, &[7; 34], 1_500);
        assert!(matches!(
            result,
            Err(TransactionError::InsufficientFunds {
                available: 1092,
                ..
            })
        ));
    }

    #[test]
    fn previous_output_must_hash_to_the_txid() {
        let tx = Transaction::new(
            2,
            vec![TransactionInput::new([3; 32], 0, vec![], 0)],
            vec![TransactionOutput::new(5, vec![1; 34])],
            0,
        );
        let raw = bincode::serialize(&tx).unwrap();
        assert_eq!(
            verify_previous_output(&raw, &tx.hash(), 0)
                .unwrap()
                .output
                .value(),
            5
        );
        assert!(verify_previous_output(&raw, &tx.hash(), 1).is_err());
        assert!(verify_previous_output(&raw, &[0; 32], 0).is_err());
        assert!(verify_previous_output(b"junk", &tx.hash(), 0).is_err());
    }
}
