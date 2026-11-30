---- MODULE RecoveryVault ----
\* Formal specification of Supernova v3 Timelocked Recovery Vaults (OP_VAULT-style
\* anti-coercion and hot-key-theft protection backed by offline SLH-DSA-SHAKE-256s keys).
\*
\* Rust sources:
\*   supernova-core/src/types/witness_program.rs
\*     - RecoveryVaultController::new()              -> Init
\*     - RecoveryVaultController::begin_unvault()    -> BeginUnvault
\*     - RecoveryVaultController::complete_withdraw() -> CompleteHotWithdraw
\*     - RecoveryVaultController::emergency_recover() -> EmergencyRecover
\*     - OutputDescriptor::verify_v3_vault_spend()   -> CompleteHotWithdraw / EmergencyRecover
\*
\* Promises:
\*   1. HotNeverSpendsBeforeDelay: Hot key CANNOT withdraw before unlockHeight elapses.
\*   2. MutualExclusionTerminal:   A vault is NEVER both Withdrawn and Recovered.
\*   3. RecoveryKeyImmutable:      Hot key can never swap or mutate the committed recovery key.
\*   4. TerminalImpliesRecorded:   Terminal states always match their recorded outcome flags.

EXTENDS Naturals

CONSTANTS
  EnforceTimelock,     \* TRUE (fixed): hot withdraw requires height >= unlockHeight
  GuardTerminalState,  \* TRUE (fixed): terminal Withdrawn/Recovered reject further transitions
  BindRecoveryKey      \* TRUE (fixed): commitment pins offline recovery key immutably

VARIABLES
  vaultState,          \* "Vaulted" | "Unvaulting" | "Withdrawn" | "Recovered"
  height,              \* 0..4
  unlockHeight,        \* 0..6
  withdrawn,           \* TRUE if hot withdrawal completed
  recovered,           \* TRUE if offline recovery sweep completed
  prematureHotWithdraw,\* TRUE if hot withdrawal executed before unlockHeight
  recoveryKeyMutated   \* TRUE if recovery key commitment was altered

vars == <<vaultState, height, unlockHeight, withdrawn, recovered,
          prematureHotWithdraw, recoveryKeyMutated>>

DelayBlocks == 2

Init ==
  /\ vaultState = "Vaulted"
  /\ height = 0
  /\ unlockHeight = 0
  /\ withdrawn = FALSE
  /\ recovered = FALSE
  /\ prematureHotWithdraw = FALSE
  /\ recoveryKeyMutated = FALSE

AdvanceBlock ==
  /\ height < 4
  /\ height' = height + 1
  /\ UNCHANGED <<vaultState, unlockHeight, withdrawn, recovered,
                 prematureHotWithdraw, recoveryKeyMutated>>

\* Hot key initiates unvaulting countdown (delay = 2 blocks).
BeginUnvault ==
  /\ vaultState = "Vaulted"
  /\ vaultState' = "Unvaulting"
  /\ unlockHeight' = height + DelayBlocks
  /\ UNCHANGED <<height, withdrawn, recovered, prematureHotWithdraw, recoveryKeyMutated>>

\* Hot key completes withdrawal (must wait until height >= unlockHeight).
CompleteHotWithdraw ==
  /\ IF GuardTerminalState
       THEN vaultState = "Unvaulting"
       ELSE vaultState \in {"Unvaulting", "Recovered"}
  /\ (EnforceTimelock => height >= unlockHeight)
  /\ prematureHotWithdraw' = IF height < unlockHeight THEN TRUE ELSE prematureHotWithdraw
  /\ vaultState' = "Withdrawn"
  /\ withdrawn' = TRUE
  /\ UNCHANGED <<height, unlockHeight, recovered, recoveryKeyMutated>>

\* Offline SLH-DSA-SHAKE-256s recovery key sweeps funds with 0 delay from Vaulted or Unvaulting.
EmergencyRecover ==
  /\ IF GuardTerminalState
       THEN vaultState \in {"Vaulted", "Unvaulting"}
       ELSE vaultState \in {"Vaulted", "Unvaulting", "Withdrawn"}
  /\ vaultState' = "Recovered"
  /\ recovered' = TRUE
  /\ UNCHANGED <<height, unlockHeight, withdrawn, prematureHotWithdraw, recoveryKeyMutated>>

\* Attacker with stolen hot key attempts to substitute their own recovery key.
AttemptKeySubstitution ==
  /\ IF BindRecoveryKey
       THEN UNCHANGED vars
       ELSE /\ recoveryKeyMutated' = TRUE
            /\ UNCHANGED <<vaultState, height, unlockHeight, withdrawn, recovered, prematureHotWithdraw>>

Next ==
  \/ AdvanceBlock
  \/ BeginUnvault
  \/ CompleteHotWithdraw
  \/ EmergencyRecover
  \/ AttemptKeySubstitution

Spec == Init /\ [][Next]_vars

TypeOK ==
  /\ vaultState \in {"Vaulted", "Unvaulting", "Withdrawn", "Recovered"}
  /\ height \in 0..4
  /\ unlockHeight \in 0..6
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
