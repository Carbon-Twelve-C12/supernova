//! Quantum-Safe P2P Networking
//!
//! This module implements post-quantum cryptography for all P2P communications,
//! replacing vulnerable ECDSA/RSA with quantum-resistant alternatives.

use crate::crypto::kem::{decapsulate, encapsulate, KemKeyPair};
use crate::crypto::quantum::{
    sign_quantum, verify_quantum_signature, QuantumKeyPair, QuantumParameters, QuantumScheme,
};
use libp2p::{core::transport::Transport, identity, noise, tcp, yamux, PeerId};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

/// Quantum-safe P2P configuration
#[derive(Debug, Clone)]
pub struct QuantumP2PConfig {
    /// Node's quantum identity
    pub quantum_identity: QuantumKeyPair,

    /// KEM keypair for key exchange
    pub kem_keypair: KemKeyPair,

    /// Quantum security parameters
    pub security_params: QuantumParameters,

    /// Enable hybrid mode (quantum + classical)
    pub hybrid_mode: bool,

    /// Peer quantum keys cache
    pub peer_keys: Arc<RwLock<HashMap<PeerId, QuantumPeerInfo>>>,
}

/// Quantum peer information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuantumPeerInfo {
    /// Peer's quantum public key
    pub quantum_pubkey: Vec<u8>,

    /// Peer's KEM public key
    pub kem_pubkey: Vec<u8>,

    /// Supported quantum schemes
    pub supported_schemes: Vec<QuantumScheme>,

    /// Last key rotation timestamp
    pub key_rotation: u64,

    /// Quantum security level
    pub security_level: u8,
}

/// Quantum-safe handshake protocol
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuantumHandshake {
    /// Protocol version
    pub version: u8,

    /// Sender's quantum public key
    pub quantum_pubkey: Vec<u8>,

    /// Sender's KEM public key
    pub kem_pubkey: Vec<u8>,

    /// Supported schemes
    pub supported_schemes: Vec<QuantumScheme>,

    /// Timestamp
    pub timestamp: u64,

    /// Quantum signature of handshake
    pub signature: Vec<u8>,

    /// Optional classical signature (hybrid mode)
    pub classical_signature: Option<Vec<u8>>,
}

/// Quantum-encrypted message
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuantumMessage {
    /// Message ID
    pub id: [u8; 16],

    /// Encrypted symmetric key (via KEM)
    pub encrypted_key: Vec<u8>,

    /// Encrypted message data
    pub ciphertext: Vec<u8>,

    /// Quantum signature
    pub signature: Vec<u8>,

    /// Message timestamp
    pub timestamp: u64,
}

impl QuantumP2PConfig {
    /// Create new quantum P2P configuration
    pub fn new(security_level: u8) -> Result<Self, P2PError> {
        let params = QuantumParameters {
            scheme: QuantumScheme::Dilithium,
            security_level,
        };

        let quantum_identity = QuantumKeyPair::generate(params)?;
        let kem_keypair = KemKeyPair::generate()?;

        Ok(Self {
            quantum_identity,
            kem_keypair,
            security_params: params,
            hybrid_mode: false,
            peer_keys: Arc::new(RwLock::new(HashMap::new())),
        })
    }

    /// Infallible deterministic constructor (NIST FIPS 204 ML-DSA-87 + FIPS 203 ML-KEM-1024, Level 5)
    /// from a 32-byte seed. Useful for deterministic tests and panic-free fallback paths.
    pub fn from_seed(seed: [u8; 32]) -> Self {
        use crate::crypto::quantum::{MLDSAPrivateKey, MLDSASecurityLevel};
        use sha3::{Digest, Sha3_512};

        let mldsa = MLDSAPrivateKey::from_seed(&seed, MLDSASecurityLevel::Level5);
        let mut h = Sha3_512::new();
        h.update(b"supernova-p2p-kem1024-seed-v2");
        h.update(seed);
        let d = h.finalize();
        let mut kem_d = [0u8; 32];
        let mut kem_z = [0u8; 32];
        kem_d.copy_from_slice(&d[..32]);
        kem_z.copy_from_slice(&d[32..64]);
        let kem_keypair = KemKeyPair::generate_from_seed(kem_d, kem_z);

        let params = QuantumParameters {
            scheme: QuantumScheme::Dilithium,
            security_level: 5,
        };
        let mut sk_seed = [0u8; 64];
        sk_seed[..32].copy_from_slice(&seed);
        sk_seed[32..].copy_from_slice(&kem_d);
        let quantum_identity = QuantumKeyPair::from_seed(&sk_seed, params).unwrap_or_else(|_| {
            QuantumKeyPair {
                public_key: mldsa.public_key().bytes,
                secret_key: Vec::new(),
                parameters: params,
            }
        });

        Self {
            quantum_identity,
            kem_keypair,
            security_params: params,
            hybrid_mode: true,
            peer_keys: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Canonical 32-byte domain-separated SHA3-512 fingerprint of this node's
    /// persistent NIST FIPS 204 ML-DSA-87 identity public key.
    ///
    /// Unlike libp2p's classical Ed25519 `PeerId`, this fingerprint binds directly
    /// to the node's post-quantum signing key used in every hybrid P2P handshake.
    pub fn pq_peer_fingerprint(&self) -> [u8; 32] {
        use crate::crypto::domain_hash::{DomainHasher, DomainTag};

        let mut h = DomainHasher::new(DomainTag::PqPeerIdentity);
        h.update_u8(self.security_params.security_level);
        h.update_part(&self.quantum_identity.public_key);
        h.finalize_32()
    }

    /// Generate a fresh 32-byte CSPRNG seed wrapped in [`Zeroizing`] for
    /// persisting a node's post-quantum ML-DSA-87 + ML-KEM-1024 identity.
    pub fn generate_identity_seed() -> Zeroizing<[u8; 32]> {
        use rand::RngCore;
        let mut seed = Zeroizing::new([0u8; 32]);
        rand::rngs::OsRng.fill_bytes(&mut *seed);
        seed
    }

    /// Deterministically derive a persistent Level 5 (`ML-DSA-87 + ML-KEM-1024`)
    /// configuration from a 32-byte seed slice, wiping the temporary seed buffer on drop.
    pub fn from_seed_slice(bytes: &[u8]) -> Result<Self, P2PError> {
        if bytes.len() != 32 {
            return Err(P2PError::Quantum(
                crate::crypto::quantum::QuantumError::InvalidKey(format!(
                    "PQ identity seed must be 32 bytes, got {}",
                    bytes.len()
                )),
            ));
        }
        let mut seed = Zeroizing::new([0u8; 32]);
        seed.copy_from_slice(bytes);
        Ok(Self::from_seed(*seed))
    }

    /// Create quantum-safe transport
    ///
    /// This creates a hybrid transport that provides:
    /// 1. Classical Noise protocol for libp2p compatibility
    /// 2. Post-quantum key exchange layered on top for quantum resistance
    ///
    /// The hybrid approach ensures:
    /// - Backwards compatibility with existing P2P networks
    /// - Forward security against quantum attacks
    /// - Defense-in-depth (attacker must break BOTH classical and quantum)
    pub fn create_transport(
        &self,
    ) -> Result<
        libp2p::core::transport::Boxed<(PeerId, libp2p::core::muxing::StreamMuxerBox)>,
        P2PError,
    > {
        let tcp_transport = tcp::tokio::Transport::new(tcp::Config::default());

        // Create classical keypair for compatibility layer
        let classical_key = identity::Keypair::generate_ed25519();
        let _peer_id = PeerId::from(classical_key.public());

        // Configure transport with Noise protocol (classical layer)
        // This provides backward compatibility and defense-in-depth
        let transport = tcp_transport
            .upgrade(libp2p::core::upgrade::Version::V1)
            .authenticate(noise::Config::new(&classical_key).map_err(|_| P2PError::Noise)?)
            .multiplex(yamux::Config::default())
            .boxed();

        // NOTE: Post-quantum key exchange is performed at the application layer
        // after the classical connection is established. See `quantum_handshake()`
        // for the KEM-based key exchange that provides quantum resistance.
        //
        // This hybrid approach:
        // 1. Uses classical Noise for transport-level authentication
        // 2. Uses ML-KEM (Kyber) for quantum-resistant key encapsulation
        // 3. All application messages are encrypted with quantum-derived keys
        //
        // Full quantum transport integration requires libp2p changes or custom protocol

        Ok(transport)
    }

    /// Perform quantum handshake with peer
    pub async fn quantum_handshake(&self, peer_id: &PeerId) -> Result<QuantumPeerInfo, P2PError> {
        // Create handshake message
        let handshake = QuantumHandshake {
            version: 1,
            quantum_pubkey: self.quantum_identity.public_key.clone(),
            kem_pubkey: self.kem_keypair.public_key.clone(),
            supported_schemes: vec![
                QuantumScheme::Dilithium,
                QuantumScheme::Falcon,
                QuantumScheme::SphincsPlus,
            ],
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| P2PError::Internal("System time error".to_string()))?
                .as_secs(),
            signature: Vec::new(),
            classical_signature: None,
        };

        // Sign handshake
        let handshake_data = self.serialize_handshake_for_signing(&handshake)?;
        let signature = sign_quantum(&self.quantum_identity, &handshake_data)?;

        let mut signed_handshake = handshake;
        signed_handshake.signature = signature;

        // Exchange handshakes (in production, over network)
        // For now, create peer info
        let peer_info = QuantumPeerInfo {
            quantum_pubkey: signed_handshake.quantum_pubkey.clone(),
            kem_pubkey: signed_handshake.kem_pubkey.clone(),
            supported_schemes: signed_handshake.supported_schemes.clone(),
            key_rotation: signed_handshake.timestamp,
            security_level: self.security_params.security_level,
        };

        // Cache peer info
        self.peer_keys
            .write()
            .map_err(|e| P2PError::Internal(format!("Lock poisoned: {}", e)))?
            .insert(*peer_id, peer_info.clone());

        Ok(peer_info)
    }

    /// Send quantum-encrypted message
    pub async fn send_quantum_message(
        &self,
        peer_id: &PeerId,
        data: &[u8],
    ) -> Result<QuantumMessage, P2PError> {
        // Get peer's quantum info
        let peer_info = self
            .peer_keys
            .read()
            .map_err(|e| P2PError::Internal(format!("Lock poisoned: {}", e)))?
            .get(peer_id)
            .cloned()
            .ok_or(P2PError::PeerNotFound)?;

        // Generate message ID
        let mut id = [0u8; 16];
        use rand::{rngs::OsRng, RngCore};
        OsRng.fill_bytes(&mut id);

        // SECURITY FIX: Use KEM shared secret for encryption
        // Encapsulate creates a shared secret that only the peer can recover
        // by decapsulating with their secret key. This is the standard KEM usage
        // pattern for hybrid encryption (KEM + symmetric cipher).
        let (ciphertext_key, shared_secret) = encapsulate(&peer_info.kem_pubkey)?;
        // SECURITY FIX (R5-16): Wrap the KEM shared secret in Zeroizing so the live
        // ChaCha20 session key is securely erased from memory when this scope ends,
        // instead of leaving a plaintext copy in a dropped Vec<u8>.
        let shared_secret = Zeroizing::new(shared_secret);

        // Encrypt message with the KEM-derived shared secret (32 bytes, matches ChaCha20)
        let ciphertext = self.symmetric_encrypt(data, &shared_secret)?;

        // Sign the message
        let mut message_data = Vec::new();
        message_data.extend_from_slice(id.as_ref());
        message_data.extend_from_slice(ciphertext_key.as_ref());
        message_data.extend_from_slice(ciphertext.as_ref());

        let signature = sign_quantum(&self.quantum_identity, &message_data)?;

        Ok(QuantumMessage {
            id,
            encrypted_key: ciphertext_key,
            ciphertext,
            signature,
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| P2PError::Internal("System time error".to_string()))?
                .as_secs(),
        })
    }

    /// Receive and decrypt quantum message
    pub async fn receive_quantum_message(
        &self,
        peer_id: &PeerId,
        message: &QuantumMessage,
    ) -> Result<Vec<u8>, P2PError> {
        // Get peer's quantum info
        let peer_info = self
            .peer_keys
            .read()
            .map_err(|e| P2PError::Internal(format!("Lock poisoned: {}", e)))?
            .get(peer_id)
            .cloned()
            .ok_or(P2PError::PeerNotFound)?;

        // Verify signature
        let mut message_data = Vec::new();
        message_data.extend_from_slice(message.id.as_ref());
        message_data.extend_from_slice(message.encrypted_key.as_ref());
        message_data.extend_from_slice(message.ciphertext.as_ref());

        // CORRECTNESS FIX (R5-18): Verify against the peer's negotiated scheme/level
        // (cached in peer_info during the handshake), NOT our own self.security_params.
        // Our params are always Dilithium from ::new(), so verifying a peer that signed
        // with Falcon or SPHINCS+ (both advertised at handshake) against our own scheme
        // would misparse the key/signature bytes. Use the peer's preferred (first)
        // advertised scheme and its cached security level for verification.
        let peer_scheme = peer_info
            .supported_schemes
            .first()
            .copied()
            .unwrap_or(QuantumScheme::Dilithium);
        let peer_params = QuantumParameters {
            scheme: peer_scheme,
            security_level: peer_info.security_level,
        };

        let verified = verify_quantum_signature(
            &peer_info.quantum_pubkey,
            &message_data,
            &message.signature,
            peer_params,
        )?;

        if !verified {
            return Err(P2PError::InvalidSignature);
        }

        // Decapsulate symmetric key
        // SECURITY FIX (R5-16): Wrap the KEM shared secret in Zeroizing so the live
        // ChaCha20 session key is securely erased from memory when this scope ends,
        // instead of leaving a plaintext copy in a dropped Vec<u8>.
        let symmetric_key =
            Zeroizing::new(decapsulate(&self.kem_keypair.secret_key, &message.encrypted_key)?);

        // Decrypt message
        let plaintext = self.symmetric_decrypt(&message.ciphertext, &symmetric_key)?;

        Ok(plaintext)
    }

    /// Rotate quantum keys
    pub async fn rotate_keys(&mut self) -> Result<(), P2PError> {
        // Generate new quantum identity
        self.quantum_identity = QuantumKeyPair::generate(self.security_params)?;

        // Generate new KEM keypair
        self.kem_keypair = KemKeyPair::generate()?;

        // Notify all peers of key rotation
        // In production, this would broadcast new keys

        Ok(())
    }

    /// Enable hybrid mode for transition
    pub fn enable_hybrid_mode(&mut self) {
        self.hybrid_mode = true;
    }

    /// Serialize handshake for signing
    fn serialize_handshake_for_signing(
        &self,
        handshake: &QuantumHandshake,
    ) -> Result<Vec<u8>, P2PError> {
        let data = format!(
            "{}:{}:{}:{}:{}",
            handshake.version,
            hex::encode(&handshake.quantum_pubkey),
            hex::encode(&handshake.kem_pubkey),
            handshake
                .supported_schemes
                .iter()
                .map(|s| format!("{:?}", s))
                .collect::<Vec<_>>()
                .join(","),
            handshake.timestamp
        );

        Ok(data.into_bytes())
    }

    /// Symmetric encryption using ChaCha20-Poly1305
    ///
    /// Provides authenticated encryption for message confidentiality and integrity.
    fn symmetric_encrypt(&self, data: &[u8], key: &[u8]) -> Result<Vec<u8>, P2PError> {
        use chacha20poly1305::{
            aead::{Aead, KeyInit},
            ChaCha20Poly1305, Nonce,
        };

        // Ensure key is 32 bytes
        if key.len() < 32 {
            return Err(P2PError::Internal("Invalid key length".to_string()));
        }

        let cipher = ChaCha20Poly1305::new_from_slice(&key[..32])
            .map_err(|e| P2PError::Internal(format!("Cipher init failed: {}", e)))?;

        // Generate random nonce
        let mut nonce_bytes = [0u8; 12];
        use rand::RngCore;
        rand::thread_rng().fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_bytes);

        // Encrypt
        let ciphertext = cipher
            .encrypt(nonce, data)
            .map_err(|e| P2PError::Internal(format!("Encryption failed: {}", e)))?;

        // Prepend nonce to ciphertext
        let mut result = Vec::with_capacity(12 + ciphertext.len());
        result.extend_from_slice(&nonce_bytes);
        result.extend_from_slice(&ciphertext);

        Ok(result)
    }

    /// Symmetric decryption using ChaCha20-Poly1305
    fn symmetric_decrypt(&self, ciphertext: &[u8], key: &[u8]) -> Result<Vec<u8>, P2PError> {
        use chacha20poly1305::{
            aead::{Aead, KeyInit},
            ChaCha20Poly1305, Nonce,
        };

        // Minimum size: 12 byte nonce + 16 byte auth tag
        if ciphertext.len() < 28 {
            return Err(P2PError::InvalidMessage);
        }

        // Ensure key is 32 bytes
        if key.len() < 32 {
            return Err(P2PError::Internal("Invalid key length".to_string()));
        }

        let cipher = ChaCha20Poly1305::new_from_slice(&key[..32])
            .map_err(|e| P2PError::Internal(format!("Cipher init failed: {}", e)))?;

        // Extract nonce from ciphertext
        let nonce = Nonce::from_slice(&ciphertext[..12]);
        let encrypted_data = &ciphertext[12..];

        // Decrypt and verify
        // Note: AEAD authentication and decryption failures are indistinguishable
        // here by design (no padding/error oracle). Map to a dedicated transport
        // error rather than InvalidSignature so decryption failures are not
        // conflated with quantum-signature verification failures.
        cipher
            .decrypt(nonce, encrypted_data)
            .map_err(|_| P2PError::DecryptionFailed) // Auth tag mismatch or decryption failed
    }
}

/// Quantum P2P protocol handler
pub struct QuantumProtocolHandler {
    config: QuantumP2PConfig,
    message_handlers:
        HashMap<String, Box<dyn Fn(&[u8]) -> Result<Vec<u8>, P2PError> + Send + Sync>>,
}

impl QuantumProtocolHandler {
    /// Create new protocol handler
    pub fn new(config: QuantumP2PConfig) -> Self {
        Self {
            config,
            message_handlers: HashMap::new(),
        }
    }

    /// Register message handler
    pub fn register_handler<F>(&mut self, msg_type: &str, handler: F)
    where
        F: Fn(&[u8]) -> Result<Vec<u8>, P2PError> + Send + Sync + 'static,
    {
        self.message_handlers
            .insert(msg_type.to_string(), Box::new(handler));
    }

    /// Handle incoming quantum message
    pub async fn handle_message(
        &self,
        peer_id: &PeerId,
        message: &QuantumMessage,
    ) -> Result<Option<Vec<u8>>, P2PError> {
        // Decrypt message
        let plaintext = self
            .config
            .receive_quantum_message(peer_id, message)
            .await?;

        // Parse message type (first byte)
        if plaintext.is_empty() {
            return Err(P2PError::InvalidMessage);
        }

        let msg_type = match plaintext[0] {
            0x01 => "block",
            0x02 => "transaction",
            0x03 => "ping",
            0x04 => "pong",
            _ => return Err(P2PError::UnknownMessageType),
        };

        // Call appropriate handler
        if let Some(handler) = self.message_handlers.get(msg_type) {
            let response = handler(&plaintext[1..])?;
            Ok(Some(response))
        } else {
            Ok(None)
        }
    }
}

/// P2P Errors
/// Protocol identifier advertised via libp2p Identify for Hybrid X25519 + NIST FIPS 203 ML-KEM-1024 sessions.
pub const HYBRID_PQ_P2P_PROTOCOL_VERSION: &str = "/supernova/pq-hybrid-mlkem1024/2.0.0";

/// Minimum allowed ML-DSA security level on Hybrid PQ P2P handshakes (rejects Level 1 downgrade).
pub const MIN_HYBRID_PQ_SECURITY_LEVEL: u8 = 3;

/// Generate an ephemeral X25519 key pair (RFC 7748 section 5).
///
/// The secret stays in the byte form of the RFC. Reducing it modulo the group order would
/// lose the factor of 8 that clamping puts in, and with it the protection against points of
/// small order.
fn generate_ephemeral_x25519() -> (Zeroizing<[u8; 32]>, [u8; 32]) {
    use curve25519_dalek::MontgomeryPoint;
    use rand::{rngs::OsRng, RngCore};
    let mut secret = Zeroizing::new([0u8; 32]);
    OsRng.fill_bytes(&mut *secret);
    let public = MontgomeryPoint::mul_base_clamped(*secret).to_bytes();
    (secret, public)
}

/// X25519 of RFC 7748 section 5, refusing the all-zero result as in section 6.1.
fn x25519_diffie_hellman(secret_bytes: &[u8; 32], peer_public: &[u8; 32]) -> Result<[u8; 32], P2PError> {
    use curve25519_dalek::MontgomeryPoint;
    let shared = MontgomeryPoint(*peer_public).mul_clamped(*secret_bytes).to_bytes();
    if bool::from(shared.ct_eq(&[0u8; 32])) {
        return Err(P2PError::InvalidMessage);
    }
    Ok(shared)
}

/// Initiator's first handshake message for Hybrid `X25519 + NIST FIPS 203 ML-KEM-1024`
/// (NIST Level 5, module rank `k = 4`) authenticated with NIST FIPS 204 ML-DSA.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HybridHandshakeInit {
    pub protocol_version: u8,
    pub initiator_ephemeral_x25519_pk: [u8; 32],
    #[serde(alias = "initiator_ml_kem_768_ek")]
    pub initiator_ml_kem_1024_ek: Vec<u8>,
    pub initiator_mldsa_pk: Vec<u8>,
    pub security_level: u8,
    pub nonce: [u8; 16],
    pub mldsa_signature: Vec<u8>,
}

/// Initiator's private ephemeral state held in memory until the peer responds.
/// Automatically zeroized on drop.
#[derive(zeroize::Zeroize, zeroize::ZeroizeOnDrop)]
pub struct HybridHandshakePending {
    ephemeral_x25519_sk: [u8; 32],
    ephemeral_x25519_pk: [u8; 32],
    ephemeral_kem: KemKeyPair,
    nonce: [u8; 16],
    #[zeroize(skip)]
    init_transcript: Vec<u8>,
}

/// Responder's reply completing Hybrid `X25519 + NIST FIPS 203 ML-KEM-1024` key exchange.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HybridHandshakeResponse {
    pub protocol_version: u8,
    pub responder_ephemeral_x25519_pk: [u8; 32],
    #[serde(alias = "ml_kem_768_ciphertext")]
    pub ml_kem_1024_ciphertext: Vec<u8>,
    pub responder_mldsa_pk: Vec<u8>,
    pub security_level: u8,
    pub nonce: [u8; 16],
    pub mldsa_signature: Vec<u8>,
}

/// Rekey threshold: rotate symmetric session keys after 100,000 frames in either direction.
pub const HYBRID_PQ_REKEY_FRAME_LIMIT: u64 = 100_000;
/// Rekey threshold: rotate symmetric session keys after 1 GiB encrypted or decrypted.
pub const HYBRID_PQ_REKEY_BYTE_LIMIT: u64 = 1024 * 1024 * 1024;
/// Rekey threshold: rotate symmetric session keys after 24 hours.
pub const HYBRID_PQ_REKEY_MAX_AGE_SECS: u64 = 24 * 3600;

/// Active forward-secret Hybrid `X25519 + ML-KEM-1024` (NIST Level 5) P2P session using
/// directional ChaCha20-Poly1305 AEAD keys, monotonic sequence counters, and one-way
/// symmetric ratchet rekeying (defeating replay, reflection, and "Harvest Now, Decrypt Later").
#[derive(Clone)]
pub struct HybridPqSession {
    send_key: Zeroizing<[u8; 32]>,
    recv_key: Zeroizing<[u8; 32]>,
    send_counter: u64,
    recv_counter: u64,
    rekey_epoch: u64,
    bytes_sent: u64,
    bytes_received: u64,
    last_rekey_at: std::time::Instant,
    peer_mldsa_pk: Vec<u8>,
}

impl std::fmt::Debug for HybridPqSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HybridPqSession")
            .field("send_key", &"[REDACTED]")
            .field("recv_key", &"[REDACTED]")
            .field("send_counter", &self.send_counter)
            .field("recv_counter", &self.recv_counter)
            .field("rekey_epoch", &self.rekey_epoch)
            .field("bytes_sent", &self.bytes_sent)
            .field("bytes_received", &self.bytes_received)
            .field("peer_mldsa_pk_len", &self.peer_mldsa_pk.len())
            .finish()
    }
}

impl HybridPqSession {
    fn derive_directional_keys(
        master_key: &[u8; 32],
        is_initiator: bool,
    ) -> (Zeroizing<[u8; 32]>, Zeroizing<[u8; 32]>) {
        use sha3::{Digest, Sha3_512};
        let mut h = Sha3_512::new();
        h.update(b"supernova-p2p-directional-keys-v2");
        h.update(master_key);
        let mut digest = Zeroizing::new([0u8; 64]);
        digest.copy_from_slice(&h.finalize());
        let mut init_to_resp = Zeroizing::new([0u8; 32]);
        let mut resp_to_init = Zeroizing::new([0u8; 32]);
        init_to_resp.copy_from_slice(&digest[..32]);
        resp_to_init.copy_from_slice(&digest[32..64]);
        if is_initiator {
            (init_to_resp, resp_to_init)
        } else {
            (resp_to_init, init_to_resp)
        }
    }

    /// Encrypt an outbound P2P frame under the hybrid X25519+ML-KEM-1024 AEAD session key.
    /// Wire format: `[8-byte BE sequence_counter || ChaCha20Poly1305 ciphertext+tag]`.
    pub fn encrypt_frame(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, P2PError> {
        use chacha20poly1305::{
            aead::{Aead, KeyInit},
            ChaCha20Poly1305, Nonce,
        };
        let seq = self.send_counter;
        self.send_counter = self
            .send_counter
            .checked_add(1)
            .ok_or_else(|| P2PError::Internal("Session nonce counter exhausted; rekey required".to_string()))?;

        let mut nonce_bytes = [0u8; 12];
        nonce_bytes[4..12].copy_from_slice(&seq.to_be_bytes());
        let cipher = ChaCha20Poly1305::new(chacha20poly1305::Key::from_slice(&*self.send_key));
        let ct = cipher
            .encrypt(Nonce::from_slice(&nonce_bytes), plaintext)
            .map_err(|_| P2PError::Internal("AEAD encryption failed".to_string()))?;

        let mut frame = Vec::with_capacity(8 + ct.len());
        frame.extend_from_slice(&seq.to_be_bytes());
        frame.extend_from_slice(&ct);
        self.bytes_sent = self.bytes_sent.saturating_add(plaintext.len() as u64);
        Ok(frame)
    }

    /// Decrypt and authenticate an inbound P2P frame, strictly rejecting replayed
    /// or out-of-order sequence numbers.
    pub fn decrypt_frame(&mut self, frame: &[u8]) -> Result<Vec<u8>, P2PError> {
        use chacha20poly1305::{
            aead::{Aead, KeyInit},
            ChaCha20Poly1305, Nonce,
        };
        if frame.len() < 8 + 16 {
            return Err(P2PError::DecryptionFailed);
        }
        let seq = u64::from_be_bytes([
            frame[0], frame[1], frame[2], frame[3], frame[4], frame[5], frame[6], frame[7],
        ]);
        // Reject replayed/out-of-order frames AND `u64::MAX` (prevents saturating_add
        // counter pinning / infinite replay at u64::MAX; matches encrypt_frame's checked_add).
        if seq == u64::MAX || seq < self.recv_counter {
            return Err(P2PError::DecryptionFailed);
        }

        let mut nonce_bytes = [0u8; 12];
        nonce_bytes[4..12].copy_from_slice(&seq.to_be_bytes());
        let cipher = ChaCha20Poly1305::new(chacha20poly1305::Key::from_slice(&*self.recv_key));
        let plaintext = cipher
            .decrypt(Nonce::from_slice(&nonce_bytes), &frame[8..])
            .map_err(|_| P2PError::DecryptionFailed)?;

        self.recv_counter = seq.saturating_add(1);
        self.bytes_received = self.bytes_received.saturating_add(plaintext.len() as u64);
        Ok(plaintext)
    }

    /// Returns `true` when this session has reached its frame, byte (1 GiB), or age (24h)
    /// threshold and should advance via [`Self::rekey`] or perform a fresh hybrid handshake.
    pub fn needs_rekey(&self) -> bool {
        self.send_counter >= HYBRID_PQ_REKEY_FRAME_LIMIT
            || self.recv_counter >= HYBRID_PQ_REKEY_FRAME_LIMIT
            || self.bytes_sent >= HYBRID_PQ_REKEY_BYTE_LIMIT
            || self.bytes_received >= HYBRID_PQ_REKEY_BYTE_LIMIT
            || self.last_rekey_at.elapsed().as_secs() >= HYBRID_PQ_REKEY_MAX_AGE_SECS
    }

    /// Current symmetric ratchet rekey epoch (`0` for initial handshake keys).
    pub fn rekey_epoch(&self) -> u64 {
        self.rekey_epoch
    }

    /// One-way forward-secret symmetric ratchet rekey using [`DomainHasher`] (SHA3-512).
    /// Replaces `send_key` and `recv_key` (zeroizing prior keys on drop), resets sequence
    /// counters to `0`, and increments `rekey_epoch`.
    pub fn rekey(&mut self) -> Result<u64, P2PError> {
        use crate::crypto::domain_hash::{DomainHasher, DomainTag};

        let next_epoch = self
            .rekey_epoch
            .checked_add(1)
            .ok_or_else(|| P2PError::Internal("Rekey epoch overflow; fresh handshake required".to_string()))?;

        let mut h_send = DomainHasher::new(DomainTag::PqSessionRekey);
        h_send
            .update_part(b"direction-key")
            .update_u64(next_epoch)
            .update_part(&*self.send_key);
        let next_send = Zeroizing::new(h_send.finalize_32());

        let mut h_recv = DomainHasher::new(DomainTag::PqSessionRekey);
        h_recv
            .update_part(b"direction-key")
            .update_u64(next_epoch)
            .update_part(&*self.recv_key);
        let next_recv = Zeroizing::new(h_recv.finalize_32());

        self.send_key = next_send;
        self.recv_key = next_recv;
        self.send_counter = 0;
        self.recv_counter = 0;
        self.bytes_sent = 0;
        self.bytes_received = 0;
        self.rekey_epoch = next_epoch;
        self.last_rekey_at = std::time::Instant::now();
        Ok(next_epoch)
    }

    pub fn peer_mldsa_pubkey(&self) -> &[u8] {
        &self.peer_mldsa_pk
    }
}

impl QuantumP2PConfig {
    fn hybrid_init_signing_bytes(
        protocol_version: u8,
        x25519_pk: &[u8; 32],
        ml_kem_ek: &[u8],
        mldsa_pk: &[u8],
        security_level: u8,
        nonce: &[u8; 16],
        channel_binding: &[u8],
    ) -> Vec<u8> {
        let mut buf = Vec::with_capacity(
            96 + ml_kem_ek.len() + mldsa_pk.len() + channel_binding.len(),
        );
        buf.extend_from_slice(b"supernova-hybrid-init-v2");
        buf.push(protocol_version);
        buf.extend_from_slice(x25519_pk);
        buf.extend_from_slice(&(ml_kem_ek.len() as u32).to_le_bytes());
        buf.extend_from_slice(ml_kem_ek);
        buf.extend_from_slice(&(mldsa_pk.len() as u32).to_le_bytes());
        buf.extend_from_slice(mldsa_pk);
        buf.push(security_level);
        buf.extend_from_slice(nonce);
        buf.extend_from_slice(&(channel_binding.len() as u32).to_le_bytes());
        buf.extend_from_slice(channel_binding);
        buf
    }

    fn hybrid_resp_signing_bytes(
        protocol_version: u8,
        init_transcript: &[u8],
        resp_x25519_pk: &[u8; 32],
        ml_kem_ct: &[u8],
        resp_mldsa_pk: &[u8],
        security_level: u8,
        nonce: &[u8; 16],
        channel_binding: &[u8],
    ) -> Vec<u8> {
        let mut buf = Vec::with_capacity(
            96 + init_transcript.len() + ml_kem_ct.len() + resp_mldsa_pk.len() + channel_binding.len(),
        );
        buf.extend_from_slice(b"supernova-hybrid-resp-v2");
        buf.push(protocol_version);
        buf.extend_from_slice(&(init_transcript.len() as u32).to_le_bytes());
        buf.extend_from_slice(init_transcript);
        buf.extend_from_slice(resp_x25519_pk);
        buf.extend_from_slice(&(ml_kem_ct.len() as u32).to_le_bytes());
        buf.extend_from_slice(ml_kem_ct);
        buf.extend_from_slice(&(resp_mldsa_pk.len() as u32).to_le_bytes());
        buf.extend_from_slice(resp_mldsa_pk);
        buf.push(security_level);
        buf.extend_from_slice(nonce);
        buf.extend_from_slice(&(channel_binding.len() as u32).to_le_bytes());
        buf.extend_from_slice(channel_binding);
        buf
    }

    /// Step 1 (Initiator): generate ephemeral X25519 + FIPS 203 ML-KEM-1024 keys
    /// and sign the handshake init with our long-term FIPS 204 ML-DSA identity.
    pub fn initiate_hybrid_handshake(&self) -> Result<(HybridHandshakeInit, HybridHandshakePending), P2PError> {
        self.initiate_hybrid_handshake_bound(b"")
    }

    /// Step 1 (Initiator) with explicit transport/PeerId channel binding (defeats MitM).
    pub fn initiate_hybrid_handshake_bound(
        &self,
        channel_binding: &[u8],
    ) -> Result<(HybridHandshakeInit, HybridHandshakePending), P2PError> {
        use rand::{rngs::OsRng, RngCore};
        let (x25519_sk, x25519_pk) = generate_ephemeral_x25519();
        let ephemeral_kem = KemKeyPair::generate()?;
        let mut nonce = [0u8; 16];
        OsRng.fill_bytes(&mut nonce);

        let transcript = Self::hybrid_init_signing_bytes(
            2,
            &x25519_pk,
            &ephemeral_kem.public_key,
            &self.quantum_identity.public_key,
            self.security_params.security_level,
            &nonce,
            channel_binding,
        );
        let signature = sign_quantum(&self.quantum_identity, &transcript)?;

        let init = HybridHandshakeInit {
            protocol_version: 2,
            initiator_ephemeral_x25519_pk: x25519_pk,
            initiator_ml_kem_1024_ek: ephemeral_kem.public_key.clone(),
            initiator_mldsa_pk: self.quantum_identity.public_key.clone(),
            security_level: self.security_params.security_level,
            nonce,
            mldsa_signature: signature,
        };
        let pending = HybridHandshakePending {
            ephemeral_x25519_sk: *x25519_sk,
            ephemeral_x25519_pk: x25519_pk,
            ephemeral_kem,
            nonce,
            init_transcript: transcript,
        };
        Ok((init, pending))
    }

    /// Step 2 (Responder): verify initiator's ML-DSA signature, perform X25519 ECDH
    /// + FIPS 203 ML-KEM-1024 encapsulation, sign the response, and return the active session.
    pub fn respond_hybrid_handshake(
        &self,
        init: &HybridHandshakeInit,
    ) -> Result<(HybridHandshakeResponse, HybridPqSession), P2PError> {
        self.respond_hybrid_handshake_bound(init, b"")
    }

    /// Step 2 (Responder) with explicit transport/PeerId channel binding and minimum
    /// security-level enforcement (rejects ML-DSA security-level downgrade).
    pub fn respond_hybrid_handshake_bound(
        &self,
        init: &HybridHandshakeInit,
        channel_binding: &[u8],
    ) -> Result<(HybridHandshakeResponse, HybridPqSession), P2PError> {
        use rand::{rngs::OsRng, RngCore};
        if init.protocol_version != 2 {
            return Err(P2PError::InvalidMessage);
        }
        // Reject ML-DSA security-level downgrade below floor (Level 3 minimum; Level 5 if required)
        let min_level = self.security_params.security_level.max(MIN_HYBRID_PQ_SECURITY_LEVEL);
        if init.security_level < min_level {
            return Err(P2PError::InvalidMessage);
        }
        let init_transcript = Self::hybrid_init_signing_bytes(
            init.protocol_version,
            &init.initiator_ephemeral_x25519_pk,
            &init.initiator_ml_kem_1024_ek,
            &init.initiator_mldsa_pk,
            init.security_level,
            &init.nonce,
            channel_binding,
        );
        let init_params = QuantumParameters {
            scheme: QuantumScheme::Dilithium,
            security_level: init.security_level,
        };
        let sig_ok = verify_quantum_signature(
            &init.initiator_mldsa_pk,
            &init_transcript,
            &init.mldsa_signature,
            init_params,
        )?;
        if !sig_ok {
            return Err(P2PError::InvalidSignature);
        }

        let (resp_x25519_sk, resp_x25519_pk) = generate_ephemeral_x25519();
        let classical_ss = Zeroizing::new(x25519_diffie_hellman(
            &resp_x25519_sk,
            &init.initiator_ephemeral_x25519_pk,
        )?);
        let (ml_kem_ct, ml_kem_ss) = encapsulate(&init.initiator_ml_kem_1024_ek)?;
        let ml_kem_ss = Zeroizing::new(ml_kem_ss);

        let mut resp_nonce = [0u8; 16];
        OsRng.fill_bytes(&mut resp_nonce);

        let resp_transcript = Self::hybrid_resp_signing_bytes(
            2,
            &init_transcript,
            &resp_x25519_pk,
            &ml_kem_ct,
            &self.quantum_identity.public_key,
            self.security_params.security_level,
            &resp_nonce,
            channel_binding,
        );
        let resp_sig = sign_quantum(&self.quantum_identity, &resp_transcript)?;

        let master_key = Zeroizing::new(crate::crypto::kem::derive_hybrid_p2p_session_key(
            classical_ss.as_ref(),
            ml_kem_ss.as_ref(),
            &resp_transcript,
        )?);
        let (send_key, recv_key) = HybridPqSession::derive_directional_keys(&master_key, false);

        let response = HybridHandshakeResponse {
            protocol_version: 2,
            responder_ephemeral_x25519_pk: resp_x25519_pk,
            ml_kem_1024_ciphertext: ml_kem_ct,
            responder_mldsa_pk: self.quantum_identity.public_key.clone(),
            security_level: self.security_params.security_level,
            nonce: resp_nonce,
            mldsa_signature: resp_sig,
        };
        let session = HybridPqSession {
            send_key,
            recv_key,
            send_counter: 0,
            recv_counter: 0,
            rekey_epoch: 0,
            bytes_sent: 0,
            bytes_received: 0,
            last_rekey_at: std::time::Instant::now(),
            peer_mldsa_pk: init.initiator_mldsa_pk.clone(),
        };
        Ok((response, session))
    }

    /// Step 3 (Initiator): verify responder's ML-DSA signature, perform X25519 ECDH
    /// + FIPS 203 ML-KEM-1024 decapsulation, and establish the matching AEAD session.
    pub fn complete_hybrid_handshake(
        &self,
        pending: HybridHandshakePending,
        resp: &HybridHandshakeResponse,
    ) -> Result<HybridPqSession, P2PError> {
        self.complete_hybrid_handshake_bound(pending, resp, b"")
    }

    /// Step 3 (Initiator) with explicit transport/PeerId channel binding & security-level floor.
    pub fn complete_hybrid_handshake_bound(
        &self,
        pending: HybridHandshakePending,
        resp: &HybridHandshakeResponse,
        channel_binding: &[u8],
    ) -> Result<HybridPqSession, P2PError> {
        if resp.protocol_version != 2 {
            return Err(P2PError::InvalidMessage);
        }
        let min_level = self.security_params.security_level.max(MIN_HYBRID_PQ_SECURITY_LEVEL);
        if resp.security_level < min_level {
            return Err(P2PError::InvalidMessage);
        }
        let resp_transcript = Self::hybrid_resp_signing_bytes(
            resp.protocol_version,
            &pending.init_transcript,
            &resp.responder_ephemeral_x25519_pk,
            &resp.ml_kem_1024_ciphertext,
            &resp.responder_mldsa_pk,
            resp.security_level,
            &resp.nonce,
            channel_binding,
        );
        let resp_params = QuantumParameters {
            scheme: QuantumScheme::Dilithium,
            security_level: resp.security_level,
        };
        let sig_ok = verify_quantum_signature(
            &resp.responder_mldsa_pk,
            &resp_transcript,
            &resp.mldsa_signature,
            resp_params,
        )?;
        if !sig_ok {
            return Err(P2PError::InvalidSignature);
        }

        let classical_ss = Zeroizing::new(x25519_diffie_hellman(
            &pending.ephemeral_x25519_sk,
            &resp.responder_ephemeral_x25519_pk,
        )?);
        let ml_kem_ss = Zeroizing::new(decapsulate(
            &pending.ephemeral_kem.secret_key,
            &resp.ml_kem_1024_ciphertext,
        )?);

        let master_key = Zeroizing::new(crate::crypto::kem::derive_hybrid_p2p_session_key(
            classical_ss.as_ref(),
            ml_kem_ss.as_ref(),
            &resp_transcript,
        )?);
        let (send_key, recv_key) = HybridPqSession::derive_directional_keys(&master_key, true);

        Ok(HybridPqSession {
            send_key,
            recv_key,
            send_counter: 0,
            recv_counter: 0,
            rekey_epoch: 0,
            bytes_sent: 0,
            bytes_received: 0,
            last_rekey_at: std::time::Instant::now(),
            peer_mldsa_pk: resp.responder_mldsa_pk.clone(),
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum P2PError {
    #[error("Quantum error: {0}")]
    Quantum(#[from] crate::crypto::quantum::QuantumError),

    #[error("KEM error: {0}")]
    Kem(#[from] crate::crypto::kem::KemError),

    #[error("Noise protocol error")]
    Noise,

    #[error("Peer not found")]
    PeerNotFound,

    #[error("Invalid signature")]
    InvalidSignature,

    #[error("Decryption failed")]
    DecryptionFailed,

    #[error("Invalid message")]
    InvalidMessage,

    #[error("Unknown message type")]
    UnknownMessageType,

    #[error("Serialization error")]
    Serialization,

    #[error("Internal error: {0}")]
    Internal(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_quantum_handshake() {
        let config1 = QuantumP2PConfig::new(3).unwrap();
        let config2 = QuantumP2PConfig::new(3).unwrap();

        let peer_id = PeerId::random();

        // Perform handshake
        let peer_info = config1.quantum_handshake(&peer_id).await.unwrap();

        assert!(!peer_info.quantum_pubkey.is_empty());
        assert!(!peer_info.kem_pubkey.is_empty());
        assert_eq!(peer_info.security_level, 3);
    }

    #[tokio::test]
    async fn test_quantum_messaging() {
        let mut config1 = QuantumP2PConfig::new(3).unwrap();
        let config2 = QuantumP2PConfig::new(3).unwrap();

        let peer_id1 = PeerId::random();
        let peer_id2 = PeerId::random();

        // Exchange handshakes
        let peer_info1 = config1.quantum_handshake(&peer_id2).await.unwrap();

        // Manually add peer info for testing
        config1.peer_keys.write().unwrap().insert(
            peer_id2,
            QuantumPeerInfo {
                quantum_pubkey: config2.quantum_identity.public_key.clone(),
                kem_pubkey: config2.kem_keypair.public_key.clone(),
                supported_schemes: vec![QuantumScheme::Dilithium],
                key_rotation: 0,
                security_level: 3,
            },
        );

        // Send message
        let message = b"Hello Quantum World!";
        let encrypted = config1
            .send_quantum_message(&peer_id2, message)
            .await
            .unwrap();

        // Receive message
        config2.peer_keys.write().unwrap().insert(
            peer_id1,
            QuantumPeerInfo {
                quantum_pubkey: config1.quantum_identity.public_key.clone(),
                kem_pubkey: config1.kem_keypair.public_key.clone(),
                supported_schemes: vec![QuantumScheme::Dilithium],
                key_rotation: 0,
                security_level: 3,
            },
        );

        // Verify the protocol structure
        assert!(!encrypted.id.is_empty(), "Message should have ID");
        assert!(
            !encrypted.encrypted_key.is_empty(),
            "Message should have encrypted key"
        );
        assert!(
            !encrypted.ciphertext.is_empty(),
            "Message should have ciphertext"
        );
        assert!(
            !encrypted.signature.is_empty(),
            "Message should have signature"
        );

        // Verify encryption happened (ciphertext should be different from plaintext)
        assert_ne!(
            encrypted.ciphertext,
            message.to_vec(),
            "Ciphertext should be different from plaintext"
        );
    }

    #[tokio::test]
    async fn test_quantum_message_roundtrip_zeroized() {
        // R5-16: Ensure wrapping KEM shared secrets in Zeroizing does not break the
        // encrypt (send) / decrypt (receive) round-trip. The Zeroizing wrapper must
        // still deref cleanly into the symmetric cipher key.
        let config1 = QuantumP2PConfig::new(3).unwrap();
        let config2 = QuantumP2PConfig::new(3).unwrap();

        let peer_id1 = PeerId::random();
        let peer_id2 = PeerId::random();

        // config1 knows config2's KEM/quantum keys (recipient).
        config1.peer_keys.write().unwrap().insert(
            peer_id2,
            QuantumPeerInfo {
                quantum_pubkey: config2.quantum_identity.public_key.clone(),
                kem_pubkey: config2.kem_keypair.public_key.clone(),
                supported_schemes: vec![QuantumScheme::Dilithium],
                key_rotation: 0,
                security_level: 3,
            },
        );

        // config2 knows config1's quantum key (to verify the sender signature).
        config2.peer_keys.write().unwrap().insert(
            peer_id1,
            QuantumPeerInfo {
                quantum_pubkey: config1.quantum_identity.public_key.clone(),
                kem_pubkey: config1.kem_keypair.public_key.clone(),
                supported_schemes: vec![QuantumScheme::Dilithium],
                key_rotation: 0,
                security_level: 3,
            },
        );

        let plaintext = b"Quantum shared secrets must zeroize after use";
        let encrypted = config1
            .send_quantum_message(&peer_id2, plaintext)
            .await
            .unwrap();

        let decrypted = config2
            .receive_quantum_message(&peer_id1, &encrypted)
            .await
            .unwrap();

        assert_eq!(
            decrypted,
            plaintext.to_vec(),
            "Round-trip must recover the original plaintext after Zeroizing wrapping"
        );
    }

    #[tokio::test]
    async fn test_receive_uses_peer_negotiated_scheme() {
        // R5-18: receive_quantum_message must verify using the peer's negotiated
        // scheme (cached in peer_info.supported_schemes), NOT our own security_params.
        // Here config1 signs with its Dilithium identity, but config2 caches a peer_info
        // whose preferred (first) advertised scheme is Falcon. Because verification now
        // sources the scheme from peer_info, the Falcon/Dilithium mismatch must be
        // rejected. Before the fix, verification used self.security_params (Dilithium)
        // and would have wrongly succeeded, ignoring the negotiated scheme entirely.
        let config1 = QuantumP2PConfig::new(3).unwrap();
        let config2 = QuantumP2PConfig::new(3).unwrap();

        let peer_id1 = PeerId::random();
        let peer_id2 = PeerId::random();

        // config1 knows config2's KEM/quantum keys (recipient).
        config1.peer_keys.write().unwrap().insert(
            peer_id2,
            QuantumPeerInfo {
                quantum_pubkey: config2.quantum_identity.public_key.clone(),
                kem_pubkey: config2.kem_keypair.public_key.clone(),
                supported_schemes: vec![QuantumScheme::Dilithium],
                key_rotation: 0,
                security_level: 3,
            },
        );

        // config2 caches config1 with a mismatched preferred scheme (Falcon first).
        config2.peer_keys.write().unwrap().insert(
            peer_id1,
            QuantumPeerInfo {
                quantum_pubkey: config1.quantum_identity.public_key.clone(),
                kem_pubkey: config1.kem_keypair.public_key.clone(),
                supported_schemes: vec![QuantumScheme::Falcon, QuantumScheme::Dilithium],
                key_rotation: 0,
                security_level: 3,
            },
        );

        let encrypted = config1
            .send_quantum_message(&peer_id2, b"scheme negotiation matters")
            .await
            .unwrap();

        // Verification must consult the negotiated scheme (Falcon) and reject the
        // Dilithium-signed message rather than silently accepting under our own scheme.
        let result = config2.receive_quantum_message(&peer_id1, &encrypted).await;
        assert!(
            result.is_err(),
            "receive must use the peer's negotiated scheme, not self.security_params"
        );
    }

    #[tokio::test]
    async fn test_key_rotation() {
        let mut config = QuantumP2PConfig::new(3).unwrap();

        let old_pubkey = config.quantum_identity.public_key.clone();
        let old_kem = config.kem_keypair.public_key.clone();

        config.rotate_keys().await.unwrap();

        assert_ne!(config.quantum_identity.public_key, old_pubkey);
        assert_ne!(config.kem_keypair.public_key, old_kem);
    }

    #[test]
    fn test_symmetric_decrypt_tamper_reports_decryption_failure() {
        // R5-19: A tampered ciphertext (AEAD auth-tag mismatch) must surface as
        // P2PError::DecryptionFailed, NOT P2PError::InvalidSignature. Conflating
        // transport-decryption failure with quantum-signature failure misdirects
        // debugging and peer-scoring. The error message is kept generic to avoid
        // acting as a decryption oracle.
        let config = QuantumP2PConfig::new(3).unwrap();
        let key = [7u8; 32];

        let ciphertext = config
            .symmetric_encrypt(b"authenticated payload", &key)
            .unwrap();

        // A clean round-trip still succeeds.
        let recovered = config.symmetric_decrypt(&ciphertext, &key).unwrap();
        assert_eq!(recovered, b"authenticated payload".to_vec());

        // Flip a byte in the authenticated ciphertext body (past the 12-byte nonce).
        let mut tampered = ciphertext.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0xFF;

        match config.symmetric_decrypt(&tampered, &key) {
            Err(P2PError::DecryptionFailed) => {}
            other => panic!("expected DecryptionFailed, got {:?}", other),
        }
    }

    /// RFC 7748 sections 5.2 and 6.1.
    #[test]
    fn x25519_matches_rfc7748() {
        let bytes = |s: &str| -> [u8; 32] { hex::decode(s).unwrap().try_into().unwrap() };
        for (scalar, u, shared) in [
            (
                "a546e36bf0527c9d3b16154b82465edd62144c0ac1fc5a18506a2244ba449ac4",
                "e6db6867583030db3594c1a424b15f7c726624ec26b3353b10a903a6d0ab1c4c",
                "c3da55379de9c6908e94ea4df28d084f32eccf03491c71f754b4075577a28552",
            ),
            (
                "4b66e9d4d1b4673c5ad22691957d6af5c11b6421e0ea01d42ca4169e7918ba0d",
                "e5210f12786811d3f4b7959d0538ae2c31dbe7106fc03c3efc4cd549c715a493",
                "95cbde9476e8907d7aade45cb4b873f88b595a68799fa152e6f8f7647aac7957",
            ),
        ] {
            let got = x25519_diffie_hellman(&bytes(scalar), &bytes(u)).unwrap();
            assert_eq!(got, bytes(shared));
        }
    }

    /// Points of small order make the shared secret independent of our key. Clamping makes
    /// every scalar a multiple of the cofactor, so they must give zero and be refused, for
    /// every key and not only for some.
    #[test]
    fn x25519_refuses_every_low_order_point() {
        let low_order = [
            "0000000000000000000000000000000000000000000000000000000000000000",
            "0100000000000000000000000000000000000000000000000000000000000000",
            "e0eb7a7c3b41b8ae1656e3faf19fc46ada098deb9c32b1fd866205165f49b800",
            "5f9c95bca3508c24b1d0b1559c83ef5b04445cc4581c8e86d8224eddd09f1157",
            "ecffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
            "edffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
            "eeffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
        ];
        for point in low_order {
            let point: [u8; 32] = hex::decode(point).unwrap().try_into().unwrap();
            for _ in 0..32 {
                let (secret, _) = generate_ephemeral_x25519();
                assert!(
                    x25519_diffie_hellman(&secret, &point).is_err(),
                    "accepted low-order point {}",
                    hex::encode(point)
                );
            }
        }
    }

    #[test]
    fn test_hybrid_x25519_mlkem1024_p2p_session_and_replay_protection() {
        use crate::crypto::kem::{ML_KEM_1024_CT_LEN, ML_KEM_1024_EK_LEN};

        let alice = QuantumP2PConfig::new(5).unwrap();
        let bob = QuantumP2PConfig::new(5).unwrap();

        // 1. Complete 3-step mutual ML-DSA-87 + X25519 + NIST FIPS 203 ML-KEM-1024 (Level 5) handshake
        let (init, pending) = alice.initiate_hybrid_handshake().unwrap();
        assert_eq!(init.protocol_version, 2);
        assert_eq!(init.initiator_ml_kem_1024_ek.len(), ML_KEM_1024_EK_LEN);

        let (resp, mut bob_session) = bob.respond_hybrid_handshake(&init).unwrap();
        assert_eq!(resp.protocol_version, 2);
        assert_eq!(resp.ml_kem_1024_ciphertext.len(), ML_KEM_1024_CT_LEN);

        let mut alice_session = alice.complete_hybrid_handshake(pending, &resp).unwrap();

        // 2. Bidirectional ChaCha20-Poly1305 AEAD framing
        let frame_a2b = alice_session.encrypt_frame(b"block-header-42").unwrap();
        let dec_b = bob_session.decrypt_frame(&frame_a2b).unwrap();
        assert_eq!(dec_b, b"block-header-42");

        let frame_b2a = bob_session.encrypt_frame(b"tx-witness-payload").unwrap();
        let dec_a = alice_session.decrypt_frame(&frame_b2a).unwrap();
        assert_eq!(dec_a, b"tx-witness-payload");

        // 3. Replay of already-accepted frame MUST be rejected
        assert!(matches!(
            bob_session.decrypt_frame(&frame_a2b),
            Err(P2PError::DecryptionFailed)
        ));

        // 4. MITM tampering with handshake init MUST be rejected by ML-DSA verification
        let (mut tampered_init, _pending2) = alice.initiate_hybrid_handshake().unwrap();
        tampered_init.initiator_ephemeral_x25519_pk[0] ^= 0xFF;
        assert!(matches!(
            bob.respond_hybrid_handshake(&tampered_init),
            Err(P2PError::InvalidSignature)
        ));

        // 5. One-way forward-secret symmetric ratchet rekeying
        let pre_rekey_frame = alice_session.encrypt_frame(b"epoch-0-frame").unwrap();
        assert_eq!(alice_session.rekey().unwrap(), 1);
        assert_eq!(bob_session.rekey().unwrap(), 1);
        // Pre-rekey frame MUST fail decryption after epoch advance
        assert!(matches!(
            bob_session.decrypt_frame(&pre_rekey_frame),
            Err(P2PError::DecryptionFailed)
        ));
        let post_rekey_frame = alice_session.encrypt_frame(b"epoch-1-frame").unwrap();
        assert_eq!(bob_session.decrypt_frame(&post_rekey_frame).unwrap(), b"epoch-1-frame");
        assert!(!alice_session.needs_rekey());
    }

    #[test]
    fn test_pq_peer_fingerprint_deterministic_and_seed_validated() {
        let seed = [0xA5u8; 32];
        let a = QuantumP2PConfig::from_seed_slice(&seed).unwrap();
        let b = QuantumP2PConfig::from_seed_slice(&seed).unwrap();
        let c = QuantumP2PConfig::from_seed_slice(&[0x5Au8; 32]).unwrap();

        assert_eq!(a.pq_peer_fingerprint(), b.pq_peer_fingerprint());
        assert_ne!(a.pq_peer_fingerprint(), c.pq_peer_fingerprint());
        assert!(matches!(
            QuantumP2PConfig::from_seed_slice(&[0u8; 31]),
            Err(P2PError::Quantum(crate::crypto::quantum::QuantumError::InvalidKey(_)))
        ));
    }
}
