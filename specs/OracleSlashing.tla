---- MODULE OracleSlashing ----
\* Formal specification of Oracle Slashing Proposal lifecycle in Supernova.
\*
\* Rust source:
\*   supernova-core/src/environmental/oracle_registry.rs
\*     - propose_slash()   -> Propose
\*     - contest_slash()   -> Contest
\*     - clock advance     -> AdvanceClock
\*     - execute_slash()   -> ExecuteSlash / OverturnSlash
\*
\* Promises:
\*   1. SlashedAtMostOnce:     A slashing proposal deducts oracle stake at most once.
\*   2. NeverSlashedBeforeGrace: No slash executes before the contest grace period expires.
\*   3. OverturnedNeverSlashes:  An overturned proposal never deducts stake.
\*   4. NoContestAfterFinal:   A finalized (Executed/Overturned) proposal cannot be contested.
\*   5. EventuallyResolvable:  Every proposed slash can eventually reach a terminal state.
\*
\* Used by running nodes: no.
\* The environmental oracle registry is library code that the node does not call.
\* NoContestAfterFinal and EventuallyResolvable are not checked.

EXTENDS Naturals

CONSTANTS
  EnforceExecutedGuard, \* TRUE (fixed): reject execute_slash/contest_slash once terminal
  EnforceGracePeriod,   \* TRUE (fixed): require now >= graceEnd even if uncontested
  GracePeriod,          \* ticks before a proposal may execute (e.g. 2)
  MaxTime,              \* upper bound on discrete clock (e.g. 4)
  InitialStake,         \* oracle's starting stake (e.g. 100)
  SlashAmount           \* stake deducted on slash (e.g. 25)

VARIABLES
  phase,       \* "None" | "Pending" | "Contested" | "Executed" | "Overturned"
  now,         \* current discrete timestamp
  graceEnd,    \* timestamp when grace period expires
  upholdVotes, \* count of votes upholding the slash
  rejectVotes, \* count of votes rejecting (overturning) the slash
  stake,       \* remaining oracle stake
  slashCount,  \* number of times stake was deducted for this proposal
  slashedEarly \* TRUE if stake was ever deducted while now < graceEnd

vars == <<phase, now, graceEnd, upholdVotes, rejectVotes, stake, slashCount, slashedEarly>>

Terminal == phase \in {"Executed", "Overturned"}

Init ==
  /\ phase = "None"
  /\ now = 0
  /\ graceEnd = 0
  /\ upholdVotes = 0
  /\ rejectVotes = 0
  /\ stake = InitialStake
  /\ slashCount = 0
  /\ slashedEarly = FALSE

\* OracleRegistry::propose_slash()
Propose ==
  /\ phase = "None"
  /\ phase' = "Pending"
  /\ graceEnd' = now + GracePeriod
  /\ UNCHANGED <<now, upholdVotes, rejectVotes, stake, slashCount, slashedEarly>>

\* OracleRegistry::contest_slash(..., uphold_slash = TRUE)
ContestUphold ==
  /\ phase \in {"Pending", "Contested", "Executed", "Overturned"}
  /\ (EnforceExecutedGuard => ~Terminal)
  /\ now <= graceEnd
  /\ upholdVotes < 2
  /\ phase' = IF Terminal THEN phase ELSE "Contested"
  /\ upholdVotes' = upholdVotes + 1
  /\ UNCHANGED <<now, graceEnd, rejectVotes, stake, slashCount, slashedEarly>>

\* OracleRegistry::contest_slash(..., uphold_slash = FALSE)
ContestReject ==
  /\ phase \in {"Pending", "Contested", "Executed", "Overturned"}
  /\ (EnforceExecutedGuard => ~Terminal)
  /\ now <= graceEnd
  /\ rejectVotes < 2
  /\ phase' = IF Terminal THEN phase ELSE "Contested"
  /\ rejectVotes' = rejectVotes + 1
  /\ UNCHANGED <<now, graceEnd, upholdVotes, stake, slashCount, slashedEarly>>

\* Wall clock progresses one tick
AdvanceClock ==
  /\ now < MaxTime
  /\ now' = now + 1
  /\ UNCHANGED <<phase, graceEnd, upholdVotes, rejectVotes, stake, slashCount, slashedEarly>>

\* OracleRegistry::execute_slash()
\* Note: In the broken pre-fix code (EnforceGracePeriod = FALSE), execute_slash only
\* checked `now < graceEnd && !contest_votes.is_empty()`, allowing uncontested slashes
\* to execute immediately before graceEnd; and with EnforceExecutedGuard = FALSE,
\* `proposal.executed` was never checked so repeated calls double-slashed!
ExecuteSlash ==
  /\ phase /= "None"
  /\ (EnforceExecutedGuard => ~Terminal)
  /\ IF EnforceGracePeriod
       THEN now >= graceEnd
       ELSE (now >= graceEnd \/ (upholdVotes + rejectVotes = 0))
  /\ slashCount < 3 \* finite bound when broken model double-slashes
  /\ LET total == upholdVotes + rejectVotes
         overturned == (phase = "Contested" /\ total > 0 /\ (upholdVotes * 2 < total))
     IN IF overturned
          THEN /\ phase' = "Overturned"
               /\ UNCHANGED <<now, graceEnd, upholdVotes, rejectVotes, stake, slashCount, slashedEarly>>
          ELSE /\ phase' = "Executed"
               /\ stake' = IF stake >= SlashAmount THEN stake - SlashAmount ELSE 0
               /\ slashCount' = slashCount + 1
               /\ slashedEarly' = (slashedEarly \/ (now < graceEnd))
               /\ UNCHANGED <<now, graceEnd, upholdVotes, rejectVotes>>

Next == Propose \/ ContestUphold \/ ContestReject \/ AdvanceClock \/ ExecuteSlash

Spec == Init /\ [][Next]_vars

TypeOK ==
  /\ phase \in {"None", "Pending", "Contested", "Executed", "Overturned"}
  /\ now \in 0..MaxTime
  /\ graceEnd \in 0..(MaxTime + GracePeriod)
  /\ upholdVotes \in 0..2
  /\ rejectVotes \in 0..2
  /\ stake \in 0..InitialStake
  /\ slashCount \in 0..3
  /\ slashedEarly \in BOOLEAN

SlashedAtMostOnce == slashCount <= 1

NeverSlashedBeforeGrace == ~slashedEarly

OverturnedNeverSlashes == (phase = "Overturned") => (slashCount = 0 /\ stake = InitialStake)

StakeAccountingConsistent ==
  stake = IF InitialStake >= slashCount * SlashAmount
            THEN InitialStake - slashCount * SlashAmount
            ELSE 0
====
