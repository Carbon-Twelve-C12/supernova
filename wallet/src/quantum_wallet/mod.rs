// Quantum-Resistant Wallet Implementation for Supernova Blockchain
// Implements post-quantum cryptography using ML-DSA (Dilithium)

pub mod keystore;
pub mod storage;
pub mod utxo_index;
pub mod transaction_builder;
pub mod address;
pub mod hd_derivation;  // Quantum HD key derivation
pub mod reservation_journal;
pub mod vault_spend;
pub mod htlc_spend;
pub mod release_signing;

// Re-exports
pub use keystore::{KeyScheme, Keystore, KeyPair, KeystoreError};
pub use storage::{WalletStorage, StorageError};
pub use utxo_index::{UtxoIndex, Utxo, UtxoError};
pub use transaction_builder::{TransactionBuilder, TransactionError, BuilderConfig, CoinSelectionStrategy};
pub use address::{Address, AddressType, AddressError, DEFAULT_WITNESS_VERSION};
pub use hd_derivation::{QuantumHDDerivation, QuantumHDConfig, HDDerivationError};
pub use reservation_journal::{
    OutpointKey, ReservationError, ReservationJournal, ReservationRecord, ReservationState,
};

