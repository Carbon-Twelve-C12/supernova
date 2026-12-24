---- MODULE KeyRotation ----
\* Formal specification of Post-Quantum Key Rotation lifecycle in Supernova.
\*
\* Rust source:
\*   supernova-core/src/crypto/key_rotation.rs
\*     - register_key()         -> Init
\*     - rotate_key()           -> StartRotation
\*     - complete_rotation()    -> CompleteRotation
\*     - emergency_rotate()     -> EmergencyRotate
\*     - verify_with_rotation() -> VerifyWithOldKey
\*     - update_height()        -> AdvanceHeight
\*
\* Promises:
\*   1. OldKeyEntersGraceOnRotate: Starting a normal rotation puts old key in GracePeriod.
\*   2. RevokedNeverVerifies:      A Revoked key NEVER successfully verifies a signature.
\*   3. RevokedNeverDowngraded:    A Revoked key NEVER becomes Expired or Active again.
\*   4. ActiveConsistentWithGrace: Completing rotation makes new key Active and retires GracePeriod.
\*
\* Used by running nodes: no. Nothing outside key_rotation.rs uses KeyRotationManager.
\* RevokedNeverDowngraded and ActiveConsistentWithGrace are not checked. The code also trims
\* its key history, which can drop a revoked key; the model keeps it.

EXTENDS Naturals

CONSTANTS
  FixGraceState,          \* TRUE (fixed): rotate_key sets old key to GracePeriod (not Active)
  BlockRevokedVerify,     \* TRUE (fixed): verify_with_rotation rejects Revoked keys
  PreserveRevokedOnComp,  \* TRUE (fixed): complete_rotation leaves Revoked keys Revoked
  GraceBlocks,            \* grace period duration in blocks (e.g. 2)
  MaxHeight               \* finite height bound (e.g. 4)

VARIABLES
  currentState,   \* "Active" | "Rotating"
  prevState,      \* "None" | "Active" | "GracePeriod" | "Expired" | "Revoked"
  height,         \* current chain height
  graceEnd,       \* 0 if none, else height + GraceBlocks
  revokedVerified \* TRUE if a Revoked key ever verified a signature

vars == <<currentState, prevState, height, graceEnd, revokedVerified>>

Init ==
  /\ currentState = "Active"
  /\ prevState = "None"
  /\ height = 0
  /\ graceEnd = 0
  /\ revokedVerified = FALSE

\* KeyRotationManager::rotate_key()
StartRotation ==
  /\ currentState = "Active"
  /\ currentState' = "Rotating"
  /\ prevState' = IF FixGraceState THEN "GracePeriod" ELSE "Active"
  /\ graceEnd' = height + GraceBlocks
  /\ UNCHANGED <<height, revokedVerified>>

\* KeyRotationManager::complete_rotation()
CompleteRotation ==
  /\ currentState = "Rotating"
  /\ height >= graceEnd
  /\ currentState' = "Active"
  /\ graceEnd' = 0
  /\ prevState' = IF prevState = "None" THEN "None"
                  ELSE IF PreserveRevokedOnComp /\ prevState = "Revoked" THEN "Revoked"
                  ELSE "Expired"
  /\ UNCHANGED <<height, revokedVerified>>

\* KeyRotationManager::emergency_rotate()
EmergencyRotate ==
  /\ currentState = "Active"
  /\ currentState' = "Active"
  /\ prevState' = "Revoked"
  /\ graceEnd' = 0
  /\ UNCHANGED <<height, revokedVerified>>

\* KeyRotationManager::verify_with_rotation(old_key_id, ...)
VerifyWithOldKey ==
  /\ prevState /= "None"
  /\ LET allowed ==
       IF BlockRevokedVerify
         THEN prevState = "GracePeriod" /\ graceEnd > 0 /\ height <= graceEnd
         ELSE (graceEnd > 0 /\ height <= graceEnd) \/ prevState = "Revoked"
     IN /\ allowed
        /\ revokedVerified' = (revokedVerified \/ (prevState = "Revoked"))
        /\ UNCHANGED <<currentState, prevState, height, graceEnd>>

\* KeyRotationManager::update_height()
AdvanceHeight ==
  /\ height < MaxHeight
  /\ height' = height + 1
  /\ UNCHANGED <<currentState, prevState, graceEnd, revokedVerified>>

Next ==
  \/ StartRotation
  \/ CompleteRotation
  \/ EmergencyRotate
  \/ VerifyWithOldKey
  \/ AdvanceHeight

Spec == Init /\ [][Next]_vars

TypeOK ==
  /\ currentState \in {"Active", "Rotating"}
  /\ prevState \in {"None", "Active", "GracePeriod", "Expired", "Revoked"}
  /\ height \in 0..MaxHeight
  /\ graceEnd \in 0..(MaxHeight + GraceBlocks)
  /\ revokedVerified \in BOOLEAN

OldKeyEntersGraceOnRotate ==
  (currentState = "Rotating") => (prevState = "GracePeriod")

RevokedNeverVerifies == ~revokedVerified

NoActiveInHistory == prevState /= "Active"

ActiveHasNoGraceWindow == (currentState = "Active") => (graceEnd = 0)
====
