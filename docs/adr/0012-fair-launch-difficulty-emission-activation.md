# ADR-0012: Fair-Launch Anti-Instamine Consensus Rules (LWMA-1, Realistic Starting Difficulty & 72h Activation Window)

**Status:** Accepted  
**Date:** 2026-12-30  
**Scope:** Pre-Genesis Mainnet & Testnet Consensus (`supernova-core`, `node`, `specs/`)

---

## Context

During the late-December 2026 public testnet soak, a single modest CPU miner (~820 KH/s) mined 8,616 blocks in four days (averaging `24s` per block against the `150s` target), minting `430,750 tSNV`. Two launch settings combined to create an instamine hazard on mainnet:

1. **Trivial starting difficulty + slow 2,016-block retarget:** `MAINNET_GENESIS_DIFFICULTY_BITS` shared testnet's `0x1e0fffff` floor (~65,536 hashes/block, <0.1s on a single modern CPU core), while difficulty only adjusted every `2,016` blocks clamped to `4x` per epoch.
2. **Day-of binary build head start:** Mining genesis and building release binaries on launch day would give the earliest miner online a window before independent miners finished downloading and verifying binaries.

These parameters would undercut Supernova's `0% premine` fair-launch commitment while preserving the clean, Bitcoin-style `50 SNV` / `420,000`-block halving monetary schedule (`42,000,000 SNV` hard cap).

---

## Decision

### 1. Per-Block Integer Difficulty Adjustment — Zawy LWMA-1 (`N = 60`)
- Implemented in `supernova-core/src/consensus/difficulty_retarget.rs` (`lwma_required_bits`) using pure 512-bit integer arithmetic (`Wide512`, zero floating point).
- Active on mainnet and testnet (`RetargetParams::lwma_window = 60`; regtest retains `lwma_window = 0` for legacy epoch tests).
- For `height >= 2`, uses up to `k = min(height - 1, 60)` trailing solve intervals clamped to `[1, 6 * T]` seconds (`T = 150s`), linearly weighted by recency, with per-block step clamping to `[prev_target / 2, prev_target * 2]` and bounded above by `pow_limit_bits`.
- Mainnet difficulty constants:
  - `MAINNET_GENESIS_DIFFICULTY_BITS = 0x1d0fffff` (~268M SHA3-512 hashes/block)
  - `MAINNET_POW_LIMIT_BITS = 0x1d7fffff` (~33.5M SHA3-512 hashes/block floor)

### 2. Clean 0-SNV Genesis + Standard `50 SNV` / `420,000`-Block Halving Schedule
- `MAINNET_GENESIS_REWARD = 0` with canonical unspendable `OP_RETURN` (`0x6a`) output script (`block_subsidy(0) == 0`).
- Block 1 onward pays the standard **`50 SNV`** subsidy halving every **`420,000` blocks** (`50 SNV >> (height / 420_000)`), strictly bounded by the **`42,000,000 SNV`** hard cap. With realistic starting difficulty + per-block LWMA-1 + 72-hour advance binary distribution, no slow-start emission distortion is needed.

### 3. 72-Hour Pre-Published Genesis Activation Window
- Added `MAINNET_MINING_ACTIVATION_TIMESTAMP` (`node/src/blockchain/genesis.rs`) and `ChainParams::mining_activation_timestamp` (`supernova-core/src/consensus/chain_params.rs`).
- During the genesis ceremony, Block 0 is anchored to a finalized Bitcoin block hash and `MAINNET_MINING_ACTIVATION_TIMESTAMP` is locked to `MAINNET_GENESIS_TIMESTAMP + 72 * 3600` (72 hours).
- Consensus rejects any Block 1 with `header.timestamp < mining_activation_timestamp`, and `next_block_min_time()` advertises this floor to miners.
- Signed reproducible `v1.0.0` binaries and the genesis hash are published 72 hours before Block 1 mining opens so every independent miner and pool starts simultaneously.

---

## Consequences

- **Positive:** Eliminates multi-epoch launch instamines, prevents post-launch chain stalls when transient hashpower departs, removes launch-day binary build head starts, and preserves the exact `50 SNV` / `420,000`-block halving schedule (`42M SNV` hard cap).
- **Migration:** Requires resetting the public testnet onto Testnet v2 with the new ADR-0012 rules and regenerating `specs/conformance_vectors.json` + `MonetarySupplyConservation.tla`.
