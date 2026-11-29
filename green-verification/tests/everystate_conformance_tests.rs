//! Live Rust-to-TLA+ trace conformance test using `everystate conform`.
//!
//! Drives the real `OracleRegistry` state machine, records each step as a JSONL
//! observation matching `specs/GreenOracleRegistry.tla`, and verifies the recorded
//! run against the formal specification via `everystate conform` when available.

use green_verification::error::GreenError;
use green_verification::oracle::{OracleRegistry, OracleStake};
use green_verification::types::OracleId;
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
use supernova_core::crypto::{MLDSAPrivateKey, MLDSASecurityLevel};

#[test]
fn oracle_registry_runtime_trace_conforms_to_tla_spec() {
    let mut rng = rand::rngs::OsRng;
    let sk = MLDSAPrivateKey::generate(&mut rng, MLDSASecurityLevel::Level3)
        .expect("keygen should succeed");
    let id = OracleId([7u8; 32]);

    // Use bounds matching specs/GreenOracleRegistry.cfg (MinBond = 10, SlashUnit = 4)
    let mut reg = OracleRegistry::new(10);
    let mut lines: Vec<String> = Vec::new();

    // Initial state
    lines.push(
        r#"{"state":{"registered":false,"bond":0,"slashed":0,"unbondingAt":0,"height":1,"badEpochAccepted":false}}"#
            .to_string(),
    );

    // 1. BondOracle
    reg.bond(OracleStake {
        oracle_id: id,
        ml_dsa_pubkey: sk.public_key(),
        did: None,
        bond: 10,
        bonded_at: 1,
        unbonding_at: None,
        slashed: 0,
    })
    .expect("initial bond succeeds");
    let s = &reg.by_id[&id];
    lines.push(format!(
        r#"{{"action":"BondOracle","state":{{"registered":true,"bond":{},"slashed":{},"unbondingAt":0}}}}"#,
        s.bond, s.slashed
    ));

    // 2. SlashOracle
    let deducted = reg.slash(&id, 4).expect("slash succeeds");
    assert_eq!(deducted, 4);
    let s = &reg.by_id[&id];
    lines.push(format!(
        r#"{{"action":"SlashOracle","state":{{"bond":{},"slashed":{}}}}}"#,
        s.bond, s.slashed
    ));

    // Attempt illegal re-bond (must be rejected; state unchanged)
    let err = reg
        .bond(OracleStake {
            oracle_id: id,
            ml_dsa_pubkey: sk.public_key(),
            did: None,
            bond: 10,
            bonded_at: 2,
            unbonding_at: None,
            slashed: 0,
        })
        .unwrap_err();
    assert_eq!(err, GreenError::AlreadyBonded);

    // 3. AdvanceHeight & BeginUnbond
    lines.push(r#"{"action":"AdvanceHeight","state":{"height":2}}"#.to_string());
    reg.begin_unbond(&id, 2).expect("first unbond succeeds");
    let s = &reg.by_id[&id];
    lines.push(format!(
        r#"{{"action":"BeginUnbond","state":{{"unbondingAt":{},"firstUnbondAt":{}}}}}"#,
        s.unbonding_at.unwrap_or(0),
        s.unbonding_at.unwrap_or(0)
    ));

    // Attempt illegal second unbond (must be rejected; unbonding_at preserved)
    assert_eq!(reg.begin_unbond(&id, 1), Err(GreenError::AlreadyUnbonding));
    assert_eq!(reg.by_id[&id].unbonding_at, Some(2));

    // Verify trace against specs/GreenOracleRegistry.tla using everystate conform
    let spec_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("specs")
        .join("GreenOracleRegistry.tla");

    let trace_path = std::env::temp_dir().join("supernova_green_oracle_conformance.jsonl");
    {
        let mut f = std::fs::File::create(&trace_path).expect("create trace file");
        for line in &lines {
            writeln!(f, "{line}").expect("write trace line");
        }
    }

    if let Ok(output) = Command::new("everystate")
        .arg("conform")
        .arg("-trace")
        .arg(&trace_path)
        .arg(&spec_path)
        .output()
    {
        let _ = std::fs::remove_file(&trace_path);
        assert!(
            output.status.success(),
            "everystate conform failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    } else {
        let _ = std::fs::remove_file(&trace_path);
    }
}
