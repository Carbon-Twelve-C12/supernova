// Persistent Peer Identity Management
// Ensures nodes maintain stable transport (`peer_id.key`) and post-quantum
// (`pq_peer_id.key` — NIST FIPS 204 ML-DSA-87 + FIPS 203 ML-KEM-1024) peer
// identities across restarts.
//
// Security note (Dec 2026 USG/NSA/CISA/NIST PQC guidance):
// `libp2p 0.57` requires a classical Ed25519 transport `PeerId` for wire framing.
// To eliminate long-term reliance on Ed25519 for peer authentication, every node
// also persists a 32-byte CSPRNG seed in `pq_peer_id.key` (mode 0600) that derives
// its stable NIST FIPS 204 ML-DSA-87 signing key and FIPS 203 ML-KEM-1024 KEM key
// bound into every hybrid P2P handshake.

use libp2p::identity::Keypair;
use std::path::Path;
use supernova_core::network::quantum_p2p::QuantumP2PConfig;
use thiserror::Error;
use tracing::{info, warn};

/// Filename of the persistent 32-byte post-quantum P2P identity seed (`0600`).
pub const PQ_PEER_KEY_FILE: &str = "pq_peer_id.key";

#[derive(Error, Debug)]
pub enum IdentityError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    
    #[error("Failed to decode keypair: {0}")]
    DecodeError(String),
    
    #[error("Failed to encode keypair: {0}")]
    EncodeError(String),
}

/// Load or generate persistent peer keypair
///
/// This function ensures the node maintains a stable peer ID across restarts
/// by saving the keypair to disk on first run and loading it on subsequent runs.
///
/// # Arguments
/// * `data_dir` - Directory to store the peer_id.key file
///
/// # Returns
/// * `Keypair` - The persistent ed25519 keypair for this node
///
/// # Security
/// - File is created with 0600 permissions (owner read/write only)
/// - Uses libp2p's protobuf encoding for keypair serialization
/// - Validates keypair can be decoded before returning
pub fn load_or_generate_keypair(data_dir: &Path) -> Result<Keypair, IdentityError> {
    let keypair_path = data_dir.join("peer_id.key");
    
    // Try to load existing keypair
    if keypair_path.exists() {
        match load_keypair_from_file(&keypair_path) {
            Ok(keypair) => {
                let peer_id = libp2p::PeerId::from(keypair.public());
                info!("✓ Loaded persistent peer ID from {:?}", keypair_path);
                info!("  Peer ID: {}", peer_id);
                return Ok(keypair);
            }
            Err(e) => {
                warn!("Failed to load keypair from {:?}: {}", keypair_path, e);
                warn!("Generating new keypair...");
            }
        }
    }
    
    // Generate new keypair
    let keypair = Keypair::generate_ed25519();
    let peer_id = libp2p::PeerId::from(keypair.public());
    
    // Save to disk
    if let Err(e) = save_keypair_to_file(&keypair, &keypair_path) {
        warn!("Failed to save keypair to {:?}: {}", keypair_path, e);
        warn!("Peer ID will not persist across restarts!");
    } else {
        info!("✓ Generated new peer ID, saved to {:?}", keypair_path);
        info!("  Peer ID: {}", peer_id);
    }
    
    Ok(keypair)
}

/// Load or generate a persistent Post-Quantum (`ML-DSA-87 + ML-KEM-1024`) P2P node identity.
///
/// Persists a 32-byte CSPRNG seed at `<data_dir>/pq_peer_id.key` with `0600` permissions
/// on Unix. Both the seed and derived ML-DSA-87/ML-KEM-1024 identity remain stable across
/// restarts so peers and operators can pin post-quantum peer fingerprints independently of
/// libp2p's classical Ed25519 `PeerId`.
pub fn load_or_generate_pq_identity(data_dir: &Path) -> Result<QuantumP2PConfig, IdentityError> {
    let pq_path = data_dir.join(PQ_PEER_KEY_FILE);

    if pq_path.exists() {
        match std::fs::read(&pq_path) {
            Ok(bytes) => match QuantumP2PConfig::from_seed_slice(&bytes) {
                Ok(config) => {
                    let fp = hex::encode(config.pq_peer_fingerprint());
                    info!("✓ Loaded persistent PQ peer identity from {:?}", pq_path);
                    info!("  PQ Peer Fingerprint (ML-DSA-87 / SHA3-512): pq1:{}", fp);
                    return Ok(config);
                }
                Err(e) => {
                    warn!(
                        "Invalid PQ peer identity in {:?} ({}); regenerating...",
                        pq_path, e
                    );
                }
            },
            Err(e) => {
                warn!("Failed to read PQ peer identity {:?}: {}; regenerating...", pq_path, e);
            }
        }
    }

    let seed = QuantumP2PConfig::generate_identity_seed();
    let config = QuantumP2PConfig::from_seed(*seed);
    let fp = hex::encode(config.pq_peer_fingerprint());

    if let Err(e) = save_bytes_private(&*seed, &pq_path) {
        warn!("Failed to save PQ peer identity to {:?}: {}", pq_path, e);
        warn!("PQ peer identity will not persist across restarts!");
    } else {
        info!("✓ Generated persistent PQ peer identity, saved to {:?}", pq_path);
        info!("  PQ Peer Fingerprint (ML-DSA-87 / SHA3-512): pq1:{}", fp);
    }

    Ok(config)
}

/// Write private key bytes to disk with `0600` Unix permissions.
fn save_bytes_private(bytes: &[u8], path: &Path) -> Result<(), IdentityError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        let mut perms = std::fs::metadata(path)?.permissions();
        perms.set_mode(0o600);
        std::fs::set_permissions(path, perms)?;
    }

    #[cfg(not(unix))]
    {
        std::fs::write(path, bytes)?;
    }

    Ok(())
}

/// Load keypair from file
fn load_keypair_from_file(path: &Path) -> Result<Keypair, IdentityError> {
    let bytes = std::fs::read(path)?;
    
    Keypair::from_protobuf_encoding(&bytes)
        .map_err(|e| IdentityError::DecodeError(e.to_string()))
}

/// Save keypair to file with secure permissions
fn save_keypair_to_file(keypair: &Keypair, path: &Path) -> Result<(), IdentityError> {
    let bytes = keypair.to_protobuf_encoding()
        .map_err(|e| IdentityError::EncodeError(e.to_string()))?;
    
    // Create parent directory if needed
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    
    // Write keypair to file
    std::fs::write(path, &bytes)?;
    
    // Set secure permissions (Unix only)
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(path)?.permissions();
        perms.set_mode(0o600); // Owner read/write only
        std::fs::set_permissions(path, perms)?;
    }
    
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;
    
    #[test]
    fn test_generate_and_load_keypair() {
        let temp_dir = TempDir::new().unwrap();
        let data_dir = temp_dir.path();
        
        // First call should generate
        let keypair1 = load_or_generate_keypair(data_dir).unwrap();
        let peer_id1 = libp2p::PeerId::from(keypair1.public());
        
        // Second call should load same keypair
        let keypair2 = load_or_generate_keypair(data_dir).unwrap();
        let peer_id2 = libp2p::PeerId::from(keypair2.public());
        
        // Peer IDs should match
        assert_eq!(peer_id1, peer_id2);
    }
    
    #[test]
    fn test_keypair_file_created() {
        let temp_dir = TempDir::new().unwrap();
        let data_dir = temp_dir.path();
        
        load_or_generate_keypair(data_dir).unwrap();
        
        // File should exist
        let keypair_path = data_dir.join("peer_id.key");
        assert!(keypair_path.exists());
    }
    
    #[cfg(unix)]
    #[test]
    fn test_secure_file_permissions() {
        use std::os::unix::fs::PermissionsExt;
        
        let temp_dir = TempDir::new().unwrap();
        let data_dir = temp_dir.path();
        
        load_or_generate_keypair(data_dir).unwrap();
        
        let keypair_path = data_dir.join("peer_id.key");
        let perms = std::fs::metadata(&keypair_path).unwrap().permissions();
        let mode = perms.mode() & 0o777;
        
        // Should be 0600 (owner read/write only)
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn test_generate_and_load_pq_identity_persists_fingerprint() {
        let temp_dir = TempDir::new().unwrap();
        let data_dir = temp_dir.path();

        let pq1 = load_or_generate_pq_identity(data_dir).unwrap();
        let pq2 = load_or_generate_pq_identity(data_dir).unwrap();

        assert_eq!(pq1.pq_peer_fingerprint(), pq2.pq_peer_fingerprint());
        assert_eq!(pq1.quantum_identity.public_key, pq2.quantum_identity.public_key);
        assert!(!pq1.quantum_identity.secret_key.is_empty());

        // Verify the persisted ML-DSA-87 + ML-KEM-1024 identity completes a real bound handshake.
        let other = QuantumP2PConfig::from_seed([0x42u8; 32]);
        let (init, pending) = pq2.initiate_hybrid_handshake_bound(b"peer-a|peer-b").unwrap();
        let (resp, _s_resp) = other.respond_hybrid_handshake_bound(&init, b"peer-a|peer-b").unwrap();
        let _s_init = pq2
            .complete_hybrid_handshake_bound(pending, &resp, b"peer-a|peer-b")
            .unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn test_pq_identity_file_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let temp_dir = TempDir::new().unwrap();
        let data_dir = temp_dir.path();

        load_or_generate_pq_identity(data_dir).unwrap();

        let pq_path = data_dir.join(PQ_PEER_KEY_FILE);
        assert!(pq_path.exists());
        assert_eq!(std::fs::read(&pq_path).unwrap().len(), 32);
        let perms = std::fs::metadata(&pq_path).unwrap().permissions();
        assert_eq!(perms.mode() & 0o777, 0o600);
    }

    #[test]
    fn test_corrupted_pq_identity_recovers_cleanly() {
        let temp_dir = TempDir::new().unwrap();
        let data_dir = temp_dir.path();
        std::fs::write(data_dir.join(PQ_PEER_KEY_FILE), b"too-short").unwrap();

        let pq = load_or_generate_pq_identity(data_dir).unwrap();
        assert!(!pq.quantum_identity.secret_key.is_empty());
        assert_eq!(std::fs::read(data_dir.join(PQ_PEER_KEY_FILE)).unwrap().len(), 32);
    }
}

