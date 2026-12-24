---- MODULE WalletReservationJournal ----
\* Formal specification of the crash- and reorg-safe journal of wallet coins used by a payment.
\*
\* Rust sources:
\*   wallet/src/quantum_wallet/reservation_journal.rs
\*     - reserve()                  -> ReserveUtxo
\*     - mark_submitted_uncertain() -> PersistUncertain, PersistFails
\*     - confirm_spent_by_outpoint() -> ConfirmSpent
\*     - abandon()                  -> AbandonToTombstone
\*     - release_abandoned_tombstone() -> ReleaseTombstone
\*     - open()                     -> CrashRestart
\*   node/src/wallet_manager.rs
\*     - submit_transaction_to_mempool() -> all of the above in order, then BroadcastTx
\*     - rebroadcast_unconfirmed()       -> BroadcastTx again; frees what was never sent
\*
\* One coin and its payment. Of the writes that can fail, only the one right before sending is
\* modelled. A payment that can never confirm, because another of its inputs is gone, keeps its
\* coins locked: nothing here promises that a locked coin becomes free again.
\*
\* Promises:
\*   1. NoDoubleReservation:               A coin of a payment that was sent is never reserved again.
\*   2. BroadcastRequiresPersistedUncertain: Nothing is sent before SubmittedUncertain is on disk.
\*   3. ConfirmedSpentIsTerminal:          Once ConfirmedSpent, a coin is never released, also
\*                                         not after a reorg.
\*   4. UncertainSurvivesCrash:            The coin of a sent payment stays locked on disk.

EXTENDS Naturals

CONSTANTS
  GuardUncertainSurvivesCrash, \* TRUE (fixed): the journal is on disk, not only in memory
  UndoFailedWrite,             \* TRUE (fixed): memory never runs ahead of a failed write
  KeepConfirmed                \* TRUE (fixed): ConfirmedSpent is terminal

VARIABLES
  resState,            \* state in memory: "Available" | "Reserved" | "SubmittedUncertain"
                       \*                  | "ConfirmedSpent" | "AbandonedTombstone"
  diskState,           \* state on disk
  broadcastSent,       \* the payment was sent to the network
  doubleReserved,      \* the coin was reserved again after that
  broadcastUnpersisted,\* the payment was sent while the disk did not say so
  resurrectedConfirmed \* the coin was released after a confirmation

vars == <<resState, diskState, broadcastSent, doubleReserved, broadcastUnpersisted, resurrectedConfirmed>>

Init ==
  /\ resState = "Available"
  /\ diskState = "Available"
  /\ broadcastSent = FALSE
  /\ doubleReserved = FALSE
  /\ broadcastUnpersisted = FALSE
  /\ resurrectedConfirmed = FALSE

Write(state) == resState' = state /\ diskState' = state

ReserveUtxo ==
  /\ resState = "Available"
  /\ Write("Reserved")
  /\ doubleReserved' = (doubleReserved \/ broadcastSent)
  /\ UNCHANGED <<broadcastSent, broadcastUnpersisted, resurrectedConfirmed>>

PersistUncertain ==
  /\ resState = "Reserved"
  /\ Write("SubmittedUncertain")
  /\ UNCHANGED <<broadcastSent, doubleReserved, broadcastUnpersisted, resurrectedConfirmed>>

\* The disk is full, for example. The caller reports an error and does not send.
PersistFails ==
  /\ resState = "Reserved"
  /\ resState' = IF UndoFailedWrite THEN "Reserved" ELSE "SubmittedUncertain"
  /\ UNCHANGED <<diskState, broadcastSent, doubleReserved, broadcastUnpersisted, resurrectedConfirmed>>

\* First sending and every repetition. A confirmed payment is sent again for a while, because a
\* reorg can undo the confirmation.
BroadcastTx ==
  /\ resState \in {"SubmittedUncertain", "ConfirmedSpent"}
  /\ broadcastSent' = TRUE
  /\ broadcastUnpersisted' =
       (broadcastUnpersisted \/ diskState \notin {"SubmittedUncertain", "ConfirmedSpent"})
  /\ UNCHANGED <<resState, diskState, doubleReserved, resurrectedConfirmed>>

\* Possible in every state. Only what is on disk is left.
CrashRestart ==
  /\ IF GuardUncertainSurvivesCrash
       THEN resState' = diskState /\ UNCHANGED diskState
       ELSE Write("Available")
  /\ UNCHANGED <<broadcastSent, doubleReserved, broadcastUnpersisted, resurrectedConfirmed>>

ConfirmSpent ==
  /\ resState = "SubmittedUncertain"
  /\ broadcastSent
  /\ Write("ConfirmedSpent")
  /\ UNCHANGED <<broadcastSent, doubleReserved, broadcastUnpersisted, resurrectedConfirmed>>

\* The node gives up a payment only if it did not send it: our own mempool refused it, or the
\* node stopped before SubmittedUncertain was on disk.
AbandonToTombstone ==
  /\ \/ resState = "Reserved"
     \/ resState = "SubmittedUncertain" /\ ~broadcastSent
  /\ Write("AbandonedTombstone")
  /\ UNCHANGED <<broadcastSent, doubleReserved, broadcastUnpersisted, resurrectedConfirmed>>

\* Also after a crash between AbandonToTombstone and this step.
ReleaseTombstone ==
  /\ \/ resState = "AbandonedTombstone"
     \/ ~KeepConfirmed /\ resState = "ConfirmedSpent"
  /\ Write("Available")
  /\ resurrectedConfirmed' = (resurrectedConfirmed \/ resState = "ConfirmedSpent")
  /\ UNCHANGED <<broadcastSent, doubleReserved, broadcastUnpersisted>>

Next ==
  \/ ReserveUtxo
  \/ PersistUncertain
  \/ PersistFails
  \/ BroadcastTx
  \/ CrashRestart
  \/ ConfirmSpent
  \/ AbandonToTombstone
  \/ ReleaseTombstone

Spec == Init /\ [][Next]_vars

States == {"Available", "Reserved", "SubmittedUncertain", "ConfirmedSpent", "AbandonedTombstone"}

TypeOK ==
  /\ resState \in States
  /\ diskState \in States
  /\ broadcastSent \in BOOLEAN
  /\ doubleReserved \in BOOLEAN
  /\ broadcastUnpersisted \in BOOLEAN
  /\ resurrectedConfirmed \in BOOLEAN

NoDoubleReservation == ~doubleReserved

BroadcastRequiresPersistedUncertain == ~broadcastUnpersisted

ConfirmedSpentIsTerminal == ~resurrectedConfirmed

UncertainSurvivesCrash ==
  broadcastSent => /\ resState \in {"SubmittedUncertain", "ConfirmedSpent"}
                   /\ diskState \in {"SubmittedUncertain", "ConfirmedSpent"}

====
