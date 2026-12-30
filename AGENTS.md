# AGENTS.md — Supernova Engineering & Formal Verification Guide

This guide gives coding agents and developers the exact invariants, state-machine registry, verification commands, and safety conventions required when working in `supernova`.

---

## 1. Formal Verification & State Machines (`everystate`)

Supernova maintains a machine-readable registry of **all 87 implicit and partially-explicit state machines** across the workspace in [`specs/registry.json`](specs/registry.json), backed by executable TLA+ specifications in [`specs/`](specs/) checked with [`everystate`](https://github.com/mattzcarey/everystate) (zero-Java, Rust-native TLA+ model checker).

### Required Workflow When Modifying Any State Machine

1. **Look up the state machine** in [`specs/registry.json`](specs/registry.json) before editing any lifecycle, locking, retry, timeout, or status-transition code.
2. **Run all formal specs, broken-mutation proofs, and trace conformance checks**:
   ```bash
   ./scripts/verify-specs.sh          # human-readable
   ./scripts/verify-specs.sh --json   # structured JSON for agents & CI
   ```
3. **Check a single spec directly** (with structured counterexample output):
   ```bash
   everystate -json specs/<SpecName>.tla
   everystate -json -config specs/<SpecName>Broken.cfg specs/<SpecName>.tla
   ```
4. **Check traces against the TLA+ model** (`everystate conform`):
   ```bash
   everystate conform -json -trace specs/traces/<SpecName>.<scenario>.jsonl specs/<SpecName>.tla
   ```
   A trace says something about the code only if a Rust test compares it with what the code does.
   That is so for `MostWorkReorg` (2 traces), `RecoveryVault`, `AtomicSwapHTLC` (`v4` SHA-256 HTLC),
   and `WalletReservationJournal`. The other traces were written by hand and only show that the
   model allows the usual order of steps.
5. **Follow the formal-verification skill** in [`specs/FORMAL_VERIFICATION_SKILL.md`](specs/FORMAL_VERIFICATION_SKILL.md) (mirror into `.claude/skills/formal-verification/SKILL.md` for local Claude/agent sessions) whenever hardening another cataloged state machine from `specs/registry.json`:
   - Pick the user-harming promise first.
   - Model indivisible steps and failure modes in `specs/<Name>.tla`, commenting exact Rust files & functions on every action.
   - Always include a `*Broken.cfg` reproducing the pre-fix defect (must fail with exit `12` or `13`) alongside the verified `.cfg` (must pass with exit `0`).
   - Never weaken an invariant or model to get a pass.
   - Update `specs/registry.json` and `scripts/verify-specs.sh` when adding a new spec.

---

## 2. Formally Verified Specs Currently Active

Not every spec is about code that a running node uses. The header of each spec says so, and so does
`used_by_nodes` in [`specs/registry.json`](specs/registry.json). Library code only: `OracleSlashing`,
`KeyRotation`, `MinerLifecycle`, `ConsensusForkChoice`, and parts of
`GreenOracleRegistry`, `NodeShutdownAndMEV`, `NodeLifecyclePeerIdentity` and `NodeStorageIntegrity`.

| Spec | Rust Modules Covered | Key Promises Checked |
|---|---|---|
| [`specs/OracleSlashing.tla`](specs/OracleSlashing.tla) | `supernova-core/src/environmental/oracle_registry.rs` | `SlashedAtMostOnce`, `NeverSlashedBeforeGrace`, `OverturnedNeverSlashes`, `StakeAccountingConsistent` |
| [`specs/KeyRotation.tla`](specs/KeyRotation.tla) | `supernova-core/src/crypto/key_rotation.rs` | `OldKeyEntersGraceOnRotate`, `RevokedNeverVerifies`, `NoActiveInHistory`, `ActiveHasNoGraceWindow` |
| [`specs/LightningChannel.tla`](specs/LightningChannel.tla) | `supernova-core/src/lightning/{channel,atomic_operations,payment,invoice}.rs` | `FundsConserved`, `NoSplitBrain`, `HtlcOpsOnlyWhenActive`, `ClosingNegotiationHasNoPendingHtlcs` |
| [`specs/AtomicSwapHTLC.tla`](specs/AtomicSwapHTLC.tla) | `supernova-core/src/types/witness_program.rs` (`v4` SHA-256 HTLC consensus), `supernova-core/src/atomic_swap/{htlc,monitor}.rs` | `MutualExclusionOutcome`, `HtlcSyncedWithSwap`, `ExpiredIsRefundable`, `RefundNeverBeforeDelay`, `ClaimRequiresValidPreimage` |
| [`specs/WalletKeystoreUtxo.tla`](specs/WalletKeystoreUtxo.tla) | `wallet/src/quantum_wallet/{keystore,utxo_index}.rs` | `NoAuthBypassReinit`, `UnlockedImpliesInit`, `NoDuplicateBalance`, `DisjointUtxoStates`, `SpentIsTerminal` |
| [`specs/MinerLifecycle.tla`](specs/MinerLifecycle.tla) | `miner/src/mining/{worker,coordinator}.rs` | `SingleActiveSession`, `NoStaleStopOnMining`, `StoppingEventuallyExits` (liveness) |
| [`specs/GreenOracleRegistry.tla`](specs/GreenOracleRegistry.tla) | `green-verification/src/{oracle,attestation}.rs` | `SlashHistoryMonotonic`, `UnbondingImmutable`, `EpochBoundAttestation` |
| [`specs/NodeShutdownAndMEV.tla`](specs/NodeShutdownAndMEV.tla) | `node/src/shutdown.rs`, `node/src/mempool/mev_protection.rs` | `ShutdownPhaseMonotonic`, `EarlyRevealPreservesCommitment` |
| [`specs/NodeLifecyclePeerIdentity.tla`](specs/NodeLifecyclePeerIdentity.tla) | `node/src/metrics/collector.rs`, `node/src/network/{peer,identity_verification}.rs` | `NoMetricsStopDeadlock`, `BanStateConsistent`, `FailedChallengeConsumed`, `NoLockOrderInversion`, `CollectorStoppingExits` |
| [`specs/NodeStorageIntegrity.tla`](specs/NodeStorageIntegrity.tla) | `node/src/storage/{utxo_cache,persistence,atomic_utxo_set}.rs` | `NoLostDirtyOnSaveError`, `GenesisImmutable`, `WalSurvivesLoad` |
| [`specs/MostWorkReorg.tla`](specs/MostWorkReorg.tla) | `node/src/storage/persistence.rs` (the fork choice of running nodes) | `MostWorkWins`, `NeverSettlesOnLessWork`, `NoInvalidBlockActive`, `OneBranchActive` |
| [`specs/ConsensusForkChoice.tla`](specs/ConsensusForkChoice.tla) | `supernova-core/src/consensus/{secure_fork_resolution,difficulty,timestamp_validation}.rs` (not the rule of running nodes) | `HeaviestWorkWins`, `NoUnboundedReorg`, `DifficultyWithinBounds`, `TimestampsMonotonicMTP` |
| [`specs/MonetarySupplyConservation.tla`](specs/MonetarySupplyConservation.tla) | `supernova-core/src/types/{units,transaction}.rs`, `supernova-core/src/governance/treasury.rs`, `node/src/mining/coinbase.rs`, `node/src/storage/persistence.rs` | `HardCapNeverExceeded`, `ZeroNonMinerIssuance`, `CoinbaseMaturityEnforced`, `NoUtxoDoubleSpend`, `ValueConservedInSpends` |
| [`specs/RecoveryVault.tla`](specs/RecoveryVault.tla) | `supernova-core/src/types/witness_program.rs` (consensus rule for `v3` vaults; the delay counts from the deposit) | `HotNeverSpendsBeforeDelay`, `MutualExclusionTerminal`, `RecoveryKeyImmutable`, `TerminalImpliesRecorded` |
| [`specs/WalletReservationJournal.tla`](specs/WalletReservationJournal.tla) | `wallet/src/quantum_wallet/reservation_journal.rs`, `node/src/wallet_manager.rs` | `NoDoubleReservation`, `BroadcastRequiresPersistedUncertain`, `ConfirmedSpentIsTerminal`, `UncertainSurvivesCrash` |

---

## 3. Repository Conventions & Non-Negotiables

- **Panic-free production Rust (`ADR-0009`):** `supernova-core` and `node` deny `clippy::unwrap_used`, `expect_used`, `panic`, `unreachable`, `todo`, `unimplemented` outside `#[cfg(test)]`. Never add `#[allow(...)]`; propagate `Result` or recover lock poison safely.
- **No breaking public API changes:** Prefer additive state enums/helpers (`can_transition_to`, `state()`), `#[serde(default)]` fields, and `Result` transition guards that keep existing callers compiling.
- **`supernova-core` integration tests:** `supernova-core/Cargo.toml` sets `autotests = false`; new integration test files must be registered explicitly in `Cargo.toml`.
- **Architecture decisions:** Workspace-wide conventions live in [`docs/adr/`](docs/adr/) (see [`ADR-0010`](docs/adr/0010-explicit-state-machines-and-formal-verification.md)).
