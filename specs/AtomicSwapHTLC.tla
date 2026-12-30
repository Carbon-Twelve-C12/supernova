---- MODULE AtomicSwapHTLC ----
\* Formal specification of Cross-Chain Atomic Swap & consensus v4 SHA-256 HTLC lifecycle.
\*
\* Rust sources:
\*   supernova-core/src/types/witness_program.rs
\*     - OutputDescriptor::p2pq_htlc_sha256()                 -> FundHtlc
\*     - OutputDescriptor::verify_v4_htlc_spend_authoritative -> ClaimSwap, RefundSwap
\*   supernova-core/src/atomic_swap/htlc.rs
\*     - SupernovaHTLC::new()          -> Init
\*     - SupernovaHTLC::update_state() -> FundHtlc / ClaimSwap / ExpireHtlc / RefundSwap
\*   supernova-core/src/atomic_swap/monitor.rs
\*     - handle_bitcoin_event() / trigger_supernova_claim()  -> ClaimSwap
\*     - trigger_supernova_refund()                          -> RefundSwap
\*
\* Used by running nodes: yes (v4 SHA-256 HTLC consensus rules in
\* OutputDescriptor::verify_v4_htlc_spend_authoritative & Transaction::verify_authorization_with_heights).
\* Rust conformance trace: specs/traces/AtomicSwapHTLC.v4_consensus.jsonl
\* (verified by witness_program::tests::htlc_v4_spends_take_the_steps_of_the_formal_model).
\*
\* Promises:
\*   1. MutualExclusionOutcome:     A swap/HTLC is NEVER both Claimed and Refunded.
\*   2. HtlcSyncedWithSwap:         SwapSession terminal state always matches HTLC state.
\*   3. ExpiredIsRefundable:        An Expired HTLC can always transition to Refunded (no dead-end).
\*   4. RefundNeverBeforeDelay:     Refund never succeeds before confirmation height + DelayBlocks,
\*                                  whatever confirmation height the witness claims.
\*   5. ClaimRequiresValidPreimage: Claim never succeeds without a SHA-256 preimage matching hashlock.

EXTENDS Naturals

CONSTANTS
  GuardSwapTransitions,   \* TRUE (fixed): terminal swaps cannot transition again
  SyncHtlcOnSwapUpdate,   \* TRUE (fixed): swap state updates also update HTLC state
  AllowExpiredToRefunded, \* TRUE (fixed): HTLCState::Expired -> HTLCState::Refunded allowed
  EnforceTimelock,        \* TRUE (fixed): v4 HTLC refund requires height >= claimedConfirm + DelayBlocks
  UseChainHeight,         \* TRUE (fixed): witness utxo_confirm_height must match UTXO set confirmHeight
  VerifyPreimage          \* TRUE (fixed): v4 HTLC claim requires SHA-256(preimage) == hashlock

VARIABLES
  swapState,           \* "Initializing" | "Funded" | "Claimed" | "Refunded" | "Failed"
  htlcState,           \* "Created" | "Funded" | "Claimed" | "Refunded" | "Expired"
  height,              \* height of the next block in which a spend would confirm
  confirmHeight,       \* height of the block that confirmed the v4 HTLC output (0: none)
  claimed,             \* TRUE if ClaimSwap ever executed on this branch
  refunded,            \* TRUE if RefundSwap ever executed on this branch
  prematureRefund,     \* TRUE if a refund ever succeeded before confirmHeight + DelayBlocks
  badPreimageAccepted  \* TRUE if a claim ever succeeded with an invalid SHA-256 preimage

vars == <<swapState, htlcState, height, confirmHeight, claimed, refunded,
          prematureRefund, badPreimageAccepted>>

DelayBlocks == 2
MaxHeight == 6

Init ==
  /\ swapState = "Initializing"
  /\ htlcState = "Created"
  /\ height = 1
  /\ confirmHeight = 0
  /\ claimed = FALSE
  /\ refunded = FALSE
  /\ prematureRefund = FALSE
  /\ badPreimageAccepted = FALSE

AdvanceBlock ==
  /\ height < MaxHeight
  /\ height' = height + 1
  /\ UNCHANGED <<swapState, htlcState, confirmHeight, claimed, refunded,
                 prematureRefund, badPreimageAccepted>>

\* Confirm the v4 SHA-256 HTLC output in the current block.
FundHtlc ==
  /\ swapState = "Initializing"
  /\ htlcState = "Created"
  /\ height < MaxHeight
  /\ swapState' = "Funded"
  /\ htlcState' = "Funded"
  /\ confirmHeight' = height
  /\ height' = height + 1
  /\ UNCHANGED <<claimed, refunded, prematureRefund, badPreimageAccepted>>

\* A reorg undoes the funding block and any spend of the HTLC output.
Reorg ==
  /\ swapState \in {"Funded", "Claimed", "Refunded"}
  /\ swapState' = "Initializing"
  /\ htlcState' = "Created"
  /\ height' = confirmHeight
  /\ confirmHeight' = 0
  /\ claimed' = FALSE
  /\ refunded' = FALSE
  /\ UNCHANGED <<prematureRefund, badPreimageAccepted>>

ExpireHtlc ==
  /\ swapState = "Funded"
  /\ htlcState = "Funded"
  /\ height >= confirmHeight + DelayBlocks
  /\ htlcState' = "Expired"
  /\ UNCHANGED <<swapState, height, confirmHeight, claimed, refunded,
                 prematureRefund, badPreimageAccepted>>

ClaimSwap(preimageValid) ==
  /\ htlcState = "Funded"
  /\ (GuardSwapTransitions => swapState = "Funded")
  /\ (VerifyPreimage => preimageValid)
  /\ badPreimageAccepted' = (badPreimageAccepted \/ ~preimageValid)
  /\ swapState' = "Claimed"
  /\ htlcState' = IF SyncHtlcOnSwapUpdate THEN "Claimed" ELSE htlcState
  /\ claimed' = TRUE
  /\ UNCHANGED <<height, confirmHeight, refunded, prematureRefund>>

RefundSwap(claimedConfirm) ==
  /\ IF AllowExpiredToRefunded
       THEN htlcState \in {"Funded", "Expired"}
       ELSE htlcState = "Funded"
  /\ (GuardSwapTransitions => swapState = "Funded")
  /\ (UseChainHeight => claimedConfirm = confirmHeight)
  /\ (EnforceTimelock => height >= claimedConfirm + DelayBlocks)
  /\ prematureRefund' = (prematureRefund \/ height < confirmHeight + DelayBlocks)
  /\ swapState' = "Refunded"
  /\ htlcState' = IF SyncHtlcOnSwapUpdate THEN "Refunded" ELSE htlcState
  /\ refunded' = TRUE
  /\ UNCHANGED <<height, confirmHeight, claimed, badPreimageAccepted>>

CancelInit ==
  /\ swapState = "Initializing"
  /\ htlcState = "Created"
  /\ swapState' = "Failed"
  /\ UNCHANGED <<htlcState, height, confirmHeight, claimed, refunded,
                 prematureRefund, badPreimageAccepted>>

Next ==
  \/ AdvanceBlock
  \/ FundHtlc
  \/ Reorg
  \/ ExpireHtlc
  \/ \E preimageValid \in BOOLEAN : ClaimSwap(preimageValid)
  \/ \E claimedConfirm \in 0..MaxHeight : RefundSwap(claimedConfirm)
  \/ CancelInit

Spec == Init /\ [][Next]_vars

TypeOK ==
  /\ swapState \in {"Initializing", "Funded", "Claimed", "Refunded", "Failed"}
  /\ htlcState \in {"Created", "Funded", "Claimed", "Refunded", "Expired"}
  /\ height \in 1..MaxHeight
  /\ confirmHeight \in 0..MaxHeight
  /\ claimed \in BOOLEAN
  /\ refunded \in BOOLEAN
  /\ prematureRefund \in BOOLEAN
  /\ badPreimageAccepted \in BOOLEAN

MutualExclusionOutcome == ~(claimed /\ refunded)

HtlcSyncedWithSwap ==
  /\ (swapState = "Claimed" => htlcState = "Claimed")
  /\ (swapState = "Refunded" => htlcState = "Refunded")

\* Liveness-like safety check: never stuck in Expired without RefundSwap enabled
ExpiredIsRefundable ==
  (htlcState = "Expired" /\ swapState = "Funded") => AllowExpiredToRefunded

RefundNeverBeforeDelay == ~prematureRefund

ClaimRequiresValidPreimage == ~badPreimageAccepted
====
