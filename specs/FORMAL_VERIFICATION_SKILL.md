---
name: formal-verification
description: "Model-check Supernova state machines with TLA+ and everystate (no Java needed): write a bounded model of the code, exhaustively check every reachable interleaving, verify broken-mutation counterexamples, and run everystate conform on recorded Rust traces."
---

# Formal Verification with `everystate` in Supernova

A unit test checks the cases someone thought to write. `everystate` checks **every reachable order of steps** in a bounded TLA+ model of the design, and `everystate conform` checks whether a JSONL trace emitted by the real Rust code is a legal behaviour of that model.

See [`specs/registry.json`](../../../specs/registry.json) for all **82 cataloged state machines** across Supernova, and [`docs/adr/0010-explicit-state-machines-and-formal-verification.md`](../../../docs/adr/0010-explicit-state-machines-and-formal-verification.md) for the architectural policy.

## Commands

```bash
# Run all specs, mutation proofs, and trace conformance checks
./scripts/verify-specs.sh
./scripts/verify-specs.sh --json

# Check a single TLA+ specification
everystate -json specs/OracleSlashing.tla
everystate -json -config specs/OracleSlashingBroken.cfg specs/OracleSlashing.tla

# Check a recorded Rust execution trace against a spec
everystate conform -json -trace specs/traces/OracleSlashing.lifecycle.jsonl specs/OracleSlashing.tla
```

### Exit Codes

| Exit | Meaning |
|---|---|
| `0` | Every reachable state checked (or trace conforms), nothing violated |
| `10` | `ASSUME` failed |
| `11` | Deadlock: state with no enabled next action |
| `12` | Safety `INVARIANT` violated |
| `13` | Liveness `PROPERTY` violated |
| `20` | `conform`: trace is NOT a behaviour of the spec |
| `150` / `151` | `.tla` or `.cfg` parse error |

## Workflow for Hardening Any Cataloged State Machine

1. **Pick the promise.** State one concrete user-harming invariant or liveness property (e.g., *"a slashing proposal deducts stake at most once"*, *"stopping a paused miner worker always exits"*).
2. **Model the steps, not the code.** One variable per piece of state that matters, one action per indivisible step. A read-then-write without a held lock is **two** actions. Comment every action with the exact Rust file and function name.
   - Note on TLA+ operator precedence: always parenthesize disjunctions on the RHS of primed assignments (`flag' = (flag \/ cond)`).
3. **Bound the model.** Keep constants small (`2..4` ticks/retries/workers) so `everystate` completes exhaustively in milliseconds.
4. **State `TypeOK` + properties.** Write `TypeOK` first to catch modeling mistakes, then safety `INVARIANT`s and liveness `PROPERTY`s (with weak fairness `WF_vars(...)`).
5. **Prove the check catches real bugs.** Create `specs/<Name>Broken.cfg` reproducing the pre-fix code defect and verify `everystate` fails with exit `12` (safety) or `13` (liveness).
6. **Harden the Rust code without breaking public APIs.** Follow `CONTRIBUTING.md` and `ADR-0009` (no `unwrap`/`expect`/`panic` in production paths).
7. **Close the model-to-code gap with `everystate conform`.** Emit a JSONL trace from a Rust test exercising the real struct and verify it with `everystate conform -trace specs/traces/<Name>.<scenario>.jsonl specs/<Name>.tla`.
8. **Register & report honestly.** Add the spec to `specs/registry.json` and `scripts/verify-specs.sh`, and state exact bounds, assumptions, and what the model leaves out. Never weaken a property to get a pass.
