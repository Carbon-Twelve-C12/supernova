---- MODULE MostWorkReorg ----
\* Formal specification of the live fork choice: the valid chain with the most work wins, however
\* far back it splits off, and a reorganization survives crashes and invalid blocks.
\*
\* Rust source: node/src/storage/persistence.rs
\*   - ChainState::process()               -> ReceiveBlock (stores a block of the other branch)
\*   - ChainState::move_tip()              -> Step         (one commit_reorg_step() transaction)
\*   - ChainState::resume_reorganization() -> Step after Restart
\*
\* Branch A is active at first and has LenA blocks above the fork point. Branch B arrives block by
\* block. Every block has one unit of work. Block number `bad` of branch B breaks a rule that can
\* only be checked once its parent is connected (0: none does).
\*
\* Promises:
\*   1. OneBranchActive:         Blocks of both branches are never active together.
\*   2. NoInvalidBlockActive:    A block that breaks a rule is never connected.
\*   3. NeverSettlesOnLessWork:  A node that is left with less work than before knows, also after
\*                               a crash, that it has to go on.
\*   4. MostWorkWins:            A node with nothing left to do is on the valid chain with the
\*                               most work.

EXTENDS Naturals

CONSTANTS
  LenA,            \* Blocks of the branch that is active at first
  MaxB,            \* Most blocks of the other branch
  JournalSteps,    \* TRUE (fixed): each step of a long reorg records on disk what is left to do
  ReturnToOrigin   \* TRUE (fixed): after an invalid block, go back if the origin has more work

VARIABLES
  stored,      \* 0..MaxB  blocks of branch B on disk
  bad,         \* 0..MaxB  first invalid block of branch B, 0 if there is none
  knownBad,    \* the node has found out about `bad`
  tipA,        \* active blocks of branch A
  tipB,        \* active blocks of branch B
  unfinished,  \* a reorg is under way (REORG_JOURNAL_KEY exists)
  up           \* the node is running

vars == <<stored, bad, knownBad, tipA, tipB, unfinished, up>>

Init ==
  /\ stored = 0
  /\ bad \in 0..MaxB
  /\ knownBad = FALSE
  /\ tipA = LenA
  /\ tipB = 0
  /\ unfinished = FALSE
  /\ up = TRUE

\* Blocks of branch B that the node has no reason to refuse yet
Candidate == IF knownBad THEN bad - 1 ELSE stored

GoalIsB == Candidate > LenA \/ ~ReturnToOrigin

\* The node handles blocks one at a time, so it finishes a reorg first. Descendants of a block
\* known to be invalid are refused.
ReceiveBlock ==
  /\ up
  /\ ~unfinished
  /\ Candidate <= tipA + tipB
  /\ ~knownBad
  /\ stored < MaxB
  /\ stored' = stored + 1
  /\ UNCHANGED <<bad, knownBad, tipA, tipB, unfinished, up>>

\* One transaction: the tip, UTXO set and journal change together.
Step ==
  /\ up
  /\ unfinished \/ Candidate > tipA + tipB
  /\ IF GoalIsB THEN
       IF tipA > 0 THEN
         /\ tipA' = tipA - 1
         /\ unfinished' = TRUE
         /\ UNCHANGED <<tipB, knownBad>>
       ELSE IF tipB >= Candidate THEN
         /\ unfinished' = FALSE
         /\ UNCHANGED <<tipA, tipB, knownBad>>
       ELSE IF tipB + 1 = bad THEN
         /\ knownBad' = TRUE
         /\ UNCHANGED <<tipA, tipB, unfinished>>
       ELSE
         /\ tipB' = tipB + 1
         /\ unfinished' = (tipB + 1 < Candidate)
         /\ UNCHANGED <<tipA, knownBad>>
     ELSE
       IF tipB > 0 THEN
         /\ tipB' = tipB - 1
         /\ unfinished' = TRUE
         /\ UNCHANGED <<tipA, knownBad>>
       ELSE
         /\ tipA' = tipA + 1
         /\ unfinished' = (tipA + 1 < LenA)
         /\ UNCHANGED <<tipB, knownBad>>
  /\ UNCHANGED <<stored, bad, up>>

Crash ==
  /\ up
  /\ up' = FALSE
  /\ unfinished' = (unfinished /\ JournalSteps)
  /\ UNCHANGED <<stored, bad, knownBad, tipA, tipB>>

Restart ==
  /\ ~up
  /\ up' = TRUE
  /\ UNCHANGED <<stored, bad, knownBad, tipA, tipB, unfinished>>

Next == ReceiveBlock \/ Step \/ Crash \/ Restart

Spec == Init /\ [][Next]_vars

TypeOK ==
  /\ stored \in 0..MaxB
  /\ bad \in 0..MaxB
  /\ knownBad \in BOOLEAN
  /\ tipA \in 0..LenA
  /\ tipB \in 0..MaxB
  /\ unfinished \in BOOLEAN
  /\ up \in BOOLEAN

OneBranchActive == tipA = 0 \/ tipB = 0

NoInvalidBlockActive == bad # 0 => tipB < bad

NeverSettlesOnLessWork == ~unfinished => tipA + tipB >= LenA

ValidB == IF bad = 0 \/ bad > stored THEN stored ELSE bad - 1

MostWorkWins ==
  (up /\ ~unfinished /\ Candidate <= tipA + tipB)
    => tipA + tipB = (IF ValidB > LenA THEN ValidB ELSE LenA)
====
