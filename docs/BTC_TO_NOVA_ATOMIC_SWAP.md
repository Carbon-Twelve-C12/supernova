# Trustless 1-Click Bitcoin-to-Supernova (`BTC → SNV`) Migration Protocol

> **Release Scope Notice (`v1.1+` Roadmap):** This document describes a **post-genesis (`v1.1+` / `v4` soft fork) design** backed by library prototypes in `supernova-core/src/atomic_swap/`. Native L1 SHA-256 HTLC spend opcodes and the Liquidity Router are **not active in Mainnet `v1.0`** (`v1.0` supports `v0`–`v3` signature and recovery-vault outputs only).

> **Design Principle:** Existing Bitcoin holders must be able to move value from Bitcoin L1 into post-quantum Supernova addresses (**ML-DSA-65**, **ML-DSA-87**, or **`v2` SLH-DSA-SHAKE-256s Hash-Only Cold Vaults**) in a single wallet flow—with **zero custodians, zero centralized exchanges, zero multisig bridge risk, and zero dilution of Supernova's 42,000,000 SNV fair-launch PoW hard cap**.

---

## 1. Why Trustless Cross-Chain Atomic Swaps Beat Bridges & Wrapped Tokens

| Property | Centralized Exchange | Federated / Threshold Bridge (`wBTC`/`sBTC`) | Supernova Trustless 1-Click Atomic Swap (`BTC → SNV`) |
|---|---|---|---|
| **Custodian / Counterparty Theft Risk** | High (exchange insolvency/freeze) | High ($2B+ historical bridge hacks) | **Zero** (cryptographic atomicity via SHA-256 HTLCs) |
| **Preserves 42M SNV Fair-Launch Cap** | Yes | Adds synthetic debt/IOU | **Yes — 100% real mined SNV** |
| **Works from Any Standard Bitcoin Wallet** | Requires KYC account | Often requires browser extension | **Yes — single BIP-21 QR scan from Ledger, Trezor, Sparrow, BlueWallet, Bitcoin Core** |
| **Direct Deposit to Quantum Cold Vault** | Requires manual withdrawal | Requires unwrap + transfer | **Yes — claims directly into `v0` ML-DSA-65, `v1` ML-DSA-87, or `v2` SLH-DSA-256s Cold Vault** |
| **Formally Verified State Machine** | None | Rare | **Yes — verified in [`specs/AtomicSwapHTLC.tla`](../specs/AtomicSwapHTLC.tla) via `everystate`** |

---

## 2. End-to-End 1-Click User Flow

```mermaid
sequenceDiagram
    participant Alice as Bitcoin Holder (Ledger/Sparrow + Supernova Wallet)
    participant Router as Decentralized Liquidity Router
    participant BTC as Bitcoin L1 (P2WSH HTLC)
    participant SNV as Supernova L1 (ML-DSA / SLH-DSA HTLC)
    participant Bob as SNV Liquidity Maker

    Bob->>Router: Broadcast ML-DSA-signed LiquidityQuote (rate, bounds, fee_bps)
    Alice->>Router: Enter BTC amount + destination (e.g., v2 SLH-DSA-256s Cold Vault)
    Router-->>Alice: Best verified quote + BIP-21 QR URI + Secret S (kept local on Alice's device)
    Alice->>BTC: Scan QR & send BTC to P2WSH HTLC (Hash H=SHA256(S), Refund T_btc = 24h)
    Bob->>BTC: Observe BTC HTLC confirmation & verify H, amount, T_btc >= T_nova + 6h
    Bob->>SNV: Lock SNV into SupernovaHTLC (Hash H, Refund T_nova = 12h, Claimable by Alice)
    Alice->>SNV: Auto-claim SNV by revealing S (funds land in Alice's PQ Cold Vault!)
    Bob->>SNV: CrossChainMonitor extracts revealed S
    Bob->>BTC: Claim BTC from P2WSH HTLC using S (well before T_btc = 24h)
```

---

## 3. Cryptographic & Economic Safety Guarantees

Implemented in [`supernova-core/src/atomic_swap/liquidity_router.rs`](../supernova-core/src/atomic_swap/liquidity_router.rs) and backed by [`specs/AtomicSwapHTLC.tla`](../specs/AtomicSwapHTLC.tla):

1. **Zero-Loss Asymmetric Timelock Enforcement (`MIN_TIMELOCK_SAFETY_MARGIN_SECS = 6h`):**
   - `LiquidityRouter::build_btc_to_nova_plan` strictly enforces `btc_refund_timeout >= nova_refund_timeout + 21_600` (default: `T_btc = 24h`, `T_nova = 12h`).
   - Because Alice (the BTC holder) holds secret `S` and claims SNV *first*, revealing `S` on Supernova gives Bob (the liquidity maker) at least **12 hours** (minimum 6 hours enforced in code) to sweep BTC on Bitcoin L1 before Alice's Bitcoin refund path unlocks.
   - If either party disappears at any stage before `S` is revealed, both sides cleanly refund on their respective chains after timeout.
2. **Bitcoin-Native `OP_SHA256` P2WSH Compatibility:**
   - Uses standard BIP-141/BIP-173 P2WSH (`bc1q...`) with `OP_IF OP_SHA256 <H> OP_EQUALVERIFY <maker_btc_pk> OP_CHECKSIG OP_ELSE <T_btc> OP_CLTV OP_DROP <user_btc_refund_pk> OP_CHECKSIG OP_ENDIF`.
   - Zero Bitcoin soft forks or exotic script extensions required—works on Bitcoin Mainnet today from any wallet that scans BIP-21 QR codes.
3. **Post-Quantum Signed Quotes & Anti-Slippage Protection:**
   - Every [`LiquidityQuote`](../supernova-core/src/atomic_swap/liquidity_router.rs) is signed with the maker's finalized **NIST FIPS 204 ML-DSA** key (`LiquidityQuote::create_signed` / `verify_at`), preventing quote spoofing or relay MITM tampering.
   - `build_btc_to_nova_plan` rejects any quote yielding less than `min_acceptable_nova` (`RouterError::SlippageExceeded`) or exceeding the 5% fee cap (`fee_bps <= 500`).
4. **Non-Malleable Supernova `txid` Integration:**
   - Because Supernova enforces SegWit-style `txid`/`wtxid` separation (Tier 1.2), HTLC funding transactions have non-malleable `txid`s, allowing pre-signed watchtower refund transactions to remain valid without risking signature-malleability breakage.
5. **Direct Migration into `v2` SLH-DSA-SHAKE-256s Hash-Only Cold Vaults:**
   - A Bitcoin holder migrating out of ECDSA (`secp256k1`) because of quantum risk can target a `v2` **SLH-DSA-SHAKE-256s** Cold Vault `OutputDescriptor` directly in the swap plan—transitioning from Shor-vulnerable Bitcoin ECDSA straight into **hash-only post-quantum cold storage** in one atomic operation.

---

## 4. Roadmap Extensions (v1.1+)

- **Submarine Swaps (Bitcoin Lightning → Supernova L1 / PQ Lightning):** Once Supernova v1.1 activates its audited Post-Quantum Lightning channels (`specs/LightningChannel.tla`), the identical SHA-256 hashlock allows Bitcoin Lightning invoices to settle into SNV in **<60 seconds** without waiting for Bitcoin L1 confirmation times.
- **P2P Gossipsub Quote Discovery:** Makers broadcast `LiquidityQuote` messages over a dedicated `/supernova/swap-quotes/1.0.0` gossipsub topic authenticated by ML-DSA and rate-limited by peer reputation—eliminating any central coordinator website.
