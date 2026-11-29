# Supernova Tokenomics & Fair-Launch Economics

Supernova launches as a **fair, decentralized Proof-of-Work blockchain** modeled on Bitcoin's monetary distribution: **zero premine, zero VC or investor allocation, zero foundation reserve, zero team vesting, and 0% mandatory protocol coinbase tax**.

Every NOVA enters circulation exclusively through open, permissionless Proof-of-Work mining from block 0 onward.

---

## 1. NOVA Token Overview

| Parameter | Value |
|---|---|
| **Name** | Supernova |
| **Symbol** | `NOVA` |
| **Maximum Supply** | `42,000,000 NOVA` (hard consensus cap) |
| **Base Unit** | `1 NOVA = 100,000,000` base units (8 decimal places; `u64` integer accounting in consensus) |
| **Consensus Mechanism** | SHA3-512 Proof-of-Work with post-quantum signatures (ML-DSA / SPHINCS+) |
| **Target Block Time** | `150` seconds (2.5 minutes) |
| **Initial Block Reward** | `50 NOVA` |
| **Halving Interval** | `420,000` blocks (~2.0 years at 2.5-minute blocks) |
| **Coinbase Maturity** | `100` blocks on mainnet/testnet |
| **Premine / Foundation / VC Allocation** | **`0 NOVA` (0%)** |
| **Mandatory Protocol / Treasury Tax** | **`0%`** (`100%` of block subsidy + transaction fees go directly to the block miner) |

### Token Utility
1. **Peer-to-Peer Value Transfer**: Quantum-resistant UTXO payments secured by NIST-standardized post-quantum signatures.
2. **Transaction Fees**: Priority fee market compensating miners for block space (up to 4 MiB per block).
3. **Mining Security**: Block subsidies and transaction fees incentivize open, decentralized Proof-of-Work hashpower.
4. **Lightning Network & Atomic Swaps**: Collateral for post-quantum Lightning channels and cross-chain HTLC swaps.
5. **Voluntary Green-Mining Incentives**: Opt-in renewable energy verification, fee-discount mechanics, and voluntary carbon-offset retirement.

---

## 2. Supply Distribution (100% Fair-Launch Proof-of-Work)

| Category | Share | Amount (NOVA) | Mechanism |
|---|---:|---:|---|
| **Proof-of-Work Mining** | **100%** | **42,000,000** | Permissionless block subsidies from genesis onward |
| Foundation Reserve | 0% | 0 | None — no foundation exists |
| Team & Advisors | 0% | 0 | None — sole maintainer competes on equal footing |
| Private / Strategic Investors | 0% | 0 | None — no pre-sale, ICO, or LBP |
| Mandatory Protocol Treasury Tax | 0% | 0 | `TREASURY_ALLOCATION_PERCENT = 0` in consensus |

```
Proof-of-Work Mining [████████████████████████████████████████████████████] 100%
Premine / Insiders   [                                                    ]   0%
```

---

## 3. Emission & Halving Schedule

Consensus enforces the exact integer subsidy schedule (`supernova_core::types::block_subsidy` / `node/src/mining/coinbase.rs`):

- **Initial Subsidy**: `50 NOVA` per block
- **Halving Interval**: every `420,000` blocks (~729 days ≈ 2.0 years at 150s blocks)
- **Asymptotic Supply Cap**: `50 × 420,000 × (1 + 1/2 + 1/4 + ...) = 42,000,000 NOVA`

| Era | Block Heights | Subsidy / Block | Daily Issuance (~576 blocks) | Era Supply | Cumulative % |
|---|---|---:|---:|---:|---:|
| Era 1 (Years 0–2) | `0 – 419,999` | `50.00000000 NOVA` | `28,800 NOVA` | `21,000,000 NOVA` | `50.00%` |
| Era 2 (Years 2–4) | `420,000 – 839,999` | `25.00000000 NOVA` | `14,400 NOVA` | `10,500,000 NOVA` | `75.00%` |
| Era 3 (Years 4–6) | `840,000 – 1,259,999` | `12.50000000 NOVA` | `7,200 NOVA` | `5,250,000 NOVA` | `87.50%` |
| Era 4 (Years 6–8) | `1,260,000 – 1,679,999` | `6.25000000 NOVA` | `3,600 NOVA` | `2,625,000 NOVA` | `93.75%` |
| Era 5 (Years 8–10) | `1,680,000 – 2,099,999` | `3.12500000 NOVA` | `1,800 NOVA` | `1,312,500 NOVA` | `96.875%` |
| Era 6 (Years 10–12) | `2,100,000 – 2,519,999` | `1.56250000 NOVA` | `900 NOVA` | `656,250 NOVA` | `98.4375%` |
| Era 7+ | `2,520,000+` | Halves every `420,000` blocks | Decreases 50% / era | `656,250 NOVA` remaining | → `100.00%` |

After 64 halvings, the block subsidy reaches `0` and network security transitions entirely to transaction fees.

---

## 4. Environmental Sustainability Without a Mandatory Protocol Tax

Supernova delivers verifiable climate accountability **without** extracting a mandatory coinbase tax or concentrating funds in a foundation wallet:

1. **Real-Time Emissions Telemetry**: Nodes and indexers estimate network energy and regional grid carbon intensity transparently.
2. **Bonded Green Oracles & REC Verification**: Independent bonded oracles verify renewable energy certificates (RECs) and green-mining attestations (`green-verification` crate).
3. **Green Miner Market Incentives**: Verified renewable miners earn transparent green badges, fee-market preference, and lower carbon-accounting overhead without inflating the consensus block subsidy cap.
4. **Voluntary / Opt-In Carbon Offset Funding**: Miners, pools, users, and ecosystem applications can voluntarily route donations or opt-in fee shares to public carbon-retirement / REC purchase addresses—never forced by consensus.

---

## 5. Governance & Open-Source Stewardship

There is **no Supernova Foundation, legal entity, board of directors, or governance council**.

- **At Mainnet Launch**: Supernova is maintained and developed by its **Independent Creator & Sole Maintainer** as an open-source Rust project, with all code, formal verification specs, and releases published openly on GitHub.
- **Consensus Sovereignty**: Neither the maintainer nor any external party can mint coins, alter the 42,000,000 NOVA cap, confiscate funds, or push unilateral consensus rules. Full nodes independently validate every block and transaction; protocol upgrades activate only when node operators and miners voluntarily adopt them.
- **Path to Community Maintenance**: Pull requests, security audits, independent client implementations, and community improvement proposals (SIPs) are open to anyone. As the ecosystem grows, repository maintainership and release signing can broaden organically through demonstrated technical contribution.
