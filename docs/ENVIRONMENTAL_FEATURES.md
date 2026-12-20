# Supernova Verified Green Mining & REC/GO Procurement Guide

> **Fair-Launch Monetary Separation (`ADR-0006` Amendment & `MonetarySupplyConservation.tla`):**
> Supernova launches with **0% premine, 0% foundation reserve, `TREASURY_ALLOCATION_PERCENT = 0`, and zero inflationary green-subsidy bonuses**. `100%` of every block subsidy (`50 SNV` initial, halving every `420,000` blocks, strict `42,000,000 SNV` hard cap) and transaction fee goes directly to the block miner regardless of environmental registration status.
>
> **Why miners still verify clean energy on Supernova:**
> 1. **Verifiable Green Mining Badges & Public Provenance:** Verified miners and pools display cryptographically signed renewable-energy provenance on the Supernova Explorer and `/testnet/metrics`, enabling ESG-mandated buyers, OTC desks, and institutional custody providers to source verifiably clean `SNV`.
> 2. **Regulatory Compliance (EU MiCA Article 109 & Scope 2):** Under ESMA's MiCA sustainability disclosure rules (in force since December 2025) and GHG Protocol / CSRD Scope 2 standards, EU-regulated exchanges and large mining operators must back low-carbon disclosures with legally cancelled Energy Attribute Certificates (EACs).
> 3. **Voluntary Green-Pool / Fee-Market & Future Protocol Hooks:** Mining pools and users can opt into voluntary fee routing or green-pool preferences without ever compromising L1 consensus neutrality or the 42M `SNV` hard cap.

---

## 1. Honest Architecture & Implementation Status (`v1.0` vs. Post-`v1.0`)

| Layer | Component | Mainnet `v1.0` Status | What It Does |
|---|---|---|---|
| **L1 Consensus** | Block validity, difficulty, subsidy (`42M SNV` cap) | **Live & Neutral** | Completely decoupled from green attestations (`TREASURY_ALLOCATION_PERCENT = 0`). |
| **Node Telemetry** | `EnvironmentalMonitor` (`node/src/environmental/mod.rs`) | **Live (Local Telemetry)** | Estimates node power draw & regional grid carbon intensity (`getenvironmentalinfo`, `getenvironmentalmetrics`). |
| **Local Attestation Store** | `GreenAttestationStore` (`node/src/environmental/green_store.rs`) | **Testnet / Experimental** | Verifies ML-DSA-65 quorum-signed `GreenAttestation` objects with SHA3-512 digest, epoch binding, and nullifier replay protection (formally modeled in `specs/GreenOracleRegistry.tla` & `specs/OracleSlashing.tla`). Currently persisted locally (`green_attestations.json`); **mainnet committee bootstrap & P2P gossip are slated for post-`v1.0` activation.** |
| **L0 Registry API Adapters** | `OriginRegistryAdapter` (`green-verification/src/registry.rs`) | **Post-`v1.0` Roadmap** | Automated API verification against live registries (Soldera / AIB EECS / Evident I-REC / M-RETS). In `v1.0`, certificate retirement statements are audited off-chain by oracle committee signers prior to signing. |

---

## 2. Approved Renewable Energy Certificate (REC / GO / I-REC) Providers

Miners operating anywhere in the world can procure and permanently **cancel (retire)** registry-backed Energy Attribute Certificates (EACs) matching their mining electricity consumption (`1 Certificate = 1 MWh` of verified renewable generation).

| Region | Provider / Registry | Certificate Standard | Best For | Website |
|---|---|---|---|---|
| **Europe (30+ National Registries — Unified API)** | **Soldera** | **EECS Guarantees of Origin (GOs)**, UK REGOs, I-RECs, US RECs | **Recommended for EU & multi-region miners.** Automates procurement, registry cancellation, and MiCA Article 109 / Scope 2 audit statements across 30+ national registries via a single platform & API. | [soldera.org](https://www.soldera.org) |
| **Europe (Direct National Issuing Bodies)** | **AIB (Association of Issuing Bodies)** *(e.g. CertiQ NL, UBA HKNR DE, Statnett NO, Grexel FI/SE)* | **EECS-GO** (European Energy Certificate System) | Direct institutional procurement from national registries inside the EU/EEA single electricity market. | [aib-net.org](https://www.aib-net.org) |
| **Global (Asia, LatAm, Middle East, Africa, non-AIB)** | **Evident / I-TRACK Foundation** | **I-REC(E)** (International Renewable Energy Certificate) | Miners operating outside Europe and North America needing globally audited Scope 2 cancellation statements. | [evident.global](https://evident.global) · [trackingstandard.org](https://www.trackingstandard.org) |
| **North America (US & Canada)** | **M-RETS** *(plus **WREGIS**, **PJM-GATS**, **NEPOOL GIS**, **ERCOT**)* | **US/CA RECs & Hourly Granular RECs** | North American mining facilities; M-RETS natively supports hourly (24/7 CFE) time-stamped certificate tracking. | [mrets.org](https://www.mrets.org) · [wecc.org/wregis](https://www.wecc.org) · [pjm-eis.com](https://www.pjm-eis.com) |
| **Global Crypto-Native Web3 Proofs** | **Energy Web — Green Proofs for Bitcoin / PoW (`GP4BTC` / `EW Zero`)** | Registry-backed EACs + **On-Chain Cryptographic Proofs** | PoW miners wanting standardized third-party green-mining audits and machine-verifiable Web3 retirement receipts. | [energyweb.org](https://www.energyweb.org) |
| **24/7 Hourly Time-Matched Clean Energy** | **Granular Energy** / **FlexiDAO** / **EnergyTag** | **Granular Certificates (GCs — Hourly CFE)** | High-assurance miners proving hour-by-hour renewable matching rather than annual volumetric averages. | [granular-energy.com](https://www.granular-energy.com) · [flexidao.com](https://www.flexidao.com) · [energytag.org](https://www.energytag.org) |

> **Rule against double counting:** Only certificates that are **permanently cancelled / retired** in an official tracking registry—never merely "purchased" or held in a tradable account—qualify for a Supernova Green Mining Attestation.

---

## 3. Step-by-Step Guide: How Miners Procure & Submit Verifiable Green Attestations

### Step 1: Measure Your Mining Electricity Consumption (`MWh`)
1. Record your facility's metered power draw (or server/GPU/CPU rack wattage) over the target reporting period (monthly or quarterly):
   ```text
   Consumption (MWh) = (Average Power in Watts × Hours Mined) / 1,000,000
   ```
   *Example:* A 5 kW CPU mining rack running 24/7 for 30 days consumes `(5,000 × 720) / 1,000,000 = 3.60 MWh` → round up to **4 MWh** (4 whole RECs/GOs).
2. Keep your utility meter invoice or datacenter power-allocation report for the same period so oracle reviewers can verify that retired MWh ≥ consumed MWh.

### Step 2: Procure & Permanently Cancel (Retire) Certificates
1. Open an account with an eligible provider from Section 2 (for example, **Soldera** for EU GOs / multi-registry automation, **M-RETS** / **PJM-GATS** in North America, or an **Evident I-REC** participant globally).
2. Purchase renewable certificates matching:
   - **Same grid / market boundary** as your mining hardware (e.g., EU/AIB domain for European nodes, US regional grid for US nodes).
   - **Same vintage / production period** as your mining activity (same quarter/year; hourly GCs preferred for 24/7 CFE tier).
   - **Generation source:** Wind, Solar, Hydro, Geothermal, or Nuclear (carbon-free).
3. **Permanently cancel (retire)** the certificates and include an explicit **Beneficiary / Cancellation Purpose Statement** binding the retirement to your Supernova identity:
   ```text
   Beneficiary: <Your Mining Entity / Operator Name>
   Purpose: Supernova (SNV) PoW Mining Clean Energy Verification
   Supernova Payout/Node ID: <nova1... or libp2p PeerId>
   Reporting Period: <YYYY-MM-DD to YYYY-MM-DD>
   ```
4. Download the official **Registry Cancellation Statement** (signed PDF and/or JSON export) containing:
   - Unique **Certificate Serial Range / Cancellation ID**
   - Total **MWh retired**
   - **Issuing Registry** (e.g., CertiQ / Soldera / Evident / M-RETS)
   - **Generation technology & production period**
   - **Beneficiary statement** showing your Supernova address/Peer ID

### Step 3: Compute Your Deterministic Commitment & Tag Your Mining Identity
1. Hash your official cancellation statement (`SHA3-512` or `SHA-256`) so the exact registry document can be audited publicly without exposing private commercial pricing:
   ```bash
   sha256sum cancellation-statement-2027-Q1.pdf
   ```
2. Record the following metadata fields for your attestation:
   - `registry_id` (e.g., `"AIB-EECS-GO-SOLDERA"`, `"EVIDENT-IREC"`, `"MRETS"`)
   - `certificate_serial` (official unique serial / cancellation ID — hashed into the on-chain/store **nullifier** so the same certificate can never be reused by two miners)
   - `mwh_retired` (integer or milli-MWh)
   - `period_start` / `period_end` (UTC ISO-8601)
   - `miner_address` (`nova1...` payout address or pool identifier)
   - `statement_sha256` (hash of the official cancellation statement)

### Step 4: Obtain Quorum Attestation & Submit to the Supernova Node RPC
1. **Oracle Verification (`green-verification`):** Submit your cancellation statement + metadata to the active **Green Oracle Committee** (currently testnet quorum; mainnet committee governance activates post-`v1.0`). Each independent oracle verifies:
   - The certificate serial is permanently cancelled in the source registry.
   - The beneficiary text matches your `miner_address` / Peer ID.
   - The certificate nullifier has never been attested in a prior epoch (`EpochBoundAttestation`).
   - Retired MWh covers the claimed period's estimated mining consumption.
2. **ML-DSA-65 Quorum Signature:** Once a threshold (`t`-of-`n`) of committee oracles sign the canonical SHA3-512 `GreenAttestation` digest using finalized **NIST FIPS 204 ML-DSA-65**, you receive the signed JSON bundle.
3. **Submit via Authenticated JSON-RPC (`submitgreenattestation`):**
   ```bash
   curl -s http://127.0.0.1:8332/ \
     -H "Content-Type: application/json" \
     -H "Authorization: Bearer $SUPERNOVA_RPC_TOKEN" \
     -d '{
       "jsonrpc": "2.0",
       "id": 1,
       "method": "submitgreenattestation",
       "params": [{
         "attestation": { "...signed ML-DSA-65 GreenAttestation JSON..." },
         "metadata": {
           "registry": "AIB-EECS-GO-SOLDERA",
           "certificate_serial": "<REGISTRY_CANCELLATION_ID>",
           "mwh_retired": 4.0,
           "energy_source": "Wind",
           "statement_sha256": "<HEX_SHA256>"
         }
       }]
     }'
   ```
4. **Verify Public Status:** Query `getgreenattestations` / `getenvironmentalinfo` on your node RPC or check the **Verified Green Provenance** badge on the Supernova Explorer (`/testnet` & `/testnet/metrics`).

### Step 5: Optional Voluntary Stratum Tagging (For Mining Pools)
Mining pools using `miner/src/stratum.rs` can attach an optional `CleanEnergyTag` to worker channels once their facility's REC/GO cancellation is verified, allowing pool dashboards to display the percentage of pool hashrate backed by retired clean-energy certificates—with zero impact on block validity or consensus payout rules.

---

## 4. Formal Invariants & Anti-Fraud Safeguards

Even though green attestations never alter L1 monetary supply (`42,000,000 SNV`), the attestation & oracle-registry state machines are formally verified with `everystate` (`./scripts/verify-specs.sh`):

- [`specs/GreenOracleRegistry.tla`](../specs/GreenOracleRegistry.tla):
  - `SlashHistoryMonotonic`: Proven false attestations permanently record oracle slashing history.
  - `UnbondingImmutable`: Unbonding stake cannot be withdrawn prematurely to evade a dispute.
  - `EpochBoundAttestation`: Attestations bind strictly to their epoch and nullifier—preventing replay across miners or periods.
- [`specs/OracleSlashing.tla`](../specs/OracleSlashing.tla):
  - `SlashedAtMostOnce`, `NeverSlashedBeforeGrace`, `OverturnedNeverSlashes`, `StakeAccountingConsistent`.
- [`specs/MonetarySupplyConservation.tla`](../specs/MonetarySupplyConservation.tla):
  - `HardCapNeverExceeded` & `ZeroNonMinerIssuance`: Guarantees green verification can **never** mint bonus `SNV` or divert coinbase rewards.
