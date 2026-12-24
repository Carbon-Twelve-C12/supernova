---- MODULE GreenOracleRegistry ----
\* Formal specification of Green-Verification OracleStake lifecycle & Attestation Epoch Binding.
\*
\* Rust sources:
\*   green-verification/src/oracle.rs
\*     - OracleRegistry::bond()         -> BondOracle
\*     - OracleRegistry::begin_unbond() -> BeginUnbond
\*     - OracleRegistry::slash()        -> SlashOracle
\*   green-verification/src/attestation.rs
\*     - GreenAttestation::verify()     -> VerifyAttestation
\*
\* Promises:
\*   1. SlashHistoryMonotonic:  Slashed amount NEVER decreases (re-bonding cannot wipe slashing).
\*   2. UnbondingImmutable:     Once unbonding begins, unbonding_at is NEVER overwritten or cleared.
\*   3. UnbondingNeverEligible: An unbonding oracle is NEVER eligible for committee selection.
\*   4. EpochBoundAttestation:  An attestation with mismatched committee_epoch NEVER verifies.
\*
\* Used by running nodes: only GreenAttestation::verify(); the bond and slash registry is library code.
\* UnbondingNeverEligible is not checked.

EXTENDS Naturals

CONSTANTS
  GuardDuplicateBond,    \* TRUE (fixed): bond() rejects already-registered/slashed/unbonding oracle
  GuardDuplicateUnbond,  \* TRUE (fixed): begin_unbond() rejects already-unbonding oracle
  EnforceEpochMatch,     \* TRUE (fixed): GreenAttestation::verify() checks attestation.epoch = committee.epoch
  MinBond,               \* minimum required bond (e.g. 10)
  SlashUnit,             \* slash penalty per offense (e.g. 4)
  MaxHeight              \* finite block height bound (e.g. 4)

VARIABLES
  registered,      \* oracle exists in registry
  bond,            \* current bonded amount
  slashed,         \* cumulative slashed amount
  maxSlashedSeen,  \* ghost watermark: highest slashed ever observed
  unbondingAt,     \* 0 = not unbonding, >0 = block height unbonding began
  firstUnbondAt,   \* ghost: first non-zero unbonding height recorded
  height,          \* current chain height
  badEpochAccepted \* TRUE if an attestation with wrong committee_epoch was ever accepted

vars == <<registered, bond, slashed, maxSlashedSeen, unbondingAt, firstUnbondAt, height, badEpochAccepted>>

Init ==
  /\ registered = FALSE
  /\ bond = 0
  /\ slashed = 0
  /\ maxSlashedSeen = 0
  /\ unbondingAt = 0
  /\ firstUnbondAt = 0
  /\ height = 1
  /\ badEpochAccepted = FALSE

\* OracleRegistry::bond(stake)
BondOracle ==
  /\ (GuardDuplicateBond => ~registered)
  /\ registered' = TRUE
  /\ bond' = MinBond
  /\ slashed' = 0
  /\ unbondingAt' = 0
  /\ UNCHANGED <<maxSlashedSeen, firstUnbondAt, height, badEpochAccepted>>

\* OracleRegistry::begin_unbond(oracle_id, height)
BeginUnbond ==
  /\ registered
  /\ (GuardDuplicateUnbond => unbondingAt = 0)
  /\ unbondingAt' = height
  /\ firstUnbondAt' = IF firstUnbondAt = 0 THEN height ELSE firstUnbondAt
  /\ UNCHANGED <<registered, bond, slashed, maxSlashedSeen, height, badEpochAccepted>>

\* OracleRegistry::slash(oracle_id, SlashUnit)
SlashOracle ==
  /\ registered
  /\ bond > 0
  /\ LET deducted == IF bond >= SlashUnit THEN SlashUnit ELSE bond
     IN /\ bond' = bond - deducted
        /\ slashed' = slashed + deducted
        /\ maxSlashedSeen' = IF slashed + deducted > maxSlashedSeen
                               THEN slashed + deducted
                               ELSE maxSlashedSeen
  /\ UNCHANGED <<registered, unbondingAt, firstUnbondAt, height, badEpochAccepted>>

\* GreenAttestation::verify() invoked with a stale epoch (attEpoch /= committeeEpoch)
VerifyMismatchedEpoch ==
  /\ ~EnforceEpochMatch
  /\ badEpochAccepted' = TRUE
  /\ UNCHANGED <<registered, bond, slashed, maxSlashedSeen, unbondingAt, firstUnbondAt, height>>

AdvanceHeight ==
  /\ height < MaxHeight
  /\ height' = height + 1
  /\ UNCHANGED <<registered, bond, slashed, maxSlashedSeen, unbondingAt, firstUnbondAt, badEpochAccepted>>

Next ==
  \/ BondOracle
  \/ BeginUnbond
  \/ SlashOracle
  \/ VerifyMismatchedEpoch
  \/ AdvanceHeight

Spec == Init /\ [][Next]_vars

TypeOK ==
  /\ registered \in BOOLEAN
  /\ bond \in 0..MinBond
  /\ slashed \in 0..MinBond
  /\ maxSlashedSeen \in 0..MinBond
  /\ unbondingAt \in 0..MaxHeight
  /\ firstUnbondAt \in 0..MaxHeight
  /\ height \in 1..MaxHeight
  /\ badEpochAccepted \in BOOLEAN

SlashHistoryMonotonic == slashed >= maxSlashedSeen

UnbondingImmutable == (firstUnbondAt > 0) => (unbondingAt = firstUnbondAt)

EpochBoundAttestation == ~badEpochAccepted
====
