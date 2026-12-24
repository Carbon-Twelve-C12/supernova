---- MODULE LightningChannel ----
\* Formal specification of Lightning Channel, AtomicChannel mirror, and HTLC lifecycle.
\*
\* Rust sources:
\*   supernova-core/src/lightning/channel.rs
\*     - Channel::new()                       -> Init
\*     - Channel::create_funding_transaction()-> CreateFunding
\*     - Channel::sign_funding()              -> SignFunding
\*     - Channel::activate()                  -> Activate
\*     - Channel::add_htlc()                  -> AddHtlc
\*     - Channel::settle_htlc()               -> SettleHtlc
\*     - Channel::fail_htlc()                 -> FailHtlc
\*     - Channel::initiate_close()            -> InitiateClose
\*     - Channel::complete_close()            -> CompleteClose
\*     - Channel::force_close()               -> ForceClose
\*   supernova-core/src/lightning/atomic_operations.rs
\*     - AtomicChannel::set_state()           -> SyncAtomicState
\*
\* Promises:
\*   1. FundsConserved:       local + remote + pendingHtlcValue = Capacity in every state.
\*   2. NoSplitBrain:         AtomicChannel mirror state always equals inner Channel.state.
\*   3. HtlcOpsOnlyWhenActive: HTLCs are never settled/failed after channel closes.
\*   4. StuckNegotiationEscapable: ClosingNegotiation can always ForceClose (no stuck funds).
\*   5. TerminalStatesFinal:  Closed and ForceClosed never revert to Active.
\*
\* Used by running nodes: only with Lightning switched on (LightningManager).
\* StuckNegotiationEscapable and TerminalStatesFinal are not checked. The code also allows a
\* force close before the channel is active; the model does not cover that.

EXTENDS Naturals

CONSTANTS
  SyncMirrorState,            \* TRUE (fixed): AtomicChannel::set_state updates inner Channel too
  GuardHtlcOpsOnActive,       \* TRUE (fixed): settle_htlc/fail_htlc require Active
  AllowForceCloseFromClosing, \* TRUE (fixed): ClosingNegotiation -> ForceClosed is legal
  Capacity,                   \* total channel capacity (e.g. 10)
  HtlcAmount,                 \* unit HTLC value (e.g. 2)
  MaxPendingHtlcs             \* bound on concurrent HTLCs (e.g. 2)

VARIABLES
  channelState,     \* Channel.state
  mirrorState,      \* AtomicChannel.state mirror
  localBal,         \* local spendable balance
  remoteBal,        \* remote spendable balance
  pendingHtlcs,     \* number of in-flight HTLCs (each worth HtlcAmount)
  htlcSettledClosed \* TRUE if an HTLC was ever settled/failed while channel was Closed/ForceClosed

vars == <<channelState, mirrorState, localBal, remoteBal, pendingHtlcs, htlcSettledClosed>>

States == {"Initializing", "FundingCreated", "FundingSigned", "Active",
           "ClosingNegotiation", "Closed", "ForceClosed"}

TerminalStates == {"Closed", "ForceClosed"}

Init ==
  /\ channelState = "Initializing"
  /\ mirrorState = "Initializing"
  /\ localBal = Capacity
  /\ remoteBal = 0
  /\ pendingHtlcs = 0
  /\ htlcSettledClosed = FALSE

CreateFunding ==
  /\ channelState = "Initializing"
  /\ channelState' = "FundingCreated"
  /\ mirrorState' = "FundingCreated"
  /\ UNCHANGED <<localBal, remoteBal, pendingHtlcs, htlcSettledClosed>>

SignFunding ==
  /\ channelState = "FundingCreated"
  /\ channelState' = "FundingSigned"
  /\ mirrorState' = "FundingSigned"
  /\ UNCHANGED <<localBal, remoteBal, pendingHtlcs, htlcSettledClosed>>

Activate ==
  /\ channelState = "FundingSigned"
  /\ channelState' = "Active"
  /\ mirrorState' = "Active"
  /\ UNCHANGED <<localBal, remoteBal, pendingHtlcs, htlcSettledClosed>>

\* AtomicChannel::set_state() called externally on Active -> ClosingNegotiation
MirrorInitiateClose ==
  /\ mirrorState = "Active"
  /\ pendingHtlcs = 0
  /\ mirrorState' = "ClosingNegotiation"
  /\ channelState' = IF SyncMirrorState THEN "ClosingNegotiation" ELSE channelState
  /\ UNCHANGED <<localBal, remoteBal, pendingHtlcs, htlcSettledClosed>>

AddHtlc ==
  /\ channelState = "Active"
  /\ pendingHtlcs < MaxPendingHtlcs
  /\ localBal >= HtlcAmount
  /\ localBal' = localBal - HtlcAmount
  /\ pendingHtlcs' = pendingHtlcs + 1
  /\ UNCHANGED <<channelState, mirrorState, remoteBal, htlcSettledClosed>>

SettleHtlc ==
  /\ pendingHtlcs > 0
  /\ (GuardHtlcOpsOnActive => channelState = "Active")
  /\ pendingHtlcs' = pendingHtlcs - 1
  /\ remoteBal' = remoteBal + HtlcAmount
  /\ htlcSettledClosed' = (htlcSettledClosed \/ (channelState \in TerminalStates))
  /\ UNCHANGED <<channelState, mirrorState, localBal>>

FailHtlc ==
  /\ pendingHtlcs > 0
  /\ (GuardHtlcOpsOnActive => channelState = "Active")
  /\ pendingHtlcs' = pendingHtlcs - 1
  /\ localBal' = localBal + HtlcAmount
  /\ htlcSettledClosed' = (htlcSettledClosed \/ (channelState \in TerminalStates))
  /\ UNCHANGED <<channelState, mirrorState, remoteBal>>

InitiateClose ==
  /\ channelState = "Active"
  /\ pendingHtlcs = 0
  /\ channelState' = "ClosingNegotiation"
  /\ mirrorState' = "ClosingNegotiation"
  /\ UNCHANGED <<localBal, remoteBal, pendingHtlcs, htlcSettledClosed>>

CompleteClose ==
  /\ channelState = "ClosingNegotiation"
  /\ pendingHtlcs = 0
  /\ channelState' = "Closed"
  /\ mirrorState' = "Closed"
  /\ UNCHANGED <<localBal, remoteBal, pendingHtlcs, htlcSettledClosed>>

ForceClose ==
  /\ IF AllowForceCloseFromClosing
       THEN channelState \in {"Active", "ClosingNegotiation"}
       ELSE channelState = "Active"
  /\ channelState' = "ForceClosed"
  /\ mirrorState' = "ForceClosed"
  /\ UNCHANGED <<localBal, remoteBal, pendingHtlcs, htlcSettledClosed>>

Next ==
  \/ CreateFunding
  \/ SignFunding
  \/ Activate
  \/ MirrorInitiateClose
  \/ AddHtlc
  \/ SettleHtlc
  \/ FailHtlc
  \/ InitiateClose
  \/ CompleteClose
  \/ ForceClose

Spec == Init /\ [][Next]_vars

TypeOK ==
  /\ channelState \in States
  /\ mirrorState \in States
  /\ localBal \in 0..Capacity
  /\ remoteBal \in 0..Capacity
  /\ pendingHtlcs \in 0..MaxPendingHtlcs
  /\ htlcSettledClosed \in BOOLEAN

FundsConserved ==
  localBal + remoteBal + (pendingHtlcs * HtlcAmount) = Capacity

NoSplitBrain == channelState = mirrorState

HtlcOpsOnlyWhenActive == ~htlcSettledClosed

ClosingNegotiationHasNoPendingHtlcs ==
  (channelState = "ClosingNegotiation") => (pendingHtlcs = 0)
====
