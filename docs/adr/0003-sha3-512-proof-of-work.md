# ADR-0003: SHA3-512 Proof-of-Work hash

**Status:** Accepted
**Date ratified:** 2025-05-06 (0.9.9-FRC)
**Scope:** Consensus / mining

---

## Context

A Proof-of-Work chain must pick a hash for block-header PoW and for
every consensus-relevant Merkle / commitment hash in the protocol.
Candidates at design time:

- **SHA-256** (Bitcoin, double-SHA256 in `block_hash`).
- **Scrypt / Argon2** (memory-hard alternatives — Litecoin, Monero family).
- **SHA3-256 / SHA3-512** (Keccak-based, FIPS 202).
- **Blake3** — modern, fast, not a government standard.

Key constraints for Supernova:

1. **Quantum sponge & Grover margin.** SHA3-512 uses a Keccak-$f[1600]$ sponge with
   **1,024-bit capacity** ($c = 1024$), giving $\sim 2^{338}$ quantum sponge
   indifferentiability (zero internal sponge bottleneck). For compact 32-byte block
   headers and output commitments (`hash_sha3_512_256`, `pq_pubkey_commitment`),
   Supernova truncates the 64-byte output to 32 bytes (`SHA3-512(data)[..32]`):
   this yields **128-bit quantum preimage security under Grover** and **memory-bounded
   quantum collision resistance** ($T^2 S \ge 2^{256-o(1)}$), while retaining full
   64-byte digests (`DomainHasher::finalize_512`) wherever a 256-bit quantum preimage
   margin is required.
2. **Standardized.** We committed in [ADR-0001](0001-post-quantum-algorithm-selection.md)
   to NIST-standardized primitives in the cryptographic path.
3. **Deterministic, side-channel safe, hardware-friendly for both
   CPU miners and eventual ASIC.** Memory-hard functions were rejected
   because the ASIC-resistance argument is historically temporary, and
   the determinism cost on verification is real.
4. **Not pure SHA-256.** Deliberate departure from the Bitcoin lineage:
   reusing SHA-256 invites accidental compatibility surface with
   Bitcoin tooling that does not track Supernova's consensus rules,
   and Grover's 128-bit margin is too narrow for our horizon.

## Decision

- **PoW hash:** `SHA3-512(header)[..32]` (`hash_sha3_512_256`), evaluated on the
  canonicalised block header (full 1,024-bit Keccak sponge truncated to 32 bytes for
  compact 84-byte block headers).
- **Domain-separated commitments & sighashes:** `DomainHasher` (`SHA3-512`, truncated
  to 32 bytes via `finalize_32` for commitments/sighashes or full 64 bytes via
  `finalize_512`).
- **Merkle & txid hashes:** 32-byte hashes (see `supernova-core/src/hash.rs`).
- **Address / keyed hashes:** `SHA3-512(pk)[..32]` for `v0`–`v3` witness program
  commitments; consensus never depends on `SHAKE128` (keeping sponge capacity $\ge 512$).

Implementation: `sha3` crate (`Sha3_512`). The PoW check is a direct
byte-compare of the 32-byte digest against the target in
`supernova-core/src/consensus/difficulty.rs`.

## Consequences

### Positive
- **1,024-bit Keccak sponge capacity ($c = 1024$)** — quantum sponge
  indifferentiability up to $\sim 2^{338}$ queries, with **128-bit Grover
  preimage resistance** and **memory-bounded quantum collision resistance**
  on 32-byte truncated block hashes and public-key commitments (and full
  256-bit quantum preimage resistance where 64-byte outputs are retained).
- **Distinct from Bitcoin's SHA-256d.** Mining hardware for Bitcoin is
  not useful for Supernova out of the box; this is a feature from both
  a decentralisation standpoint (no instant hashrate dominance by
  rental markets) and a security standpoint (distinct attack surface).
- **FIPS 202 standard** — auditable, reviewed, and implemented in
  multiple independent libraries.
- Keccak's sponge construction composes cleanly with `DomainHasher` and
  `SLH-DSA-SHAKE-256s` ($c = 512$).

### Negative
- **Raw CPU throughput is lower than SHA-256.** SHA3-512 is roughly
  2–3× slower per block on commodity CPUs (rate $r = 576$ bits vs SHA3-256's
  $1,088$ bits). We accepted this because the cost is paid once per header,
  not per transaction.
- **32-byte truncation trade-off.** Truncating block hashes and commitments
  to 32 bytes keeps headers compact (84 bytes) at the cost of capping Grover
  preimage security on those 32-byte digests at 128 bits rather than 256 bits
  (sufficient for PoW and hash commitments; full 64-byte `SHA3-512` remains
  available where needed).
- **ASIC ecosystem is thin.** Early mining will be CPU/GPU; ASICs for
  SHA3-512 exist but are not as commoditised as SHA-256. This is
  intentional for early-network decentralisation.

### Alternatives considered

- **SHA-256d.** Rejected on quantum margin and ecosystem collision.
- **Blake3.** Rejected because it is not a government standard; we are
  unwilling to bet consensus on an unstandardised primitive.
- **Memory-hard (Scrypt/Argon2/RandomX).** Rejected — the "ASIC
  resistance" property is historically temporary (Monero/RandomX has
  seen repeated ASIC pressure) and verification cost is higher than
  we want for a chain that must support PQ signature verification in
  the same block-processing budget.

## References

- FIPS 202 (SHA-3 standard).
- `supernova-core/src/consensus/difficulty.rs`, `hash.rs`.
- [ADR-0001](0001-post-quantum-algorithm-selection.md).
