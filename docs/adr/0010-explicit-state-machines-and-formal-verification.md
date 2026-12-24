# ADR-0010: Explicit State Machines & Formal Verification with `everystate`

- **Status:** Accepted
- **Date:** 2026-11-29
- **Scope:** Workspace-wide architecture / UX, DX, and AX invariant enforcement

---

## Context

A workspace-wide audit of Supernova uncovered **82 implicit or partially-explicit/unenforced state machines** across `supernova-core`, `node`, `wallet`, `miner`, `cli`, and `green-verification`. These fell into four failure modes:

1. **Boolean / `AtomicBool` / `Option` combinations encoding lifecycle states** — allowing impossible combinations and concurrency deadlocks (e.g., `MiningWorker` hanging forever when `pause_signal && stop_signal`, `Keystore::initialize()` overwriting `passphrase_hash` and unlocking a locked keystore, `SlashingProposal` double-slashing because `executed: bool` was never checked).
2. **Unenforced enums mutated ad-hoc** — enum types existed (`KeyState`, `HTLCState`, `SwapState`, `ChannelState`, `PaymentStatus`, `BackupStatus`, `TransactionStatus`, `ShutdownPhase`) without centralized transition guards, allowing illegal jumps (`Expired -> Paid`, `Verified -> Acknowledged`, `Claimed <-> Refunded`, `Active` left in `KeyRotation` history instead of `GracePeriod`, and dead-ends like `HTLCState::Expired` unable to transition to `Refunded`).
3. **Split-brain mirror state** — parallel copies of state drifting apart (`AtomicChannel.state` vs inner `Channel.state`, `EnhancedInvoice.state` vs inner `Invoice.settled`, `SwapSession.state` vs `SupernovaHTLC.state`, `UtxoIndex` pending/confirmed/spent maps).
4. **Stringly-typed or integer-coded states** — API/CLI/config strings and raw `u8`/`AtomicUsize` codes with silent wildcards.

Unit tests alone missed these bugs because they tested happy paths in a single step order rather than all reachable interleavings.

---

## Decision

Adopt a three-pillar **Formal State Machine Architecture** backed by [`everystate`](https://github.com/mattzcarey/everystate) (a zero-Java, Rust-native TLA+ model checker with trace conformance):

1. **Executable TLA+ Specifications in `specs/`**
   - Every safety-critical state machine has a bounded TLA+ specification (`specs/<Name>.tla`), a verified config (`specs/<Name>.cfg`, must exit `0`), and at least one broken-mutation config (`specs/<Name>Broken.cfg`, must exit `12` or `13`) proving the invariants catch real bugs rather than passing vacuously.
   - Each TLA+ action explicitly comments the Rust file and function it models.

2. **Non-Breaking Explicit Guards & Trace Conformance (`everystate conform`)**
   - Harden Rust state transitions in place without breaking existing public APIs or panic-free lints (`ADR-0009`), adding explicit state enums / `can_transition_to` helpers and rejecting illegal transitions with structured `Result` errors.
   - Exercise real Rust state machines in tests that emit JSONL traces (`specs/traces/*.jsonl`) and check them against the TLA+ specs via `everystate conform`.

3. **Unified Registry & Agent Experience (`specs/registry.json`, `AGENTS.md`, `.claude/skills/formal-verification/`)**
   - Maintain `specs/registry.json` as the single machine-readable catalog of all 87 state machines across the workspace (verified, spec-only, and cataloged).
   - Provide `./scripts/verify-specs.sh` (with `--json` output for CI and coding agents) and `.github/workflows/formal-verification.yml`.
   - Ship the `everystate` formal-verification skill and `AGENTS.md` instructions so both human developers and AI coding agents verify state-machine changes automatically before merging.

---

## Consequences

### Positive
- **UX:** Eliminates concrete user-harming bugs (keystore auth bypass, double-slashing, stuck Lightning close negotiations, unrefundable expired HTLCs, wallet UTXO balance double-counting, paused-miner shutdown hangs, revoked post-quantum keys passing verification).
- **DX:** One command (`./scripts/verify-specs.sh`) exhaustively checks all reachable state interleavings in under 5 seconds with zero JVM setup, catches regressions in CI, and ties Rust tests directly to specs via `everystate conform`.
- **AX:** Coding agents get deterministic JSON counterexamples (`everystate -json`), a complete `specs/registry.json` map of every state machine in the repo, and a repeatable formal-verification skill.

### Negative / Trade-offs
- Models are finite and bounded (e.g., 2-3 retries, bounded chain height); a model pass guarantees safety/liveness within those bounds and assumptions, not a full-program proof.
- Keeping `specs/*.tla` synchronized with Rust edits requires discipline — mitigated by `everystate conform` trace checks, `AGENTS.md`, and path-filtered CI in `.github/workflows/formal-verification.yml`.
- All 15 specifications have broken-mutation proofs and `everystate conform` traces. Rust tests compare the traces of 3 of them with the code; the others were written by hand. Several specs cover library code that running nodes do not use (see `AGENTS.md`); the remaining cataloged lower-severity state machines in `specs/registry.json` can be promoted incrementally using the skill in `specs/FORMAL_VERIFICATION_SKILL.md`.
