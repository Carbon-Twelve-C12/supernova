---- MODULE MinerLifecycle ----
\* Formal specification of Miner Coordinator & MiningWorker lifecycle.
\*
\* Rust sources:
\*   miner/src/mining/worker.rs
\*     - MiningWorker::pause()  -> PauseWorker
\*     - MiningWorker::resume() -> ResumeWorker
\*     - MiningWorker::mine_block() loop -> WorkerStep / WorkerExit
\*   miner/src/mining/coordinator.rs
\*     - Miner::start_mining()  -> StartMining
\*     - Miner::stop_mining()   -> StopMining
\*
\* Promises:
\*   1. NoPauseStopDeadlock: Stopping while paused ALWAYS lets the worker exit (no hang!).
\*   2. CleanRestart:        Restarting after stop clears stop_signal and runs workers.
\*   3. SingleActiveSession: Double-starting never spawns overlapping worker sessions.
\*
\* Used by running nodes: no.
\* The miner program has its own loop in miner/src/main.rs and does not use the coordinator.
\* NoPauseStopDeadlock is checked as StoppingEventuallyExits, CleanRestart as
\* NoStaleStopOnMining.

EXTENDS Naturals

CONSTANTS
  PauseLoopChecksStop, \* TRUE (fixed): pause loop checks stop_signal and exits
  ResetStopOnStart,    \* TRUE (fixed): start_mining resets stop_signal & rejects double-start
  MaxStarts            \* finite bound on start/stop cycles (e.g. 2)

VARIABLES
  coordinator,   \* "Idle" | "Mining" | "Stopping" | "Stopped"
  workerState,   \* "Idle" | "Running" | "Paused" | "Exited"
  stopSignal,    \* AtomicBool stop_signal
  pauseSignal,   \* AtomicBool pause_signal
  activeSessions,\* count of concurrently running sessions (must be <= 1)
  startCount     \* number of StartMining calls

vars == <<coordinator, workerState, stopSignal, pauseSignal, activeSessions, startCount>>

Init ==
  /\ coordinator = "Idle"
  /\ workerState = "Idle"
  /\ stopSignal = FALSE
  /\ pauseSignal = FALSE
  /\ activeSessions = 0
  /\ startCount = 0

\* Miner::start_mining()
StartMining ==
  /\ startCount < MaxStarts
  /\ (ResetStopOnStart => coordinator \in {"Idle", "Stopped"})
  /\ coordinator' = "Mining"
  /\ stopSignal' = IF ResetStopOnStart THEN FALSE ELSE stopSignal
  /\ pauseSignal' = IF ResetStopOnStart THEN FALSE ELSE pauseSignal
  /\ workerState' = IF (IF ResetStopOnStart THEN FALSE ELSE stopSignal)
                      THEN "Exited"
                      ELSE "Running"
  /\ activeSessions' = activeSessions + 1
  /\ startCount' = startCount + 1

\* MiningWorker::pause()
PauseWorker ==
  /\ workerState = "Running"
  /\ pauseSignal' = TRUE
  /\ workerState' = "Paused"
  /\ UNCHANGED <<coordinator, stopSignal, activeSessions, startCount>>

\* MiningWorker::resume()
ResumeWorker ==
  /\ workerState = "Paused"
  /\ pauseSignal' = FALSE
  /\ workerState' = "Running"
  /\ UNCHANGED <<coordinator, stopSignal, activeSessions, startCount>>

\* Miner::stop_mining()
StopMining ==
  /\ coordinator = "Mining"
  /\ stopSignal' = TRUE
  /\ coordinator' = "Stopping"
  /\ UNCHANGED <<workerState, pauseSignal, activeSessions, startCount>>

\* MiningWorker inner loop observes stop_signal and exits
WorkerExit ==
  /\ stopSignal
  /\ workerState \in {"Running", "Paused"}
  /\ (workerState = "Paused" => PauseLoopChecksStop)
  /\ workerState' = "Exited"
  /\ coordinator' = "Stopped"
  /\ activeSessions' = IF activeSessions > 0 THEN activeSessions - 1 ELSE 0
  /\ UNCHANGED <<stopSignal, pauseSignal, startCount>>

Next ==
  \/ StartMining
  \/ PauseWorker
  \/ ResumeWorker
  \/ StopMining
  \/ WorkerExit

Fairness == WF_vars(WorkerExit)

Spec == Init /\ [][Next]_vars /\ Fairness

TypeOK ==
  /\ coordinator \in {"Idle", "Mining", "Stopping", "Stopped"}
  /\ workerState \in {"Idle", "Running", "Paused", "Exited"}
  /\ stopSignal \in BOOLEAN
  /\ pauseSignal \in BOOLEAN
  /\ activeSessions \in 0..MaxStarts
  /\ startCount \in 0..MaxStarts

SingleActiveSession == activeSessions <= 1

NoStaleStopOnMining == (coordinator = "Mining") => ~stopSignal

\* Liveness: whenever StopMining is triggered, the worker eventually exits cleanly!
StoppingEventuallyExits == [](coordinator = "Stopping" => <>(workerState = "Exited"))
====
