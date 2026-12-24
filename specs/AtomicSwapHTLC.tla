---- MODULE AtomicSwapHTLC ----
\* Formal specification of Cross-Chain Atomic Swap & SupernovaHTLC lifecycle.
\*
\* Rust sources:
\*   supernova-core/src/atomic_swap/htlc.rs
\*     - SupernovaHTLC::new()          -> Init
\*     - SupernovaHTLC::update_state() -> FundHtlc / ClaimSwap / ExpireHtlc / RefundSwap
\*   supernova-core/src/atomic_swap/monitor.rs
\*     - handle_bitcoin_event() / trigger_supernova_claim()  -> ClaimSwap
\*     - trigger_supernova_refund()                          -> RefundSwap
\*
\* Promises:
\*   1. MutualExclusionOutcome: A swap is NEVER both Claimed and Refunded.
\*   2. HtlcSyncedWithSwap:     SwapSession terminal state always matches SupernovaHTLC state.
\*   3. ExpiredCanAlwaysRefund: An Expired HTLC can always transition to Refunded (no dead-end).
\*
\* Used by running nodes: no.
\* The atomic swap module is library code that no node or wallet command calls.
\* ExpiredIsRefundable restates a constant. The model claims and refunds funded HTLCs only.
\* The monitor also claims in other states and ignores the refusal of update_state(), so for those
\* HtlcSyncedWithSwap says nothing.

EXTENDS Naturals

CONSTANTS
  GuardSwapTransitions,   \* TRUE (fixed): monitor.rs rejects claim/refund on terminal swaps
  SyncHtlcOnSwapUpdate,   \* TRUE (fixed): swap state updates also update nova_htlc.state
  AllowExpiredToRefunded  \* TRUE (fixed): HTLCState::Expired -> HTLCState::Refunded allowed

VARIABLES
  swapState,   \* "Initializing" | "Funded" | "Claimed" | "Refunded" | "Failed"
  htlcState,   \* "Created" | "Funded" | "Claimed" | "Refunded" | "Expired"
  claimed,     \* TRUE if ClaimSwap ever executed
  refunded     \* TRUE if RefundSwap ever executed

vars == <<swapState, htlcState, claimed, refunded>>

Init ==
  /\ swapState = "Initializing"
  /\ htlcState = "Created"
  /\ claimed = FALSE
  /\ refunded = FALSE

FundHtlc ==
  /\ swapState = "Initializing"
  /\ htlcState = "Created"
  /\ swapState' = "Funded"
  /\ htlcState' = "Funded"
  /\ UNCHANGED <<claimed, refunded>>

ExpireHtlc ==
  /\ swapState = "Funded"
  /\ htlcState = "Funded"
  /\ htlcState' = "Expired"
  /\ UNCHANGED <<swapState, claimed, refunded>>

ClaimSwap ==
  /\ htlcState = "Funded"
  /\ (GuardSwapTransitions => swapState = "Funded")
  /\ swapState' = "Claimed"
  /\ htlcState' = IF SyncHtlcOnSwapUpdate THEN "Claimed" ELSE htlcState
  /\ claimed' = TRUE
  /\ UNCHANGED <<refunded>>

RefundSwap ==
  /\ IF AllowExpiredToRefunded
       THEN htlcState \in {"Funded", "Expired"}
       ELSE htlcState = "Funded"
  /\ (GuardSwapTransitions => swapState = "Funded")
  /\ swapState' = "Refunded"
  /\ htlcState' = IF SyncHtlcOnSwapUpdate THEN "Refunded" ELSE htlcState
  /\ refunded' = TRUE
  /\ UNCHANGED <<claimed>>

CancelInit ==
  /\ swapState = "Initializing"
  /\ htlcState = "Created"
  /\ swapState' = "Failed"
  /\ UNCHANGED <<htlcState, claimed, refunded>>

Next == FundHtlc \/ ExpireHtlc \/ ClaimSwap \/ RefundSwap \/ CancelInit

Spec == Init /\ [][Next]_vars

TypeOK ==
  /\ swapState \in {"Initializing", "Funded", "Claimed", "Refunded", "Failed"}
  /\ htlcState \in {"Created", "Funded", "Claimed", "Refunded", "Expired"}
  /\ claimed \in BOOLEAN
  /\ refunded \in BOOLEAN

MutualExclusionOutcome == ~(claimed /\ refunded)

HtlcSyncedWithSwap ==
  /\ (swapState = "Claimed" => htlcState = "Claimed")
  /\ (swapState = "Refunded" => htlcState = "Refunded")

\* Liveness-like safety check: never stuck in Expired without RefundSwap enabled
ExpiredIsRefundable ==
  (htlcState = "Expired" /\ swapState = "Funded") => AllowExpiredToRefunded
====
