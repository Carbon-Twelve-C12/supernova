---- MODULE RecoveryVault ----
\* Formal specification of the consensus rules for spending a v3 Timelocked Recovery Vault.
\*
\* Rust source: supernova-core/src/types/witness_program.rs
\*   - OutputDescriptor::verify_v3_vault_spend_authoritative() -> HotWithdraw, RecoverySweep
\* The confirmation height comes from the node's UTXO set (Confirm, Reorg).
\*
\* The delay counts from the block that confirmed the deposit, not from an attempt to withdraw.
\* There is no "unvaulting" step on the chain, so consensus gives no warning: once a deposit is
\* DelayBlocks old, whoever has the hot key can spend it at once. RecoveryVaultController in the
\* same file has such a step, but no node and no wallet uses it, and it is not modelled here.
\*
\* Promises:
\*   1. HotNeverSpendsBeforeDelay: The hot key never spends a deposit younger than the delay,
\*                                 whatever height the witness claims.
\*   2. MutualExclusionTerminal:   A vault is never both withdrawn and recovered.
\*   3. RecoveryKeyImmutable:      Only the recovery key of the commitment can sweep.
\*   4. TerminalImpliesRecorded:   Terminal states always match their recorded outcome flags.

EXTENDS Naturals

CONSTANTS
  EnforceTimelock,     \* TRUE (fixed): a hot spend requires height >= confirmation + delay
  UseChainHeight,      \* TRUE (fixed): the claimed confirmation height must match the UTXO set
  GuardTerminalState,  \* TRUE (fixed): a spent output cannot be spent again
  BindRecoveryKey      \* TRUE (fixed): both public keys must match the commitment

VARIABLES
  vaultState,          \* "Unconfirmed" | "Vaulted" | "Withdrawn" | "Recovered"
  height,              \* height of the next block, in which a spend would confirm
  confirmHeight,       \* height of the block with the deposit (0: none)
  withdrawn,           \* the hot key has spent the vault
  recovered,           \* the recovery path has spent the vault
  prematureHotWithdraw,\* the hot key has spent it before the delay was over
  recoveryKeyMutated   \* a recovery key other than the committed one was accepted

vars == <<vaultState, height, confirmHeight, withdrawn, recovered,
          prematureHotWithdraw, recoveryKeyMutated>>

DelayBlocks == 2
MaxHeight == 6

Init ==
  /\ vaultState = "Unconfirmed"
  /\ height = 1
  /\ confirmHeight = 0
  /\ withdrawn = FALSE
  /\ recovered = FALSE
  /\ prematureHotWithdraw = FALSE
  /\ recoveryKeyMutated = FALSE

AdvanceBlock ==
  /\ height < MaxHeight
  /\ height' = height + 1
  /\ UNCHANGED <<vaultState, confirmHeight, withdrawn, recovered,
                 prematureHotWithdraw, recoveryKeyMutated>>

\* The next block confirms the deposit.
Confirm ==
  /\ vaultState = "Unconfirmed"
  /\ height < MaxHeight
  /\ vaultState' = "Vaulted"
  /\ confirmHeight' = height
  /\ height' = height + 1
  /\ UNCHANGED <<withdrawn, recovered, prematureHotWithdraw, recoveryKeyMutated>>

\* A reorg undoes the block with the deposit, and with it every spend. The deposit can confirm
\* again at another height, and the delay starts again.
Reorg ==
  /\ vaultState # "Unconfirmed"
  /\ vaultState' = "Unconfirmed"
  /\ height' = confirmHeight
  /\ confirmHeight' = 0
  /\ withdrawn' = FALSE
  /\ recovered' = FALSE
  /\ UNCHANGED <<prematureHotWithdraw, recoveryKeyMutated>>

Spendable(other) ==
  \/ vaultState = "Vaulted"
  \/ ~GuardTerminalState /\ vaultState = other

\* `claimed` is the confirmation height that the spender wrote into the witness.
HotWithdraw(claimed) ==
  /\ Spendable("Recovered")
  /\ UseChainHeight => claimed = confirmHeight
  /\ EnforceTimelock => height >= claimed + DelayBlocks
  /\ prematureHotWithdraw' =
       (prematureHotWithdraw \/ height < confirmHeight + DelayBlocks)
  /\ vaultState' = "Withdrawn"
  /\ withdrawn' = TRUE
  /\ UNCHANGED <<height, confirmHeight, recovered, recoveryKeyMutated>>

\* No delay. `committed` tells whether the key is the one in the commitment.
RecoverySweep(committed) ==
  /\ Spendable("Withdrawn")
  /\ BindRecoveryKey => committed
  /\ recoveryKeyMutated' = (recoveryKeyMutated \/ ~committed)
  /\ vaultState' = "Recovered"
  /\ recovered' = TRUE
  /\ UNCHANGED <<height, confirmHeight, withdrawn, prematureHotWithdraw>>

Next ==
  \/ AdvanceBlock
  \/ Confirm
  \/ Reorg
  \/ \E claimed \in 0..MaxHeight : HotWithdraw(claimed)
  \/ \E committed \in BOOLEAN : RecoverySweep(committed)

Spec == Init /\ [][Next]_vars

TypeOK ==
  /\ vaultState \in {"Unconfirmed", "Vaulted", "Withdrawn", "Recovered"}
  /\ height \in 1..MaxHeight
  /\ confirmHeight \in 0..MaxHeight
  /\ withdrawn \in BOOLEAN
  /\ recovered \in BOOLEAN
  /\ prematureHotWithdraw \in BOOLEAN
  /\ recoveryKeyMutated \in BOOLEAN

HotNeverSpendsBeforeDelay == ~prematureHotWithdraw

MutualExclusionTerminal == ~(withdrawn /\ recovered)

RecoveryKeyImmutable == ~recoveryKeyMutated

TerminalImpliesRecorded ==
  /\ (vaultState = "Withdrawn" => withdrawn /\ ~recovered)
  /\ (vaultState = "Recovered" => recovered /\ ~withdrawn)
====
