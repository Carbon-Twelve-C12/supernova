---- MODULE MonetarySupplyConservation ----
\* Formal specification of Supernova fair-launch monetary supply conservation:
\*   - Hard cap 42,000,000 SNV (50 SNV initial subsidy from Block 1, halves every 420,000 blocks)
\*   - Genesis block (h=0) mints 0 SNV (unspendable OP_RETURN output; 0% premine)
\*   - 0% premine, 0% VC/foundation/team reserve, 0% mandatory coinbase treasury tax
\*   - 100-block coinbase maturity before coinbase UTXO can be spent
\*   - Strict UTXO single-spend & value conservation (sum(outputs) + fee == sum(inputs))
\*
\* Scaled finite domain preserving 0-SNV genesis + exact geometric halving series:
\*   Genesis (h=0) = 0, Epoch0 (h=1..2) = 4, Halving1 (h=3..4) = 2, Halving2 (h=5..6) = 1, h>=7 = 0.
\*   Exact sum = 0 + 4 + 4 + 2 + 2 + 1 + 1 + 0 = 14 <= MaxSupply (16).
\*   Coinbase maturity depth = 2 blocks (represents 100 blocks in production).
\*
\* Rust sources:
\*   supernova-core/src/types/units.rs
\*     - block_subsidy(height)                   -> MineBlock (0 at genesis, 50 SNV halving every 420k)
\*   supernova-core/src/governance/treasury.rs
\*     - TREASURY_ALLOCATION_PERCENT (= 0)       -> MineBlock (zero non-miner issuance)
\*   node/src/mining/coinbase.rs
\*     - build_coinbase_transaction()            -> MineBlock (what our own templates pay)
\*   node/src/storage/persistence.rs
\*     - check_block_value_with_overlay()        -> MineBlock, SpendCoinbase (what consensus accepts)
\*
\* Promises:
\*   1. HardCapNeverExceeded:     totalMinted never exceeds MaxSupply across all halvings.
\*   2. GenesisZeroPremine:       height 0 mints 0 (unspendable genesis; 0% premine).
\*   3. ZeroNonMinerIssuance:     treasuryMinted is permanently 0 (0% premine & 0% protocol tax).
\*   4. CoinbaseMaturityEnforced: An immature coinbase UTXO is never spent before maturity depth.
\*   5. NoUtxoDoubleSpend:        Each UTXO can be spent at most once.
\*   6. ValueConservedInSpends:   Transfers never inflate total supply.

EXTENDS Naturals

CONSTANTS
  EnforceHalvingCap,       \* TRUE (fixed): 0 at genesis + geometric halving cap
  ZeroTreasuryTax,         \* TRUE (fixed): TREASURY_ALLOCATION_PERCENT = 0
  EnforceCoinbaseMaturity, \* TRUE (fixed): the spending block is at coinbaseHeight + 2 or later
  EnforceSingleSpend,      \* TRUE (fixed): UTXO cannot be spent twice
  EnforceValueBalance      \* TRUE (fixed): outputs of a spend are not worth more than its inputs

VARIABLES
  height,           \* 0..7
  totalMinted,      \* 0..40
  treasuryMinted,   \* 0..7
  coinbaseHeight,   \* 0..7  (height where tracked coinbase UTXO was mined)
  coinbaseState,    \* "None" | "Immature" | "Mature" | "Spent"
  spendCount,       \* 0..2
  immatureSpent,    \* TRUE if coinbase spent before maturity
  inflationDetected \* TRUE if a transfer minted extra coins

vars == <<height, totalMinted, treasuryMinted, coinbaseHeight,
          coinbaseState, spendCount, immatureSpent, inflationDetected>>

SubsidyAt(h) ==
  IF ~EnforceHalvingCap THEN 4
  ELSE IF h = 0 THEN 0
  ELSE IF h <= 2 THEN 4
  ELSE IF h <= 4 THEN 2
  ELSE IF h <= 6 THEN 1
  ELSE 0

Init ==
  /\ height = 0
  /\ totalMinted = SubsidyAt(0)
  /\ treasuryMinted = 0
  /\ coinbaseHeight = 0
  /\ coinbaseState = "None"
  /\ spendCount = 0
  /\ immatureSpent = FALSE
  /\ inflationDetected = FALSE

\* Mine the next block, issuing exact halving subsidy with 0% treasury tax.
MineBlock ==
  /\ height < 7
  /\ LET nextH == height + 1
         sub == SubsidyAt(nextH)
         tax == IF ZeroTreasuryTax THEN 0 ELSE 1
     IN
       /\ height' = nextH
       /\ totalMinted' = totalMinted + sub
       /\ treasuryMinted' = treasuryMinted + tax
       /\ IF coinbaseState = "None" THEN
            /\ coinbaseHeight' = nextH
            /\ coinbaseState' = "Immature"
          ELSE IF coinbaseState = "Immature" /\ nextH + 1 >= coinbaseHeight + 2 THEN
            /\ coinbaseHeight' = coinbaseHeight
            /\ coinbaseState' = "Mature"
          ELSE
            /\ coinbaseHeight' = coinbaseHeight
            /\ coinbaseState' = coinbaseState
       /\ UNCHANGED <<spendCount, immatureSpent, inflationDetected>>

\* Spend the tracked coinbase UTXO once mature (or prematurely if broken mutation disables check).
SpendCoinbase(paysTooMuch) ==
  /\ coinbaseState \in {"Immature", "Mature", "Spent"}
  /\ spendCount < 2
  /\ (EnforceSingleSpend => coinbaseState /= "Spent")
  /\ (EnforceCoinbaseMaturity => (coinbaseState /= "Immature" /\ height + 1 >= coinbaseHeight + 2))
  /\ (EnforceValueBalance => ~paysTooMuch)
  /\ inflationDetected' = (inflationDetected \/ paysTooMuch)
  /\ immatureSpent' = IF (coinbaseState = "Immature" \/ height + 1 < coinbaseHeight + 2)
                        THEN TRUE ELSE immatureSpent
  /\ coinbaseState' = "Spent"
  /\ spendCount' = spendCount + 1
  /\ UNCHANGED <<height, totalMinted, treasuryMinted, coinbaseHeight>>

Next == MineBlock \/ \E paysTooMuch \in BOOLEAN : SpendCoinbase(paysTooMuch)

Spec == Init /\ [][Next]_vars

TypeOK ==
  /\ height \in 0..7
  /\ totalMinted \in 0..40
  /\ treasuryMinted \in 0..7
  /\ coinbaseHeight \in 0..7
  /\ coinbaseState \in {"None", "Immature", "Mature", "Spent"}
  /\ spendCount \in 0..2
  /\ immatureSpent \in BOOLEAN
  /\ inflationDetected \in BOOLEAN

\* Scaled 42,000,000 SNV hard cap (exact series max = 14 <= 16)
HardCapNeverExceeded == totalMinted <= 16

\* Unspendable 0-SNV genesis block (0% premine)
GenesisZeroPremine == (height = 0 => totalMinted = 0)

ZeroNonMinerIssuance == treasuryMinted = 0

CoinbaseMaturityEnforced == ~immatureSpent

NoUtxoDoubleSpend == spendCount <= 1

ValueConservedInSpends == ~inflationDetected
====
