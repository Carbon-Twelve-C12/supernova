---- MODULE NodeStorageIntegrity ----
\* Formal specification of three Node storage integrity state machines:
\*   SM-NODE-09: node/src/storage/utxo_cache.rs
\*     - UtxoCache::flush() -> CacheDirty / CacheFlushFail / CacheFlushCommit
\*   SM-NODE-10: node/src/storage/persistence.rs
\*     - ChainState::initialize_with_genesis() -> InitGenesis / ReinitGenesisAttempt
\*   SM-NODE-11: node/src/storage/atomic_utxo_set.rs
\*     - AtomicUtxoSet::load() -> WalWrite / CrashAndRecover
\*
\* Promises:
\*   1. NoLostDirtyOnSaveError: A failed db.save() NEVER clears dirty entries before disk commit.
\*   2. GenesisImmutable:       Once genesis is committed (even at height 0), it can never be overwritten.
\*   3. WalSurvivesLoad:        Crash-recovery load() preserves WAL entries on top of the base snapshot.
\*
\* Used by running nodes: only the genesis part (SM-NODE-10). UtxoCache and AtomicUtxoSet are library code:
\* the live UTXO set is a sled tree that changes in the same transaction as the tip.

EXTENDS Naturals

CONSTANTS
  SaveBeforeClean,    \* TRUE (fixed SM-NODE-09)
  GuardGenesisHeight0,\* TRUE (fixed SM-NODE-10)
  ReplayWalAfterSnap  \* TRUE (fixed SM-NODE-11)

VARIABLES
  cacheDirty,        \* BOOLEAN: dirty UTXO writes pending flush
  lostDirty,         \* BOOLEAN: dirty write cleared despite db.save() failure
  genesisCommitted,  \* BOOLEAN: height-0 genesis written to DB
  genesisOverwritten,\* BOOLEAN: height-0 genesis overwritten by second init
  walPending,        \* BOOLEAN: uncommitted WAL entry present on disk
  walRecovered,      \* BOOLEAN: WAL entry present in memory after load()
  walLostOnLoad      \* BOOLEAN: WAL entry discarded during load()

vars == <<cacheDirty, lostDirty, genesisCommitted, genesisOverwritten,
          walPending, walRecovered, walLostOnLoad>>

TypeOK ==
  /\ cacheDirty \in BOOLEAN
  /\ lostDirty \in BOOLEAN
  /\ genesisCommitted \in BOOLEAN
  /\ genesisOverwritten \in BOOLEAN
  /\ walPending \in BOOLEAN
  /\ walRecovered \in BOOLEAN
  /\ walLostOnLoad \in BOOLEAN

Init ==
  /\ cacheDirty = FALSE
  /\ lostDirty = FALSE
  /\ genesisCommitted = FALSE
  /\ genesisOverwritten = FALSE
  /\ walPending = FALSE
  /\ walRecovered = FALSE
  /\ walLostOnLoad = FALSE

\* ---- SM-NODE-09: UtxoCache::flush() ----
CacheMarkDirty ==
  /\ ~cacheDirty
  /\ cacheDirty' = TRUE
  /\ UNCHANGED <<lostDirty, genesisCommitted, genesisOverwritten, walPending, walRecovered, walLostOnLoad>>

CacheFlushSaveFail ==
  /\ cacheDirty
  /\ IF SaveBeforeClean
     THEN /\ cacheDirty' = TRUE
          /\ lostDirty' = lostDirty
     ELSE /\ cacheDirty' = FALSE
          /\ lostDirty' = TRUE
  /\ UNCHANGED <<genesisCommitted, genesisOverwritten, walPending, walRecovered, walLostOnLoad>>

CacheFlushSaveOk ==
  /\ cacheDirty
  /\ cacheDirty' = FALSE
  /\ UNCHANGED <<lostDirty, genesisCommitted, genesisOverwritten, walPending, walRecovered, walLostOnLoad>>

\* ---- SM-NODE-10: ChainState::initialize_with_genesis() ----
InitGenesis ==
  /\ ~genesisCommitted
  /\ genesisCommitted' = TRUE
  /\ UNCHANGED <<cacheDirty, lostDirty, genesisOverwritten, walPending, walRecovered, walLostOnLoad>>

ReinitGenesisAttempt ==
  /\ genesisCommitted
  /\ IF GuardGenesisHeight0
     THEN genesisOverwritten' = genesisOverwritten
     ELSE genesisOverwritten' = TRUE
  /\ UNCHANGED <<cacheDirty, lostDirty, genesisCommitted, walPending, walRecovered, walLostOnLoad>>

\* ---- SM-NODE-11: AtomicUtxoSet::load() ----
AppendWalEntry ==
  /\ ~walPending
  /\ walPending' = TRUE
  /\ walRecovered' = FALSE
  /\ UNCHANGED <<cacheDirty, lostDirty, genesisCommitted, genesisOverwritten, walLostOnLoad>>

CrashAndLoad ==
  /\ walPending
  /\ walPending' = FALSE
  /\ IF ReplayWalAfterSnap
     THEN /\ walRecovered' = TRUE
          /\ walLostOnLoad' = walLostOnLoad
     ELSE /\ walRecovered' = FALSE
          /\ walLostOnLoad' = TRUE
  /\ UNCHANGED <<cacheDirty, lostDirty, genesisCommitted, genesisOverwritten>>

Next ==
  \/ CacheMarkDirty
  \/ CacheFlushSaveFail
  \/ CacheFlushSaveOk
  \/ InitGenesis
  \/ ReinitGenesisAttempt
  \/ AppendWalEntry
  \/ CrashAndLoad

Spec == Init /\ [][Next]_vars

\* ---- Safety Invariants ----

NoLostDirtyOnSaveError == ~lostDirty

GenesisImmutable == ~genesisOverwritten

WalSurvivesLoad == ~walLostOnLoad

====
