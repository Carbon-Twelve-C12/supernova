---- MODULE NodeShutdownAndMEV ----
\* Formal specification of Node ShutdownCoordinator & MEVProtection Commit-Reveal lifecycles.
\*
\* Rust sources:
\*   node/src/shutdown.rs
\*     - ShutdownCoordinator::new()      -> Init
\*     - ShutdownCoordinator::shutdown() -> StartShutdown / AdvancePhase / FailShutdown
\*   node/src/mempool/mev_protection.rs
\*     - MEVProtection::submit_commitment() -> CommitTx
\*     - MEVProtection::reveal_transaction()-> EarlyRevealAttempt / ValidReveal
\*
\* Promises:
\*   1. ShutdownPhaseMonotonic: Shutdown phase NEVER regresses (e.g. Flushing -> Preparing).
\*   2. EarlyRevealPreservesCommitment: Attempting reveal before min_wait NEVER deletes commitment.
\*   3. NoDoubleShutdown: Once shutdown starts, concurrent shutdown() cannot reset phase.
\*
\* Used by running nodes: ShutdownCoordinator yes; MEVProtection no, because no node uses its pool
\* (SecureTransactionPool).
\* NoDoubleShutdown is not checked on its own; it follows from ShutdownPhaseMonotonic.

EXTENDS Naturals

CONSTANTS
  GuardShutdownReentry,    \* TRUE (fixed): reject re-entrant shutdown() once active
  PreserveOnEarlyReveal,   \* TRUE (fixed): validate min_wait BEFORE removing commitment
  MinRevealWait,           \* minimum ticks before reveal allowed (e.g. 2)
  MaxTick                  \* discrete time bound (e.g. 3)

VARIABLES
  shutdownPhase,   \* "Running" | "Preparing" | "Stopping" | "Flushing" | "Complete" | "Failed"
  phaseRegressed,  \* TRUE if shutdownPhase ever moved backwards
  mevState,        \* "Empty" | "Committed" | "Revealed" | "LostEarly"
  commitTime,      \* tick when committed
  tick             \* current discrete clock

vars == <<shutdownPhase, phaseRegressed, mevState, commitTime, tick>>

PhaseRank(p) ==
  CASE p = "Running"   -> 0
    [] p = "Preparing" -> 1
    [] p = "Stopping"  -> 2
    [] p = "Flushing"  -> 3
    [] p = "Complete"  -> 4
    [] p = "Failed"    -> 4

Init ==
  /\ shutdownPhase = "Running"
  /\ phaseRegressed = FALSE
  /\ mevState = "Empty"
  /\ commitTime = 0
  /\ tick = 0

\* ShutdownCoordinator::shutdown() entry
StartShutdown ==
  /\ (GuardShutdownReentry => shutdownPhase = "Running")
  /\ shutdownPhase' = "Preparing"
  /\ phaseRegressed' = (phaseRegressed \/ (PhaseRank("Preparing") < PhaseRank(shutdownPhase)))
  /\ UNCHANGED <<mevState, commitTime, tick>>

AdvanceToStopping ==
  /\ shutdownPhase = "Preparing"
  /\ shutdownPhase' = "Stopping"
  /\ UNCHANGED <<phaseRegressed, mevState, commitTime, tick>>

AdvanceToFlushing ==
  /\ shutdownPhase = "Stopping"
  /\ shutdownPhase' = "Flushing"
  /\ UNCHANGED <<phaseRegressed, mevState, commitTime, tick>>

CompleteShutdown ==
  /\ shutdownPhase = "Flushing"
  /\ shutdownPhase' = "Complete"
  /\ UNCHANGED <<phaseRegressed, mevState, commitTime, tick>>

\* MEVProtection::submit_commitment()
CommitTx ==
  /\ mevState = "Empty"
  /\ mevState' = "Committed"
  /\ commitTime' = tick
  /\ UNCHANGED <<shutdownPhase, phaseRegressed, tick>>

\* MEVProtection::reveal_transaction() attempted before MinRevealWait
EarlyRevealAttempt ==
  /\ mevState = "Committed"
  /\ tick < commitTime + MinRevealWait
  /\ mevState' = IF PreserveOnEarlyReveal THEN "Committed" ELSE "LostEarly"
  /\ UNCHANGED <<shutdownPhase, phaseRegressed, commitTime, tick>>

\* MEVProtection::reveal_transaction() after MinRevealWait
ValidReveal ==
  /\ mevState = "Committed"
  /\ tick >= commitTime + MinRevealWait
  /\ mevState' = "Revealed"
  /\ UNCHANGED <<shutdownPhase, phaseRegressed, commitTime, tick>>

AdvanceTick ==
  /\ tick < MaxTick
  /\ tick' = tick + 1
  /\ UNCHANGED <<shutdownPhase, phaseRegressed, mevState, commitTime>>

Next ==
  \/ StartShutdown
  \/ AdvanceToStopping
  \/ AdvanceToFlushing
  \/ CompleteShutdown
  \/ CommitTx
  \/ EarlyRevealAttempt
  \/ ValidReveal
  \/ AdvanceTick

Spec == Init /\ [][Next]_vars

TypeOK ==
  /\ shutdownPhase \in {"Running", "Preparing", "Stopping", "Flushing", "Complete", "Failed"}
  /\ phaseRegressed \in BOOLEAN
  /\ mevState \in {"Empty", "Committed", "Revealed", "LostEarly"}
  /\ commitTime \in 0..MaxTick
  /\ tick \in 0..MaxTick

ShutdownPhaseMonotonic == ~phaseRegressed

EarlyRevealPreservesCommitment == mevState /= "LostEarly"
====
