//! Crash- and Reorg-Safe Wallet UTXO Reservation Journal.
//!
//! Prevents accidental double-spend attempts, stuck inputs, or silent balance
//! corruption across wallet/daemon crashes and chain reorganizations:
//!   1. `reserve()` atomically persists selected outpoints (`Reserved`) BEFORE signing.
//!   2. `mark_submitted_uncertain()` durably persists the exact txid (`SubmittedUncertain`)
//!      BEFORE RPC broadcast so a crash mid-broadcast never releases the inputs back to
//!      `Available`.
//!   3. `confirm_spent()` transitions outpoints to terminal `ConfirmedSpent`.
//!   4. `abandon()` records an `AbandonedTombstone` which remains locked until either
//!      confirmed on-chain or explicitly cleared after reorg safety confirmation.
//!
//! Formally verified in `specs/WalletReservationJournal.tla` (`everystate`).
//! All production paths are strictly panic-free (`ADR-0009`).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use supernova_core::crypto::domain_hash::{DomainHasher, DomainTag};
use thiserror::Error;

/// Canonical outpoint key (`txid_hex:vout`).
pub type OutpointKey = String;

/// Errors returned by [`ReservationJournal`] state transitions or disk persistence.
#[derive(Debug, Error)]
pub enum ReservationError {
    #[error("Outpoint {outpoint} is already locked in state {state:?}")]
    AlreadyLocked {
        outpoint: String,
        state: ReservationState,
    },
    #[error("Reservation {reservation_id} not found")]
    NotFound { reservation_id: String },
    #[error("Invalid transition for reservation {reservation_id}: {from:?} -> {to:?}")]
    InvalidTransition {
        reservation_id: String,
        from: ReservationState,
        to: ReservationState,
    },
    #[error("Cannot reserve empty outpoint set")]
    EmptyOutpoints,
    #[error("Journal checksum mismatch (possible disk corruption)")]
    CorruptedJournal,
    #[error("Journal I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Journal serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
}

/// Explicit lifecycle state of a UTXO reservation (modeled in `WalletReservationJournal.tla`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReservationState {
    /// Outpoints atomically locked on disk prior to signing.
    Reserved,
    /// Transaction persisted prior to RPC broadcast; survives wallet/daemon crash.
    SubmittedUncertain,
    /// Transaction confirmed on-chain (terminal).
    ConfirmedSpent,
    /// Explicitly abandoned after failed broadcast; held as tombstone until safe clearance.
    AbandonedTombstone,
}

impl ReservationState {
    /// Enforce explicit state-machine transitions.
    pub const fn can_transition_to(self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Reserved, Self::SubmittedUncertain)
                | (Self::Reserved, Self::AbandonedTombstone)
                | (Self::SubmittedUncertain, Self::ConfirmedSpent)
                | (Self::SubmittedUncertain, Self::AbandonedTombstone)
                | (Self::AbandonedTombstone, Self::ConfirmedSpent)
        )
    }
}

/// Durable record of a single spend attempt across one or more UTXO outpoints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReservationRecord {
    pub reservation_id: String,
    pub outpoints: Vec<OutpointKey>,
    pub txid: Option<String>,
    pub state: ReservationState,
    pub created_at_unix: u64,
    pub updated_at_unix: u64,
    pub confirmed_height: Option<u64>,
}

/// On-disk envelope with SHA3-512 domain-separated integrity checksum.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedJournalEnvelope {
    version: u32,
    records: BTreeMap<String, ReservationRecord>,
    checksum_hex: String,
}

impl PersistedJournalEnvelope {
    fn compute_checksum(
        version: u32,
        records: &BTreeMap<String, ReservationRecord>,
    ) -> Result<String, ReservationError> {
        let canonical = serde_json::to_vec(records)?;
        let mut h = DomainHasher::new(DomainTag::WalletReservation);
        h.update_u32(version).update_part(&canonical);
        Ok(hex::encode(h.finalize_32()))
    }
}

/// Durable, crash-safe wallet UTXO reservation journal backed by atomic temp-file + fsync + rename.
#[derive(Debug, Clone)]
pub struct ReservationJournal {
    path: Option<PathBuf>,
    records: BTreeMap<String, ReservationRecord>,
    outpoint_index: BTreeMap<OutpointKey, String>,
}

impl ReservationJournal {
    /// Create an in-memory journal (for tests or ephemeral wallets).
    pub fn in_memory() -> Self {
        Self {
            path: None,
            records: BTreeMap::new(),
            outpoint_index: BTreeMap::new(),
        }
    }

    /// Open or initialize a crash-safe on-disk journal at `path`.
    /// On restart, all `Reserved`, `SubmittedUncertain`, `ConfirmedSpent`, and
    /// `AbandonedTombstone` records are restored intact so no locked UTXO is ever reused.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, ReservationError> {
        let path_buf = path.as_ref().to_path_buf();
        if !path_buf.exists() {
            return Ok(Self {
                path: Some(path_buf),
                records: BTreeMap::new(),
                outpoint_index: BTreeMap::new(),
            });
        }

        let raw = fs::read(&path_buf)?;
        let envelope: PersistedJournalEnvelope = serde_json::from_slice(&raw)?;
        let expected =
            PersistedJournalEnvelope::compute_checksum(envelope.version, &envelope.records)?;
        if expected != envelope.checksum_hex {
            return Err(ReservationError::CorruptedJournal);
        }

        let mut outpoint_index = BTreeMap::new();
        for (res_id, rec) in &envelope.records {
            for op in &rec.outpoints {
                outpoint_index.insert(op.clone(), res_id.clone());
            }
        }

        Ok(Self {
            path: Some(path_buf),
            records: envelope.records,
            outpoint_index,
        })
    }

    /// Returns `true` if `outpoint` is locked in ANY non-available reservation state.
    pub fn is_outpoint_locked(&self, outpoint: &str) -> bool {
        self.outpoint_index.contains_key(outpoint)
    }

    /// All reservations, in no particular order.
    pub fn records(&self) -> impl Iterator<Item = &ReservationRecord> {
        self.records.values()
    }

    /// Look up the current reservation record for `reservation_id`.
    pub fn get(&self, reservation_id: &str) -> Option<&ReservationRecord> {
        self.records.get(reservation_id)
    }

    /// Step 1: Atomically reserve `outpoints` BEFORE signing.
    pub fn reserve(
        &mut self,
        reservation_id: impl Into<String>,
        outpoints: Vec<OutpointKey>,
        now_unix: u64,
    ) -> Result<&ReservationRecord, ReservationError> {
        if outpoints.is_empty() {
            return Err(ReservationError::EmptyOutpoints);
        }
        let reservation_id = reservation_id.into();

        // Check disjointness across all existing reservations AND duplicates within `outpoints`.
        let mut seen = std::collections::BTreeSet::new();
        for op in &outpoints {
            if !seen.insert(op.as_str()) {
                return Err(ReservationError::AlreadyLocked {
                    outpoint: op.clone(),
                    state: ReservationState::Reserved,
                });
            }
            if let Some(existing_id) = self.outpoint_index.get(op) {
                let state = self
                    .records
                    .get(existing_id)
                    .map(|r| r.state)
                    .unwrap_or(ReservationState::Reserved);
                return Err(ReservationError::AlreadyLocked {
                    outpoint: op.clone(),
                    state,
                });
            }
        }

        let record = ReservationRecord {
            reservation_id: reservation_id.clone(),
            outpoints: outpoints.clone(),
            txid: None,
            state: ReservationState::Reserved,
            created_at_unix: now_unix,
            updated_at_unix: now_unix,
            confirmed_height: None,
        };

        self.records.insert(reservation_id.clone(), record);
        for op in outpoints {
            self.outpoint_index.insert(op, reservation_id.clone());
        }
        self.persist()?;
        self.records
            .get(&reservation_id)
            .ok_or(ReservationError::NotFound { reservation_id })
    }

    /// Step 2: Persist `SubmittedUncertain` with the signed `txid` BEFORE RPC broadcast.
    pub fn mark_submitted_uncertain(
        &mut self,
        reservation_id: &str,
        txid: impl Into<String>,
        now_unix: u64,
    ) -> Result<&ReservationRecord, ReservationError> {
        let rec = self
            .records
            .get_mut(reservation_id)
            .ok_or_else(|| ReservationError::NotFound {
                reservation_id: reservation_id.to_string(),
            })?;

        if !rec
            .state
            .can_transition_to(ReservationState::SubmittedUncertain)
        {
            return Err(ReservationError::InvalidTransition {
                reservation_id: reservation_id.to_string(),
                from: rec.state,
                to: ReservationState::SubmittedUncertain,
            });
        }

        let before = rec.clone();
        rec.state = ReservationState::SubmittedUncertain;
        rec.txid = Some(txid.into());
        rec.updated_at_unix = now_unix;
        if let Err(e) = self.persist() {
            // The caller will not send it, so it must not look as if it had been sent.
            self.records.insert(reservation_id.to_string(), before);
            return Err(e);
        }
        self.records
            .get(reservation_id)
            .ok_or_else(|| ReservationError::NotFound {
                reservation_id: reservation_id.to_string(),
            })
    }

    /// Step 3a: Mark reservation terminally `ConfirmedSpent` at `height`.
    pub fn confirm_spent(
        &mut self,
        reservation_id: &str,
        height: u64,
        now_unix: u64,
    ) -> Result<&ReservationRecord, ReservationError> {
        let rec = self
            .records
            .get_mut(reservation_id)
            .ok_or_else(|| ReservationError::NotFound {
                reservation_id: reservation_id.to_string(),
            })?;

        if !rec.state.can_transition_to(ReservationState::ConfirmedSpent) {
            return Err(ReservationError::InvalidTransition {
                reservation_id: reservation_id.to_string(),
                from: rec.state,
                to: ReservationState::ConfirmedSpent,
            });
        }

        rec.state = ReservationState::ConfirmedSpent;
        rec.confirmed_height = Some(height);
        rec.updated_at_unix = now_unix;
        self.persist()?;
        self.records
            .get(reservation_id)
            .ok_or_else(|| ReservationError::NotFound {
                reservation_id: reservation_id.to_string(),
            })
    }

    /// Convenience helper for chain scanners: mark every `SubmittedUncertain` reservation
    /// referencing `outpoint` (`"<txid_hex>:<vout>"`) as terminally `ConfirmedSpent`.
    pub fn confirm_spent_by_outpoint(
        &mut self,
        outpoint: &str,
        height: u64,
        now_unix: u64,
    ) -> Result<usize, ReservationError> {
        let matching_ids: Vec<String> = self
            .records
            .iter()
            .filter(|(_, rec)| {
                rec.state == ReservationState::SubmittedUncertain
                    && rec.outpoints.iter().any(|op| op == outpoint)
            })
            .map(|(id, _)| id.clone())
            .collect();

        let mut confirmed = 0usize;
        for id in matching_ids {
            self.confirm_spent(&id, height, now_unix)?;
            confirmed += 1;
        }
        Ok(confirmed)
    }

    /// Step 3b: Mark a non-confirmed reservation as `AbandonedTombstone`.
    /// Outpoints remain locked as tombstones until verified unspent after reorg safety depth.
    pub fn abandon(
        &mut self,
        reservation_id: &str,
        now_unix: u64,
    ) -> Result<&ReservationRecord, ReservationError> {
        let rec = self
            .records
            .get_mut(reservation_id)
            .ok_or_else(|| ReservationError::NotFound {
                reservation_id: reservation_id.to_string(),
            })?;

        if !rec
            .state
            .can_transition_to(ReservationState::AbandonedTombstone)
        {
            return Err(ReservationError::InvalidTransition {
                reservation_id: reservation_id.to_string(),
                from: rec.state,
                to: ReservationState::AbandonedTombstone,
            });
        }

        rec.state = ReservationState::AbandonedTombstone;
        rec.updated_at_unix = now_unix;
        self.persist()?;
        self.records
            .get(reservation_id)
            .ok_or_else(|| ReservationError::NotFound {
                reservation_id: reservation_id.to_string(),
            })
    }

    /// Explicitly release an `AbandonedTombstone` ONLY after caller confirms the tx is not in
    /// the mempool or canonical chain past reorg safety depth. Never releases `ConfirmedSpent`.
    pub fn release_abandoned_tombstone(
        &mut self,
        reservation_id: &str,
    ) -> Result<(), ReservationError> {
        let rec = self
            .records
            .get(reservation_id)
            .ok_or_else(|| ReservationError::NotFound {
                reservation_id: reservation_id.to_string(),
            })?;

        if rec.state != ReservationState::AbandonedTombstone {
            return Err(ReservationError::InvalidTransition {
                reservation_id: reservation_id.to_string(),
                from: rec.state,
                to: ReservationState::AbandonedTombstone,
            });
        }

        let ops = rec.outpoints.clone();
        self.records.remove(reservation_id);
        for op in ops {
            self.outpoint_index.remove(&op);
        }
        self.persist()?;
        Ok(())
    }

    /// Atomic crash-safe write: write temp file -> `sync_all()` -> rename over target path.
    fn persist(&self) -> Result<(), ReservationError> {
        let Some(ref path) = self.path else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }

        let checksum_hex = PersistedJournalEnvelope::compute_checksum(1, &self.records)?;
        let envelope = PersistedJournalEnvelope {
            version: 1,
            records: self.records.clone(),
            checksum_hex,
        };
        let bytes = serde_json::to_vec_pretty(&envelope)?;

        let tmp_path = path.with_extension("journal.tmp");
        let mut f = File::create(&tmp_path)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp_path, path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uncertain_reservation_survives_crash_restart_and_blocks_double_spend() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let journal_path = tmp.path().join("reservations.json");

        {
            let mut j = ReservationJournal::open(&journal_path).expect("open");
            j.reserve("res-1", vec!["txA:0".to_string()], 100)
                .expect("reserve");
            assert!(j.is_outpoint_locked("txA:0"));
            // Second spend attempt on same outpoint must fail
            assert!(matches!(
                j.reserve("res-2", vec!["txA:0".to_string()], 101),
                Err(ReservationError::AlreadyLocked { .. })
            ));
            j.mark_submitted_uncertain("res-1", "signed-tx-1", 102)
                .expect("mark uncertain");
        }

        // Simulate crash + restart
        let mut recovered = ReservationJournal::open(&journal_path).expect("reopen");
        assert!(recovered.is_outpoint_locked("txA:0"));
        assert_eq!(
            recovered.get("res-1").map(|r| r.state),
            Some(ReservationState::SubmittedUncertain)
        );
        // Must still block reuse after restart
        assert!(recovered
            .reserve("res-3", vec!["txA:0".to_string()], 105)
            .is_err());

        // Confirm spent is terminal
        recovered
            .confirm_spent("res-1", 275, 110)
            .expect("confirm spent");
        assert!(recovered.abandon("res-1", 111).is_err());
        assert!(recovered.release_abandoned_tombstone("res-1").is_err());
    }

    #[test]
    fn confirm_spent_by_outpoint_settles_uncertain_reservation() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut journal = ReservationJournal::open(tmp.path().join("res.json")).expect("open");

        journal
            .reserve("res-op", vec!["aa".repeat(32) + ":0"], 100)
            .expect("reserve");
        journal
            .mark_submitted_uncertain("res-op", "tx999", 101)
            .expect("mark uncertain");

        let outpoint = "aa".repeat(32) + ":0";
        let settled = journal
            .confirm_spent_by_outpoint(&outpoint, 500, 102)
            .expect("confirm by outpoint");
        assert_eq!(settled, 1);
        assert_eq!(
            journal.get("res-op").map(|r| r.state),
            Some(ReservationState::ConfirmedSpent)
        );
        // ConfirmedSpent is terminal: outpoint remains permanently locked against re-spending
        assert!(journal.is_outpoint_locked(&outpoint));
        assert!(journal.abandon("res-op", 103).is_err());
        assert!(journal.reserve("res-dup", vec![outpoint], 104).is_err());
    }

    /// The caller does not send a payment that could not be recorded, so nothing else may send
    /// it later either.
    #[test]
    fn failed_write_does_not_mark_a_payment_as_submitted() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("res.json");
        let mut journal = ReservationJournal::open(&path).expect("open");
        journal
            .reserve("res", vec!["txA:0".to_string()], 100)
            .expect("reserve");
        // The temporary file cannot be created.
        fs::create_dir(path.with_extension("journal.tmp")).expect("mkdir");
        assert!(journal.mark_submitted_uncertain("res", "tx", 101).is_err());

        let on_disk = ReservationJournal::open(&path).expect("reopen");
        assert_eq!(on_disk.get("res").map(|r| r.state), Some(ReservationState::Reserved));
        assert_eq!(journal.get("res"), on_disk.get("res"));
    }
}
