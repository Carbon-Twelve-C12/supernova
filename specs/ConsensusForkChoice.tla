---- MODULE ConsensusForkChoice ----
\* Formal specification of Supernova SHA3-512 cumulative-work fork choice,
\* checkpoint reorg bounds, difficulty clamping, and MTP timestamp monotonicity.
\*
\* This models the checkpoint and fork-choice library in supernova-core. The rule by which a
\* running node picks its chain is in node/src/storage/persistence.rs and is modelled in
\* MostWorkReorg.tla: most work wins, without any limit on the depth of a reorg.
\*
\* Rust sources:
\*   supernova-core/src/consensus/secure_fork_resolution.rs
\*     - SecureForkResolver::compare_chains()     -> MineBranchA / MineBranchB / SelectCanonical
\*     - SecureForkResolver::validate_fork_depth() -> ReorgAttempt
\*   supernova-core/src/consensus/difficulty.rs
\*     - calculate_next_difficulty()              -> AdjustDifficulty
\*   supernova-core/src/consensus/timestamp_validation.rs
\*     - TimestampValidator::validate_timestamp() -> ValidateTimestamp
\*
\* Promises:
\*   1. HeaviestWorkWins:       Canonical chain always has maximal cumulative SHA3-512 work
\*                              (never prefers a lighter chain with higher block count).
\*   2. NoUnboundedReorg:       Reorgs deeper than checkpoint finality depth are rejected.
\*   3. DifficultyWithinBounds: Difficulty adjustment stays clamped in [1, 4].
\*   4. TimestampsMonotonicMTP: Accepted block timestamps strictly exceed Median-Time-Past.
\*
\* Used by running nodes: no.
\* See the note above. NoUnboundedReorg in particular does not hold for running nodes.

EXTENDS Naturals

CONSTANTS
  UseHeaviestWork,          \* TRUE (fixed): fork choice compares cumulative work, not height
  EnforceCheckpointDepth,   \* TRUE (fixed): reject reorgs past finalized checkpoint
  ClampDifficultyAdjustment,\* TRUE (fixed): clamp retarget factor within [1, 4]
  EnforceMtpTimestamp       \* TRUE (fixed): require new timestamp > tipTime

VARIABLES
  canonTip,          \* "A" | "B"
  heightA,           \* 0..4
  heightB,           \* 0..4
  workA,             \* 0..8  (scaled cumulative SHA3-512 work)
  workB,             \* 0..8
  checkpointHeight,  \* 0..2
  difficulty,        \* 1..5  (valid range: 1..4)
  tipTime,           \* 0..4
  reorgViolated,     \* TRUE if a reorg past finalized checkpoint was accepted
  mtpViolated        \* TRUE if a timestamp <= MTP was accepted

vars == <<canonTip, heightA, heightB, workA, workB, checkpointHeight,
          difficulty, tipTime, reorgViolated, mtpViolated>>

Init ==
  /\ canonTip = "A"
  /\ heightA = 1
  /\ heightB = 0
  /\ workA = 2
  /\ workB = 0
  /\ checkpointHeight = 0
  /\ difficulty = 2
  /\ tipTime = 1
  /\ reorgViolated = FALSE
  /\ mtpViolated = FALSE

\* Extend canonical or competing branch A with high-difficulty SHA3-512 block (+2 work)
MineBranchA ==
  /\ heightA < 3
  /\ workA <= 6
  /\ heightA' = heightA + 1
  /\ workA' = workA + 2
  /\ canonTip' =
       IF UseHeaviestWork THEN
         IF (workA + 2) >= workB THEN "A" ELSE "B"
       ELSE
         IF (heightA + 1) >= heightB THEN "A" ELSE "B"
  /\ UNCHANGED <<heightB, workB, checkpointHeight, difficulty, tipTime, reorgViolated, mtpViolated>>

\* Competing branch B mines low-difficulty blocks (+1 work each) so heightB can exceed heightA
\* while workB < workA — directly testing longest-height vs heaviest-work safety.
MineBranchB ==
  /\ heightB < 4
  /\ workB <= 7
  /\ heightB' = heightB + 1
  /\ workB' = workB + 1
  /\ canonTip' =
       IF UseHeaviestWork THEN
         IF workB + 1 > workA THEN "B" ELSE "A"
       ELSE
         IF heightB + 1 > heightA THEN "B" ELSE "A"
  /\ UNCHANGED <<heightA, workA, checkpointHeight, difficulty, tipTime, reorgViolated, mtpViolated>>

\* Advance finalized checkpoint on canonical chain A
AdvanceCheckpoint ==
  /\ canonTip = "A"
  /\ checkpointHeight < heightA
  /\ checkpointHeight < 2
  /\ checkpointHeight' = checkpointHeight + 1
  /\ UNCHANGED <<canonTip, heightA, heightB, workA, workB, difficulty, tipTime, reorgViolated, mtpViolated>>

\* Attempt a deep reorg beneath finalized checkpointHeight
DeepReorgAttempt ==
  /\ checkpointHeight > 0
  /\ IF EnforceCheckpointDepth
       THEN UNCHANGED vars
       ELSE /\ reorgViolated' = TRUE
            /\ UNCHANGED <<canonTip, heightA, heightB, workA, workB, checkpointHeight,
                           difficulty, tipTime, mtpViolated>>

\* Retarget difficulty after an anomalous block-time window
AdjustDifficultyUp ==
  /\ difficulty < 5
  /\ difficulty' = IF ClampDifficultyAdjustment
                     THEN IF difficulty < 4 THEN difficulty + 1 ELSE 4
                     ELSE difficulty + 1
  /\ UNCHANGED <<canonTip, heightA, heightB, workA, workB, checkpointHeight,
                 tipTime, reorgViolated, mtpViolated>>

\* Validate an incoming block timestamp against MTP (tipTime)
AcceptValidTimestamp ==
  /\ tipTime < 4
  /\ tipTime' = tipTime + 1
  /\ UNCHANGED <<canonTip, heightA, heightB, workA, workB, checkpointHeight,
                 difficulty, reorgViolated, mtpViolated>>

RejectOrAcceptStaleTimestamp ==
  /\ IF EnforceMtpTimestamp
       THEN UNCHANGED vars
       ELSE /\ mtpViolated' = TRUE
            /\ UNCHANGED <<canonTip, heightA, heightB, workA, workB, checkpointHeight,
                           difficulty, tipTime, reorgViolated>>

Next ==
  \/ MineBranchA
  \/ MineBranchB
  \/ AdvanceCheckpoint
  \/ DeepReorgAttempt
  \/ AdjustDifficultyUp
  \/ AcceptValidTimestamp
  \/ RejectOrAcceptStaleTimestamp

Spec == Init /\ [][Next]_vars

TypeOK ==
  /\ canonTip \in {"A", "B"}
  /\ heightA \in 0..4
  /\ heightB \in 0..4
  /\ workA \in 0..8
  /\ workB \in 0..8
  /\ checkpointHeight \in 0..2
  /\ difficulty \in 1..5
  /\ tipTime \in 0..4
  /\ reorgViolated \in BOOLEAN
  /\ mtpViolated \in BOOLEAN

HeaviestWorkWins ==
  /\ (canonTip = "A" => workA >= workB)
  /\ (canonTip = "B" => workB >= workA)

NoUnboundedReorg == ~reorgViolated

DifficultyWithinBounds == difficulty >= 1 /\ difficulty <= 4

TimestampsMonotonicMTP == ~mtpViolated
====
