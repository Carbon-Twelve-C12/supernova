---- MODULE NodeLifecyclePeerIdentity ----
\* Formal specification of three P0 Node state machines:
\*   SM-NODE-03: node/src/metrics/collector.rs
\*     - MetricsCollector::start() / stop() -> CollectorStart / CollectorStop / CollectorTaskExit
\*   SM-NODE-04: node/src/network/peer.rs
\*     - PeerManager::ban_peer() / is_peer_banned() / update_peer_state()
\*       -> PeerBan / PeerBanExpire / PeerReconnectAttempt
\*   SM-NODE-05: node/src/network/identity_verification.rs
\*     - IdentityVerificationSystem::create_challenge() / verify_challenge() / get_stats()
\*       -> CreateChallenge / VerifyFail / VerifyPass / GetStats
\*
\* Promises:
\*   1. NoMetricsStopDeadlock:   stop() drops std::sync::Mutex before awaiting task exit.
\*   2. BanStateConsistent:      Banned peer never transitions to Connected; expired ban clears Banned state.
\*   3. FailedChallengeConsumed: Failed verify_challenge removes active challenge (no brute-force replay).
\*   4. NoLockOrderInversion:    get_stats() follows canonical lock order (challenges -> status).
\*   5. CollectorStoppingExits:  Every collector stop eventually reaches Stopped (liveness).
\*
\* Used by running nodes: IdentityVerificationSystem yes; MetricsCollector and the PeerManager in peer.rs no
\* (bans in running nodes are in p2p.rs).

EXTENDS Naturals

CONSTANTS
  DropLockBeforeAwait,     \* TRUE (fixed SM-NODE-03)
  GuardPeerBanLifecycle,   \* TRUE (fixed SM-NODE-04)
  ConsumeFailedChallenge,  \* TRUE (fixed SM-NODE-05)
  CanonicalLockOrder       \* TRUE (fixed SM-NODE-05)

VARIABLES
  collectorState,    \* "Stopped" | "Running" | "Stopping"
  collectorLockHeld, \* BOOLEAN: whether stop() holds std::sync::Mutex across .await
  peerState,         \* "Disconnected" | "Connected" | "Banned"
  peerBanned,        \* BOOLEAN: active entry in banned_peers
  banExpired,        \* BOOLEAN: ban expiration elapsed and pruned
  idStatus,          \* "Unverified" | "Challenged" | "Verified" | "Failed"
  challengeActive,   \* BOOLEAN: entry present in challenges map
  lockInversion      \* BOOLEAN: AB-BA lock order violated

vars == <<collectorState, collectorLockHeld, peerState, peerBanned, banExpired,
          idStatus, challengeActive, lockInversion>>

TypeOK ==
  /\ collectorState \in {"Stopped", "Running", "Stopping"}
  /\ collectorLockHeld \in BOOLEAN
  /\ peerState \in {"Disconnected", "Connected", "Banned"}
  /\ peerBanned \in BOOLEAN
  /\ banExpired \in BOOLEAN
  /\ idStatus \in {"Unverified", "Challenged", "Verified", "Failed"}
  /\ challengeActive \in BOOLEAN
  /\ lockInversion \in BOOLEAN

Init ==
  /\ collectorState = "Stopped"
  /\ collectorLockHeld = FALSE
  /\ peerState = "Disconnected"
  /\ peerBanned = FALSE
  /\ banExpired = FALSE
  /\ idStatus = "Unverified"
  /\ challengeActive = FALSE
  /\ lockInversion = FALSE

\* ---- SM-NODE-03: MetricsCollector ----
CollectorStart ==
  /\ collectorState = "Stopped"
  /\ collectorState' = "Running"
  /\ collectorLockHeld' = FALSE
  /\ UNCHANGED <<peerState, peerBanned, banExpired, idStatus, challengeActive, lockInversion>>

CollectorStop ==
  /\ collectorState = "Running"
  /\ collectorState' = "Stopping"
  /\ collectorLockHeld' = ~DropLockBeforeAwait
  /\ UNCHANGED <<peerState, peerBanned, banExpired, idStatus, challengeActive, lockInversion>>

CollectorTaskExit ==
  /\ collectorState = "Stopping"
  /\ ~collectorLockHeld
  /\ collectorState' = "Stopped"
  /\ UNCHANGED <<collectorLockHeld, peerState, peerBanned, banExpired, idStatus, challengeActive, lockInversion>>

\* ---- SM-NODE-04: PeerManager ----
PeerConnect ==
  /\ peerState = "Disconnected"
  /\ ~peerBanned
  /\ peerState' = "Connected"
  /\ banExpired' = FALSE
  /\ UNCHANGED <<collectorState, collectorLockHeld, peerBanned, idStatus, challengeActive, lockInversion>>

PeerBan ==
  /\ peerState \in {"Disconnected", "Connected"}
  /\ ~peerBanned
  /\ peerState' = "Banned"
  /\ peerBanned' = TRUE
  /\ banExpired' = FALSE
  /\ UNCHANGED <<collectorState, collectorLockHeld, idStatus, challengeActive, lockInversion>>

PeerBlindReconnectBroken ==
  /\ ~GuardPeerBanLifecycle
  /\ peerBanned
  /\ peerState = "Banned"
  /\ peerState' = "Connected"
  /\ UNCHANGED <<collectorState, collectorLockHeld, peerBanned, banExpired, idStatus, challengeActive, lockInversion>>

PeerBanExpire ==
  /\ peerBanned
  /\ peerBanned' = FALSE
  /\ banExpired' = TRUE
  /\ peerState' = IF GuardPeerBanLifecycle THEN "Disconnected" ELSE peerState
  /\ UNCHANGED <<collectorState, collectorLockHeld, idStatus, challengeActive, lockInversion>>

\* ---- SM-NODE-05: IdentityVerificationSystem ----
CreateChallenge ==
  /\ idStatus \in {"Unverified", "Failed"}
  /\ idStatus' = "Challenged"
  /\ challengeActive' = TRUE
  /\ UNCHANGED <<collectorState, collectorLockHeld, peerState, peerBanned, banExpired, lockInversion>>

VerifyFail ==
  /\ idStatus = "Challenged"
  /\ challengeActive
  /\ idStatus' = "Failed"
  /\ challengeActive' = ~ConsumeFailedChallenge
  /\ UNCHANGED <<collectorState, collectorLockHeld, peerState, peerBanned, banExpired, lockInversion>>

VerifyPass ==
  /\ idStatus = "Challenged"
  /\ challengeActive
  /\ idStatus' = "Verified"
  /\ challengeActive' = FALSE
  /\ UNCHANGED <<collectorState, collectorLockHeld, peerState, peerBanned, banExpired, lockInversion>>

GetStats ==
  /\ lockInversion' = (lockInversion \/ ~CanonicalLockOrder)
  /\ UNCHANGED <<collectorState, collectorLockHeld, peerState, peerBanned, banExpired, idStatus, challengeActive>>

Next ==
  \/ CollectorStart
  \/ CollectorStop
  \/ CollectorTaskExit
  \/ PeerConnect
  \/ PeerBan
  \/ PeerBlindReconnectBroken
  \/ PeerBanExpire
  \/ CreateChallenge
  \/ VerifyFail
  \/ VerifyPass
  \/ GetStats

Spec == Init /\ [][Next]_vars /\ WF_vars(CollectorTaskExit)

\* ---- Safety Invariants ----

NoMetricsStopDeadlock ==
  ~(collectorState = "Stopping" /\ collectorLockHeld)

BanStateConsistent ==
  /\ ~(peerBanned /\ peerState = "Connected")
  /\ (banExpired => peerState # "Banned")

FailedChallengeConsumed ==
  (idStatus = "Failed") => ~challengeActive

NoLockOrderInversion ==
  ~lockInversion

\* ---- Liveness ----

CollectorStoppingExits ==
  (collectorState = "Stopping") ~> (collectorState = "Stopped")

====
