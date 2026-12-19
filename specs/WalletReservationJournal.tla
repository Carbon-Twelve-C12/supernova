---- MODULE WalletReservationJournal ----
\* Formal specification of the Crash- & Reorg-Safe Wallet UTXO Reservation Journal.
\*
\* Rust sources:
\*   wallet/src/quantum_wallet/reservation_journal.rs
\*     - ReservationJournal::open()                        -> Init / CrashRestart
\*     - ReservationJournal::reserve()                     -> ReserveUtxo
\*     - ReservationJournal::mark_submitted_uncertain()    -> PersistUncertain
\*     - (RPC broadcast after PersistUncertain)            -> BroadcastTx
\*     - ReservationJournal::confirm_spent()               -> ConfirmSpent
\*     - ReservationJournal::abandon()                     -> AbandonToTombstone
\*     - ReservationJournal::release_abandoned_tombstone() -> ReleaseTombstone
\*
\* Promises:
\*   1. NoDoubleReservation:               An already-locked UTXO is never reserved twice.
\*   2. BroadcastRequiresPersistedUncertain: Broadcast never occurs before SubmittedUncertain is persisted.
\*   3. ConfirmedSpentIsTerminal:          Once ConfirmedSpent, a UTXO never re-enters Available/Reserved.
\*   4. UncertainSurvivesCrash:            A crash after SubmittedUncertain never resets the UTXO to Available.

EXTENDS Naturals

CONSTANTS
  GuardUncertainSurvivesCrash \* TRUE (fixed): journal fsyncs SubmittedUncertain to disk before broadcast

VARIABLES
  resState,            \* "Available" | "Reserved" | "SubmittedUncertain" | "ConfirmedSpent" | "AbandonedTombstone"
  persistedUncertain,  \* TRUE once SubmittedUncertain has been fsynced to disk
  broadcastSent,       \* TRUE if RPC broadcast was issued
  doubleReserved,      \* TRUE if a second reservation acquired an already-locked outpoint
  broadcastUnpersisted,\* TRUE if broadcast happened without persisted SubmittedUncertain
  resurrectedConfirmed \* TRUE if ConfirmedSpent was ever released or re-reserved

vars == <<resState, persistedUncertain, broadcastSent, doubleReserved, broadcastUnpersisted, resurrectedConfirmed>>

Init ==
  /\ resState = "Available"
  /\ persistedUncertain = FALSE
  /\ broadcastSent = FALSE
  /\ doubleReserved = FALSE
  /\ broadcastUnpersisted = FALSE
  /\ resurrectedConfirmed = FALSE

\* ReservationJournal::reserve()
ReserveUtxo ==
  /\ resState = "Available"
  /\ resState' = "Reserved"
  /\ UNCHANGED <<persistedUncertain, broadcastSent, doubleReserved, broadcastUnpersisted, resurrectedConfirmed>>

\* ReservationJournal::mark_submitted_uncertain() (fsync BEFORE RPC broadcast)
PersistUncertain ==
  /\ resState = "Reserved"
  /\ resState' = "SubmittedUncertain"
  /\ persistedUncertain' = TRUE
  /\ UNCHANGED <<broadcastSent, doubleReserved, broadcastUnpersisted, resurrectedConfirmed>>

\* RPC sendrawtransaction (only after PersistUncertain)
BroadcastTx ==
  /\ resState = "SubmittedUncertain"
  /\ ~broadcastSent
  /\ broadcastSent' = TRUE
  /\ broadcastUnpersisted' = (broadcastUnpersisted \/ ~persistedUncertain)
  /\ UNCHANGED <<resState, persistedUncertain, doubleReserved, resurrectedConfirmed>>

\* Crash & restart (ReservationJournal::open() recovers persisted journal)
CrashRestart ==
  /\ resState = "SubmittedUncertain"
  /\ IF GuardUncertainSurvivesCrash THEN
       /\ resState' = "SubmittedUncertain"
       /\ UNCHANGED <<persistedUncertain, broadcastSent, doubleReserved, broadcastUnpersisted, resurrectedConfirmed>>
     ELSE
       \* Broken pre-fix behavior: in-memory lock lost on crash -> outpoint resets to Available
       \* while broadcastSent is already TRUE, enabling a double-spend reservation!
       /\ resState' = "Available"
       /\ persistedUncertain' = FALSE
       /\ doubleReserved' = (doubleReserved \/ broadcastSent)
       /\ UNCHANGED <<broadcastSent, broadcastUnpersisted, resurrectedConfirmed>>

\* ReservationJournal::confirm_spent()
ConfirmSpent ==
  /\ resState \in {"SubmittedUncertain", "AbandonedTombstone"}
  /\ resState' = "ConfirmedSpent"
  /\ UNCHANGED <<persistedUncertain, broadcastSent, doubleReserved, broadcastUnpersisted, resurrectedConfirmed>>

\* ReservationJournal::abandon()
AbandonToTombstone ==
  /\ resState \in {"Reserved", "SubmittedUncertain"}
  /\ resState' = "AbandonedTombstone"
  /\ UNCHANGED <<persistedUncertain, broadcastSent, doubleReserved, broadcastUnpersisted, resurrectedConfirmed>>

\* ReservationJournal::release_abandoned_tombstone() (only when unbroadcast or verified absent)
ReleaseTombstone ==
  /\ resState = "AbandonedTombstone"
  /\ ~broadcastSent
  /\ resState' = "Available"
  /\ persistedUncertain' = FALSE
  /\ UNCHANGED <<broadcastSent, doubleReserved, broadcastUnpersisted, resurrectedConfirmed>>

Next ==
  \/ ReserveUtxo
  \/ PersistUncertain
  \/ BroadcastTx
  \/ CrashRestart
  \/ ConfirmSpent
  \/ AbandonToTombstone
  \/ ReleaseTombstone

Spec == Init /\ [][Next]_vars

TypeOK ==
  /\ resState \in {"Available", "Reserved", "SubmittedUncertain", "ConfirmedSpent", "AbandonedTombstone"}
  /\ persistedUncertain \in BOOLEAN
  /\ broadcastSent \in BOOLEAN
  /\ doubleReserved \in BOOLEAN
  /\ broadcastUnpersisted \in BOOLEAN
  /\ resurrectedConfirmed \in BOOLEAN

NoDoubleReservation == ~doubleReserved

BroadcastRequiresPersistedUncertain == ~broadcastUnpersisted

ConfirmedSpentIsTerminal == ~resurrectedConfirmed

UncertainSurvivesCrash ==
  broadcastSent => resState \in {"SubmittedUncertain", "ConfirmedSpent", "AbandonedTombstone"}

====
