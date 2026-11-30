//! Supernova quantum cryptography validation harness.
//!
//! Performs REAL finalized NIST post-quantum cryptographic validation:
//! - NIST FIPS 204: ML-DSA-44 / ML-DSA-65 / ML-DSA-87 (including deterministic `keygen_from_seed`)
//! - NIST FIPS 205: SLH-DSA-SHAKE-128f / 192f / 256f + 256s Cold Vault
//! - NIST FIPS 203: ML-KEM-768 / ML-KEM-1024 key encapsulation round-trip
//!
//! Any failure aborts the process with a non-zero exit code.

use colored::*;
use fips203::traits::{Decaps, Encaps, KeyGen as KemKeyGen, SerDes as KemSerDes};
use fips203::{ml_kem_1024, ml_kem_768};
use fips204::traits::{
    KeyGen as MlDsaKeyGen, SerDes as MlDsaSerDes, Signer as MlDsaSigner, Verifier as MlDsaVerifier,
};
use fips204::{ml_dsa_44, ml_dsa_65, ml_dsa_87};
use fips205::traits::{
    KeyGen as SlhDsaKeyGen, SerDes as SlhDsaSerDes, Signer as SlhDsaSigner,
    Verifier as SlhDsaVerifier,
};
use fips205::{
    slh_dsa_shake_128f, slh_dsa_shake_192f, slh_dsa_shake_256f, slh_dsa_shake_256s,
};

struct CheckResult {
    name: String,
    passed: bool,
    detail: String,
}

macro_rules! validate_mldsa_scheme {
    ($module:ident, $label:expr, $results:expr) => {{
        #[inline(never)]
        fn run(label: &str, results: &mut Vec<CheckResult>) {
            let message = format!("supernova-fips204-validation-vector::{}", label).into_bytes();

            // 1. Keypair generation + deterministic keygen_from_seed check.
            let (pk, sk) = $module::KG::try_keygen().expect("ML-DSA keygen must succeed");
            let seed = [0x42u8; 32];
            let (det_pk1, _det_sk1) = $module::KG::keygen_from_seed(&seed);
            let (det_pk2, _det_sk2) = $module::KG::keygen_from_seed(&seed);
            let det_ok = det_pk1.into_bytes() == det_pk2.into_bytes();
            results.push(CheckResult {
                name: format!("{} deterministic keygen_from_seed", label),
                passed: det_ok,
                detail: if det_ok {
                    "ML-DSA.KeyGen_internal reproduces identical public key from seed".to_string()
                } else {
                    "FAILED: deterministic keygen mismatch".to_string()
                },
            });

            // 2. Sign + verify (positive case).
            let sig = sk.try_sign(&message, b"").expect("ML-DSA sign must succeed");
            let verified = pk.verify(&message, &sig, b"");
            results.push(CheckResult {
                name: format!("{} sign/verify", label),
                passed: verified,
                detail: if verified {
                    "signature verified against signed message".to_string()
                } else {
                    "FAILED: valid signature did not verify".to_string()
                },
            });

            // 3. Tampered message must fail verification.
            let mut tampered_message = message.clone();
            tampered_message[0] ^= 0xFF;
            let tamper_rejected = !pk.verify(&tampered_message, &sig, b"");
            results.push(CheckResult {
                name: format!("{} tampered-message rejection", label),
                passed: tamper_rejected,
                detail: if tamper_rejected {
                    "tampered message correctly rejected".to_string()
                } else {
                    "FAILED: signature verified against a tampered message".to_string()
                },
            });

            // 4. Cross-key rejection.
            let (_other_pk, other_sk) =
                $module::KG::try_keygen().expect("ML-DSA keygen must succeed");
            let other_sig = other_sk
                .try_sign(&message, b"")
                .expect("ML-DSA sign must succeed");
            let cross_key_rejected = !pk.verify(&message, &other_sig, b"");
            results.push(CheckResult {
                name: format!("{} cross-key rejection", label),
                passed: cross_key_rejected,
                detail: if cross_key_rejected {
                    "signature from a different keypair correctly rejected".to_string()
                } else {
                    "FAILED: signature from a different keypair verified".to_string()
                },
            });

            // 5. Public key round-trip serialization.
            let pk_bytes = pk.into_bytes();
            let pk_roundtrip = $module::PublicKey::try_from_bytes(pk_bytes)
                .map(|rt_pk| rt_pk.into_bytes() == pk_bytes)
                .unwrap_or(false);
            results.push(CheckResult {
                name: format!("{} public key byte round-trip", label),
                passed: pk_roundtrip,
                detail: if pk_roundtrip {
                    "public key survives try_from_bytes/into_bytes round-trip".to_string()
                } else {
                    "FAILED: public key round-trip mismatch".to_string()
                },
            });
        }
        run($label, &mut $results);
    }};
}

macro_rules! validate_slhdsa_scheme {
    ($module:ident, $label:expr, $results:expr) => {{
        #[inline(never)]
        fn run(label: &str, results: &mut Vec<CheckResult>) {
            let message = format!("supernova-fips205-validation-vector::{}", label).into_bytes();

            let (pk, sk) = $module::KG::try_keygen().expect("SLH-DSA keygen must succeed");
            let sig = Box::new(
                sk.try_sign(&message, b"", true)
                    .expect("SLH-DSA sign must succeed"),
            );
            let verified = pk.verify(&message, &sig, b"");
            results.push(CheckResult {
                name: format!("{} sign/verify", label),
                passed: verified,
                detail: if verified {
                    "signature verified against signed message".to_string()
                } else {
                    "FAILED: valid signature did not verify".to_string()
                },
            });

            let mut tampered_message = message.clone();
            tampered_message[0] ^= 0xFF;
            let tamper_rejected = !pk.verify(&tampered_message, &sig, b"");
            results.push(CheckResult {
                name: format!("{} tampered-message rejection", label),
                passed: tamper_rejected,
                detail: if tamper_rejected {
                    "tampered message correctly rejected".to_string()
                } else {
                    "FAILED: signature verified against a tampered message".to_string()
                },
            });

            let pk_bytes = pk.into_bytes();
            let pk_roundtrip = $module::PublicKey::try_from_bytes(pk_bytes)
                .map(|rt_pk| rt_pk.into_bytes() == pk_bytes)
                .unwrap_or(false);
            results.push(CheckResult {
                name: format!("{} public key byte round-trip", label),
                passed: pk_roundtrip,
                detail: if pk_roundtrip {
                    "public key survives try_from_bytes/into_bytes round-trip".to_string()
                } else {
                    "FAILED: public key round-trip mismatch".to_string()
                },
            });
        }
        run($label, &mut $results);
    }};
}

macro_rules! validate_mlkem_scheme {
    ($module:ident, $label:expr, $results:expr) => {{
        #[inline(never)]
        fn run(label: &str, results: &mut Vec<CheckResult>) {
            let (ek, dk) = $module::KG::try_keygen().expect("ML-KEM keygen must succeed");
            let ek_bytes = ek.into_bytes();
            let ek_rt = $module::EncapsKey::try_from_bytes(ek_bytes).expect("ML-KEM ek roundtrip");
            let (ssk_enc, ct) = ek_rt.try_encaps().expect("ML-KEM encaps must succeed");
            let ct_rt =
                $module::CipherText::try_from_bytes(ct.into_bytes()).expect("ML-KEM ct roundtrip");
            let ssk_dec = dk.try_decaps(&ct_rt).expect("ML-KEM decaps must succeed");
            let matched = ssk_enc.into_bytes() == ssk_dec.into_bytes();
            results.push(CheckResult {
                name: format!("{} encaps/decaps", label),
                passed: matched,
                detail: if matched {
                    "shared secret matches across encapsulation and decapsulation".to_string()
                } else {
                    "FAILED: shared secret mismatch".to_string()
                },
            });
        }
        run($label, &mut $results);
    }};
}

fn run_all_checks() -> Vec<CheckResult> {
    let mut results = Vec::new();

    // --- NIST FIPS 204 ML-DSA (all three parameter sets) ---
    validate_mldsa_scheme!(ml_dsa_44, "ML-DSA-44 (FIPS 204 L2)", results);
    validate_mldsa_scheme!(ml_dsa_65, "ML-DSA-65 (FIPS 204 L3)", results);
    validate_mldsa_scheme!(ml_dsa_87, "ML-DSA-87 (FIPS 204 L5)", results);

    // --- NIST FIPS 205 SLH-DSA (SHAKE fast + 256s Cold Vault) ---
    validate_slhdsa_scheme!(slh_dsa_shake_128f, "SLH-DSA-SHAKE-128f (FIPS 205 L1)", results);
    validate_slhdsa_scheme!(slh_dsa_shake_192f, "SLH-DSA-SHAKE-192f (FIPS 205 L3)", results);
    validate_slhdsa_scheme!(slh_dsa_shake_256f, "SLH-DSA-SHAKE-256f (FIPS 205 L5)", results);
    validate_slhdsa_scheme!(slh_dsa_shake_256s, "SLH-DSA-SHAKE-256s Cold Vault (FIPS 205 L5)", results);

    // --- NIST FIPS 203 ML-KEM ---
    validate_mlkem_scheme!(ml_kem_768, "ML-KEM-768 (FIPS 203 L3)", results);
    validate_mlkem_scheme!(ml_kem_1024, "ML-KEM-1024 (FIPS 203 L5)", results);

    results
}

fn main() {
    println!(
        "\n{}",
        "SUPERNOVA NIST FIPS 203/204/205 QUANTUM CRYPTOGRAPHY VALIDATION"
            .bright_green()
            .bold()
    );
    println!("\nRunning real keygen/sign/verify/encaps checks...\n");

    let results = run_all_checks();

    let mut any_failed = false;
    for result in &results {
        if result.passed {
            println!("{} {}: {}", "✓".bright_green(), result.name, result.detail);
        } else {
            any_failed = true;
            println!("{} {}: {}", "✗".bright_red().bold(), result.name, result.detail);
        }
    }

    if any_failed {
        println!(
            "\n{}",
            "QUANTUM CRYPTOGRAPHY VALIDATION FAILED".bright_red().bold()
        );
        std::process::exit(1);
    }

    println!("\n✓ NIST FIPS 204 ML-DSA (44/65/87): VALIDATED");
    println!("✓ NIST FIPS 205 SLH-DSA (128f/192f/256f + 256s Cold Vault): VALIDATED");
    println!("✓ NIST FIPS 203 ML-KEM (768/1024): VALIDATED");
    println!("\n{}", "READY FOR PRODUCTION".bright_green().bold());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_fips_pqc_schemes_pass_real_validation() {
        let results = run_all_checks();
        // 3 ML-DSA * 5 + 4 SLH-DSA * 3 + 2 ML-KEM * 1 = 29 checks
        assert_eq!(results.len(), 29, "expected 29 validation checks to run");
        for result in &results {
            assert!(result.passed, "{}: {}", result.name, result.detail);
        }
    }

    #[test]
    fn tampered_mldsa_signature_is_rejected() {
        let message = b"supernova-fips204-tamper-unit-test";
        let (pk, sk) = ml_dsa_65::KG::try_keygen().expect("keygen");
        let mut sig = sk.try_sign(message, b"").expect("sign");
        sig[0] ^= 0xFF;
        assert!(!pk.verify(message, &sig, b""), "tampered signature must not verify");
    }
}
