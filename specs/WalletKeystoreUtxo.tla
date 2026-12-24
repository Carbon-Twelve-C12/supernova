---- MODULE WalletKeystoreUtxo ----
\* Formal specification of Quantum Wallet Keystore auth lifecycle & UtxoIndex state machine.
\*
\* Rust sources:
\*   wallet/src/quantum_wallet/keystore.rs
\*     - Keystore::new()        -> Init
\*     - Keystore::initialize() -> InitializeKeystore
\*     - Keystore::lock()       -> LockKeystore
\*     - Keystore::unlock()     -> UnlockKeystore
\*   wallet/src/quantum_wallet/utxo_index.rs
\*     - UtxoIndex::add_pending()     -> AddPendingUtxo
\*     - UtxoIndex::add_utxo()        -> AddConfirmedUtxo
\*     - UtxoIndex::confirm_pending() -> ConfirmPendingUtxo
\*     - UtxoIndex::mark_spent()      -> MarkUtxoSpent
\*     - UtxoIndex::replace_all()     -> Init of the outpoint, then AddConfirmedUtxo if the
\*       node's UTXO set holds it. Used at boot, on rescan and after a reorg: the index is
\*       rebuilt from the chain, so SpentIsTerminal holds between two rebuilds.
\*
\* Promises:
\*   1. NoAuthBypassReinit:  A Locked/Initialized keystore is NEVER unlocked by re-initializing.
\*   2. UnlockedImpliesInit: Unlocked always implies passphrase has been initialized.
\*   3. DisjointUtxoStates:  An outpoint is NEVER in more than one of {pending, confirmed, spent}.
\*   4. NoDuplicateBalance:  Adding the same UTXO twice NEVER double-counts confirmed balance.
\*   5. SpentIsTerminal:     Once an outpoint is Spent, it never re-enters pending or confirmed.
\*
\* Used by running nodes: yes, through the wallet of the node.

EXTENDS Naturals

CONSTANTS
  GuardKeystoreReinit, \* TRUE (fixed): initialize() rejects already-initialized keystores
  GuardUtxoDisjoint    \* TRUE (fixed): add_utxo/add_pending check existing & spent sets

VARIABLES
  ksInitialized,    \* passphrase_hash.is_some()
  ksLocked,         \* *locked.read()
  authBypassed,     \* TRUE if a locked keystore was unlocked via initialize()
  inPending,        \* outpoint present in UtxoIndex.pending
  confirmedCount,   \* copies of outpoint in UtxoIndex.utxos_by_address (0, 1, or 2)
  inSpent,          \* outpoint present in UtxoIndex.spent
  resurrectedSpent  \* TRUE if a spent outpoint was re-added to pending or confirmed

vars == <<ksInitialized, ksLocked, authBypassed, inPending, confirmedCount, inSpent, resurrectedSpent>>

Init ==
  /\ ksInitialized = FALSE
  /\ ksLocked = TRUE
  /\ authBypassed = FALSE
  /\ inPending = FALSE
  /\ confirmedCount = 0
  /\ inSpent = FALSE
  /\ resurrectedSpent = FALSE

\* Keystore::initialize(passphrase)
InitializeKeystore ==
  /\ (GuardKeystoreReinit => ~ksInitialized)
  /\ authBypassed' = (authBypassed \/ (ksInitialized /\ ksLocked))
  /\ ksInitialized' = TRUE
  /\ ksLocked' = FALSE
  /\ UNCHANGED <<inPending, confirmedCount, inSpent, resurrectedSpent>>

\* Keystore::lock()
LockKeystore ==
  /\ ksInitialized
  /\ ~ksLocked
  /\ ksLocked' = TRUE
  /\ UNCHANGED <<ksInitialized, authBypassed, inPending, confirmedCount, inSpent, resurrectedSpent>>

\* Keystore::unlock(valid_passphrase)
UnlockKeystore ==
  /\ ksInitialized
  /\ ksLocked
  /\ ksLocked' = FALSE
  /\ UNCHANGED <<ksInitialized, authBypassed, inPending, confirmedCount, inSpent, resurrectedSpent>>

\* UtxoIndex::add_pending(utxo)
AddPendingUtxo ==
  /\ (GuardUtxoDisjoint => (~inPending /\ confirmedCount = 0 /\ ~inSpent))
  /\ ~inPending
  /\ inPending' = TRUE
  /\ resurrectedSpent' = (resurrectedSpent \/ inSpent)
  /\ UNCHANGED <<ksInitialized, ksLocked, authBypassed, confirmedCount, inSpent>>

\* UtxoIndex::add_utxo(utxo)
AddConfirmedUtxo ==
  /\ (GuardUtxoDisjoint => (confirmedCount = 0 /\ ~inSpent))
  /\ confirmedCount < 2
  /\ confirmedCount' = confirmedCount + 1
  /\ inPending' = IF GuardUtxoDisjoint THEN FALSE ELSE inPending
  /\ resurrectedSpent' = (resurrectedSpent \/ inSpent)
  /\ UNCHANGED <<ksInitialized, ksLocked, authBypassed, inSpent>>

\* UtxoIndex::confirm_pending(outpoint, height)
ConfirmPendingUtxo ==
  /\ inPending
  /\ (GuardUtxoDisjoint => (~inSpent /\ confirmedCount = 0))
  /\ confirmedCount < 2
  /\ inPending' = FALSE
  /\ confirmedCount' = confirmedCount + 1
  /\ UNCHANGED <<ksInitialized, ksLocked, authBypassed, inSpent, resurrectedSpent>>

\* UtxoIndex::mark_spent(outpoint)
MarkUtxoSpent ==
  /\ confirmedCount > 0
  /\ ~inSpent
  /\ confirmedCount' = 0
  /\ inSpent' = TRUE
  /\ inPending' = IF GuardUtxoDisjoint THEN FALSE ELSE inPending
  /\ UNCHANGED <<ksInitialized, ksLocked, authBypassed, resurrectedSpent>>

Next ==
  \/ InitializeKeystore
  \/ LockKeystore
  \/ UnlockKeystore
  \/ AddPendingUtxo
  \/ AddConfirmedUtxo
  \/ ConfirmPendingUtxo
  \/ MarkUtxoSpent

Spec == Init /\ [][Next]_vars

TypeOK ==
  /\ ksInitialized \in BOOLEAN
  /\ ksLocked \in BOOLEAN
  /\ authBypassed \in BOOLEAN
  /\ inPending \in BOOLEAN
  /\ confirmedCount \in 0..2
  /\ inSpent \in BOOLEAN
  /\ resurrectedSpent \in BOOLEAN

NoAuthBypassReinit == ~authBypassed

UnlockedImpliesInit == (~ksLocked) => ksInitialized

NoDuplicateBalance == confirmedCount <= 1

DisjointUtxoStates ==
  /\ ~(inPending /\ confirmedCount > 0)
  /\ ~(inPending /\ inSpent)
  /\ ~(confirmedCount > 0 /\ inSpent)

SpentIsTerminal == ~resurrectedSpent
====
