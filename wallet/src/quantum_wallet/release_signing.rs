//! Detached NIST FIPS 204 ML-DSA-87 release artifact signing and verification.
//!
//! Provides a pure post-quantum supply-chain signature layer (zero elliptic curves)
//! designed to co-sign `SHA256SUMS` and release archives alongside Sigstore Cosign.
//! Every signature binds the release tag, exact SHA-256 digest, and byte length
//! under [`DomainTag::ReleaseArtifact`].
//!
//! All production paths are strictly panic-free (`ADR-0009`).

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest as Sha2Digest, Sha256};
use std::path::Path;
use supernova_core::crypto::domain_hash::{DomainHasher, DomainTag};
use supernova_core::crypto::quantum::{
    MLDSAPrivateKey, MLDSAPublicKey, MLDSASecurityLevel, ML_DSA_87_PK_LEN,
};
use zeroize::Zeroizing;

/// Version prefix for serialized ML-DSA-87 release signing secret key files (`0600`).
pub const SECRET_KEY_PREFIX: &str = "supernova-mldsa87-secret-v1:";
/// Version prefix for serialized ML-DSA-87 release verification public key files.
pub const PUBLIC_KEY_PREFIX: &str = "supernova-mldsa87-pub-v1:";
/// Canonical signature envelope format identifier.
pub const SIGNATURE_FORMAT: &str = "supernova-release-sig-v1";
/// Canonical algorithm label recorded in detached signature envelopes.
pub const SIGNATURE_ALGORITHM: &str = "ML-DSA-87-FIPS-204";

/// Detached NIST FIPS 204 ML-DSA-87 signature envelope for a release artifact.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReleaseSignature {
    pub format: String,
    pub algorithm: String,
    pub tag: String,
    pub artifact_name: String,
    pub artifact_sha256: String,
    pub artifact_bytes: u64,
    pub pubkey_fingerprint: String,
    pub signature_hex: String,
}

/// Summary returned when generating a new ML-DSA-87 release signing keypair.
#[derive(Debug, Clone)]
pub struct GeneratedReleaseKeypair {
    pub secret_path: std::path::PathBuf,
    pub public_path: std::path::PathBuf,
    pub fingerprint: String,
}

/// Compute the canonical 32-byte SHA3-512 fingerprint of an ML-DSA-87 release public key.
pub fn release_pubkey_fingerprint(pubkey_bytes: &[u8]) -> [u8; 32] {
    let mut h = DomainHasher::new(DomainTag::ReleaseArtifact);
    h.update_part(b"pubkey-fingerprint");
    h.update_part(pubkey_bytes);
    h.finalize_32()
}

/// Compute the domain-separated 64-byte signing digest for `(tag, artifact_sha256, artifact_bytes)`.
pub fn release_signing_digest(tag: &str, artifact_sha256: &[u8; 32], artifact_bytes: u64) -> [u8; 64] {
    let mut h = DomainHasher::new(DomainTag::ReleaseArtifact);
    h.update_part(tag.as_bytes());
    h.update_part(artifact_sha256);
    h.update_u64(artifact_bytes);
    h.finalize_64()
}

/// Reject degenerate all-zero `t1` ML-DSA public keys (`pk[32..] == 0`).
fn validate_mldsa87_pubkey_bytes(pubkey_bytes: &[u8]) -> Result<()> {
    if pubkey_bytes.len() != ML_DSA_87_PK_LEN {
        return Err(anyhow!(
            "Invalid ML-DSA-87 public key length: expected {} bytes, got {}",
            ML_DSA_87_PK_LEN,
            pubkey_bytes.len()
        ));
    }
    if pubkey_bytes[32..].iter().all(|&b| b == 0) {
        return Err(anyhow!("Refusing degenerate all-zero ML-DSA-87 public key"));
    }
    Ok(())
}

/// Generate a fresh offline NIST FIPS 204 ML-DSA-87 release-signing keypair in `out_dir`.
///
/// Refuses to overwrite existing key files so an operator cannot accidentally clobber
/// an active release-signing key.
pub fn generate_release_keypair(out_dir: &Path) -> Result<GeneratedReleaseKeypair> {
    std::fs::create_dir_all(out_dir)
        .with_context(|| format!("Failed to create output directory {}", out_dir.display()))?;

    let secret_path = out_dir.join("release_mldsa87.key");
    let public_path = out_dir.join("release_mldsa87.pub");
    if secret_path.exists() || public_path.exists() {
        return Err(anyhow!(
            "Refusing to overwrite existing key files in {} (move or choose a fresh directory)",
            out_dir.display()
        ));
    }

    let mut seed = Zeroizing::new([0u8; 32]);
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut *seed);
    let sk = MLDSAPrivateKey::from_seed(&seed, MLDSASecurityLevel::Level5);
    let pk_bytes = sk.public_key().bytes;
    validate_mldsa87_pubkey_bytes(&pk_bytes)?;
    let fingerprint = hex::encode(release_pubkey_fingerprint(&pk_bytes));

    let secret_text = Zeroizing::new(format!("{}{}\n", SECRET_KEY_PREFIX, hex::encode(&*seed)));
    let public_text = format!("{}{}\n", PUBLIC_KEY_PREFIX, hex::encode(&pk_bytes));

    write_private_file(&secret_path, secret_text.as_bytes())?;
    std::fs::write(&public_path, public_text.as_bytes())
        .with_context(|| format!("Failed to write public key {}", public_path.display()))?;

    Ok(GeneratedReleaseKeypair {
        secret_path,
        public_path,
        fingerprint,
    })
}

/// Load an ML-DSA-87 release signing secret key from a `release_mldsa87.key` file.
pub fn load_release_secret_key(path: &Path) -> Result<MLDSAPrivateKey> {
    let raw = Zeroizing::new(
        std::fs::read_to_string(path)
            .with_context(|| format!("Failed to read release secret key {}", path.display()))?,
    );
    let trimmed = raw.trim();
    let hex_part = trimmed
        .strip_prefix(SECRET_KEY_PREFIX)
        .ok_or_else(|| anyhow!("Release secret key missing expected '{}' prefix", SECRET_KEY_PREFIX))?;
    let decoded = Zeroizing::new(
        hex::decode(hex_part).context("Release secret key contains invalid hex")?,
    );
    if decoded.len() != 32 {
        return Err(anyhow!(
            "Release secret key seed must be 32 bytes, got {}",
            decoded.len()
        ));
    }
    let mut seed = Zeroizing::new([0u8; 32]);
    seed.copy_from_slice(&decoded);
    Ok(MLDSAPrivateKey::from_seed(&seed, MLDSASecurityLevel::Level5))
}

/// Load an ML-DSA-87 release verification public key from a `release_mldsa87.pub` file.
pub fn load_release_public_key(path: &Path) -> Result<MLDSAPublicKey> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("Failed to read release public key {}", path.display()))?;
    let trimmed = raw.trim();
    let hex_part = trimmed
        .strip_prefix(PUBLIC_KEY_PREFIX)
        .ok_or_else(|| anyhow!("Release public key missing expected '{}' prefix", PUBLIC_KEY_PREFIX))?;
    let decoded = hex::decode(hex_part).context("Release public key contains invalid hex")?;
    validate_mldsa87_pubkey_bytes(&decoded)?;
    Ok(MLDSAPublicKey {
        bytes: decoded,
        security_level: MLDSASecurityLevel::Level5,
    })
}

/// Sign `artifact_path` for `tag` using NIST FIPS 204 ML-DSA-87 and return the signature envelope.
pub fn sign_release_artifact(
    secret_key_path: &Path,
    artifact_path: &Path,
    tag: &str,
) -> Result<ReleaseSignature> {
    if tag.trim().is_empty() {
        return Err(anyhow!("Release --tag must not be empty"));
    }
    let sk = load_release_secret_key(secret_key_path)?;
    let artifact_bytes = std::fs::read(artifact_path)
        .with_context(|| format!("Failed to read artifact {}", artifact_path.display()))?;
    let artifact_len = artifact_bytes.len() as u64;
    let mut sha256_arr = [0u8; 32];
    sha256_arr.copy_from_slice(&Sha256::digest(&artifact_bytes));

    let digest = release_signing_digest(tag, &sha256_arr, artifact_len);
    let sig = sk
        .sign(&digest)
        .map_err(|e| anyhow!("ML-DSA-87 signing failed: {}", e))?;

    let pk_bytes = sk.public_key().bytes;
    validate_mldsa87_pubkey_bytes(&pk_bytes)?;

    let artifact_name = artifact_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("artifact")
        .to_string();

    Ok(ReleaseSignature {
        format: SIGNATURE_FORMAT.to_string(),
        algorithm: SIGNATURE_ALGORITHM.to_string(),
        tag: tag.to_string(),
        artifact_name,
        artifact_sha256: hex::encode(sha256_arr),
        artifact_bytes: artifact_len,
        pubkey_fingerprint: hex::encode(release_pubkey_fingerprint(&pk_bytes)),
        signature_hex: hex::encode(&sig.bytes),
    })
}

/// Verify a detached NIST FIPS 204 ML-DSA-87 signature envelope against `artifact_path` and `tag`.
pub fn verify_release_artifact(
    pubkey_path: &Path,
    artifact_path: &Path,
    sig_path: &Path,
    expected_tag: &str,
) -> Result<ReleaseSignature> {
    if expected_tag.trim().is_empty() {
        return Err(anyhow!("Release --tag must not be empty"));
    }
    let pk = load_release_public_key(pubkey_path)?;
    let sig_json = std::fs::read_to_string(sig_path)
        .with_context(|| format!("Failed to read signature file {}", sig_path.display()))?;
    let envelope: ReleaseSignature = serde_json::from_str(&sig_json)
        .with_context(|| format!("Invalid release signature JSON in {}", sig_path.display()))?;

    if envelope.format != SIGNATURE_FORMAT {
        return Err(anyhow!(
            "Unsupported signature format '{}' (expected '{}')",
            envelope.format,
            SIGNATURE_FORMAT
        ));
    }
    if envelope.algorithm != SIGNATURE_ALGORITHM {
        return Err(anyhow!(
            "Unsupported signature algorithm '{}' (expected '{}')",
            envelope.algorithm,
            SIGNATURE_ALGORITHM
        ));
    }
    if envelope.tag != expected_tag {
        return Err(anyhow!(
            "Release tag mismatch: signature is for '{}', expected '{}'",
            envelope.tag,
            expected_tag
        ));
    }

    let expected_fp = hex::encode(release_pubkey_fingerprint(&pk.bytes));
    if envelope.pubkey_fingerprint != expected_fp {
        return Err(anyhow!(
            "Public key fingerprint mismatch: signature claims {}, supplied key is {}",
            envelope.pubkey_fingerprint,
            expected_fp
        ));
    }

    let artifact_bytes = std::fs::read(artifact_path)
        .with_context(|| format!("Failed to read artifact {}", artifact_path.display()))?;
    let artifact_len = artifact_bytes.len() as u64;
    if artifact_len != envelope.artifact_bytes {
        return Err(anyhow!(
            "Artifact byte length mismatch: file is {} bytes, signature commits to {} bytes",
            artifact_len,
            envelope.artifact_bytes
        ));
    }

    let mut sha256_arr = [0u8; 32];
    sha256_arr.copy_from_slice(&Sha256::digest(&artifact_bytes));
    let actual_sha256_hex = hex::encode(sha256_arr);
    if actual_sha256_hex != envelope.artifact_sha256 {
        return Err(anyhow!(
            "Artifact SHA-256 mismatch: file is {}, signature commits to {}",
            actual_sha256_hex,
            envelope.artifact_sha256
        ));
    }

    let sig_bytes = hex::decode(&envelope.signature_hex)
        .context("Signature envelope contains invalid hex in signature_hex")?;
    let digest = release_signing_digest(expected_tag, &sha256_arr, artifact_len);
    let mldsa_sig = supernova_core::crypto::quantum::MLDSASignature { bytes: sig_bytes };

    let valid = pk
        .verify(&digest, &mldsa_sig)
        .map_err(|e| anyhow!("ML-DSA-87 verification error: {}", e))?;
    if !valid {
        return Err(anyhow!("ML-DSA-87 signature verification FAILED"));
    }

    Ok(envelope)
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .with_context(|| format!("Failed to create private key file {}", path.display()))?;
        f.write_all(bytes)?;
        f.sync_all()?;
        let mut perms = std::fs::metadata(path)?.permissions();
        perms.set_mode(0o600);
        std::fs::set_permissions(path, perms)?;
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, bytes)
            .with_context(|| format!("Failed to write private key file {}", path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn mldsa87_release_sign_and_verify_roundtrip() {
        let dir = TempDir::new().unwrap();
        let keys = generate_release_keypair(dir.path()).unwrap();
        let sums = dir.path().join("SHA256SUMS");
        std::fs::write(&sums, b"deadbeef  supernova-v1.0.0-x86_64-unknown-linux-gnu.tar.gz\n")
            .unwrap();

        let env = sign_release_artifact(&keys.secret_path, &sums, "v1.0.0").unwrap();
        let sig_path = dir.path().join("SHA256SUMS.mldsa87.sig");
        std::fs::write(&sig_path, serde_json::to_string_pretty(&env).unwrap()).unwrap();

        let verified = verify_release_artifact(&keys.public_path, &sums, &sig_path, "v1.0.0")
            .unwrap();
        assert_eq!(verified.algorithm, SIGNATURE_ALGORITHM);
        assert_eq!(verified.pubkey_fingerprint, keys.fingerprint);

        // Wrong tag must fail (prevents cross-release replay).
        assert!(verify_release_artifact(&keys.public_path, &sums, &sig_path, "v1.0.1").is_err());

        // Tampered artifact must fail.
        std::fs::write(&sums, b"00000000  supernova-v1.0.0-x86_64-unknown-linux-gnu.tar.gz\n")
            .unwrap();
        assert!(verify_release_artifact(&keys.public_path, &sums, &sig_path, "v1.0.0").is_err());
    }

    #[test]
    fn mldsa87_release_verify_rejects_wrong_pubkey_and_forged_sig() {
        let dir_a = TempDir::new().unwrap();
        let dir_b = TempDir::new().unwrap();
        let keys_a = generate_release_keypair(dir_a.path()).unwrap();
        let keys_b = generate_release_keypair(dir_b.path()).unwrap();

        let sums = dir_a.path().join("SHA256SUMS");
        std::fs::write(&sums, b"cafe  supernova.tar.gz\n").unwrap();

        let mut env = sign_release_artifact(&keys_a.secret_path, &sums, "v1.0.0-RC13").unwrap();
        let sig_path = dir_a.path().join("SHA256SUMS.mldsa87.sig");
        std::fs::write(&sig_path, serde_json::to_string_pretty(&env).unwrap()).unwrap();

        // Wrong public key fails.
        assert!(
            verify_release_artifact(&keys_b.public_path, &sums, &sig_path, "v1.0.0-RC13").is_err()
        );

        // Mutated signature bytes fail even when metadata matches.
        let mut sig_raw = hex::decode(&env.signature_hex).unwrap();
        sig_raw[0] ^= 0xff;
        env.signature_hex = hex::encode(sig_raw);
        std::fs::write(&sig_path, serde_json::to_string_pretty(&env).unwrap()).unwrap();
        assert!(
            verify_release_artifact(&keys_a.public_path, &sums, &sig_path, "v1.0.0-RC13").is_err()
        );
    }

    #[cfg(unix)]
    #[test]
    fn mldsa87_release_secret_key_is_0600_and_never_overwritten() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new().unwrap();
        let keys = generate_release_keypair(dir.path()).unwrap();
        let mode = std::fs::metadata(&keys.secret_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        // Second call in same directory must refuse to clobber existing keys.
        assert!(generate_release_keypair(dir.path()).is_err());
    }
}
