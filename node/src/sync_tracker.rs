//! Headers-first block sync: whom to ask, for what, and how much to serve others.
//!
//! A peer's height and difficulty are only claims, so they decide nothing except whom to
//! ask. The peer then has to prove its claim: it sends the headers of its chain, starting
//! at the last block we share, until their proof of work exceeds that of our own chain.
//! Only then are the blocks downloaded. A lighter chain therefore costs us a few headers,
//! while a heavier one is found and fetched however long ago it split off.
//!
//! [`SyncTracker`] holds the state and makes the decisions. It sends nothing itself, which
//! keeps it testable without a network.

use std::cmp::Reverse;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use libp2p::PeerId;
use supernova_core::consensus::chainwork::{work_from_target, Work};
use supernova_core::consensus::difficulty_retarget::target_within_limit;
use supernova_core::types::block::BlockHeader;

use crate::storage::ChainState;

type Hash = [u8; 32];

/// Most headers asked for, and served, at once.
pub(crate) const MAX_HEADERS: u64 = 256;
/// Most blocks asked for, and served, at once.
pub(crate) const MAX_BLOCKS: usize = 128;
/// Largest answer to a block request: 12 MiB, below the 16 MiB limit of the transport.
pub(crate) const MAX_RESPONSE_BYTES: usize = 12 * 1024 * 1024;

/// How long a peer has to answer a request for headers.
const HEADERS_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a peer has to answer a request for blocks. A full answer in this time takes
/// about 2 Mbit/s. A slower peer is asked for fewer blocks the next time.
const BLOCKS_TIMEOUT: Duration = Duration::from_secs(45);
/// Time to prove a heavier chain: this much, and a little more for each batch of headers.
/// Stops a peer from occupying us by answering as slowly as it may.
const PROOF_TIME: Duration = Duration::from_secs(60);
const PROOF_TIME_PER_BATCH: Duration = Duration::from_secs(2);
/// Most headers held while a peer proves its chain (64 MB of hashes, about nine years).
const MAX_PENDING: usize = 2_000_000;
/// First step when looking for the last common block; doubles each time.
const FIRST_STEP_BACK: u64 = 16;
/// A peer may answer with fewer blocks than asked for only if they are large.
const FULL_RESPONSE_BYTES: usize = MAX_RESPONSE_BYTES / 2;
/// Requests per [`SyncTracker::tick`]. Peers ban whoever sends more than 300 a minute.
const REQUESTS_PER_TICK: u32 = 20;

/// First cooldown after a failure; doubles with each further one.
const BASE_COOLDOWN: Duration = Duration::from_secs(30);
const MAX_COOLDOWN: Duration = Duration::from_secs(3600);

/// How far this node is behind, for the API. Only the sync writes it.
#[derive(Debug, Default)]
pub struct SyncStatus {
    height: AtomicU64,
    behind: AtomicU64,
}

impl SyncStatus {
    /// A node that lacks up to this many blocks counts as synced: it is just receiving them.
    const TOLERANCE: u64 = 3;

    pub(crate) fn set(&self, height: u64, behind: u64) {
        self.height.store(height, Ordering::Relaxed);
        self.behind.store(behind, Ordering::Relaxed);
    }

    /// Height of the active chain a moment ago.
    pub fn height(&self) -> u64 {
        self.height.load(Ordering::Relaxed)
    }

    pub fn is_syncing(&self) -> bool {
        self.behind.load(Ordering::Relaxed) > Self::TOLERANCE
    }

    /// Share of the best known chain that this node has, from 0 to 1.
    pub fn progress(&self) -> f64 {
        if !self.is_syncing() {
            return 1.0;
        }
        let height = self.height() as f64;
        height / (height + self.behind.load(Ordering::Relaxed) as f64)
    }
}

/// What the sync needs to know about our own chain.
pub(crate) trait ChainView {
    fn height(&self) -> u64;
    /// Total work of the active chain. `None` if it cannot be read.
    fn work(&self) -> Option<Work>;
    /// The same number as peers announce it. It stops growing at `u64::MAX`.
    fn announced_work(&self) -> u64;
    /// Least work of a chain worth downloading.
    fn minimum_work(&self) -> Work;
    /// Total work of the chain ending in `hash`, if that block is stored.
    fn work_of(&self, hash: &Hash) -> Option<Work>;
    /// Whether a header has valid proof of work and may be part of our chain.
    fn accepts(&self, header: &BlockHeader, hash: &Hash) -> bool;
}

impl ChainView for ChainState {
    fn height(&self) -> u64 {
        self.get_height()
    }

    fn work(&self) -> Option<Work> {
        self.tip_work().ok()
    }

    fn announced_work(&self) -> u64 {
        self.get_total_difficulty()
    }

    fn minimum_work(&self) -> Work {
        self.chain_params().minimum_chain_work
    }

    fn work_of(&self, hash: &Hash) -> Option<Work> {
        if !self.has_block(hash) {
            return None;
        }
        self.stored_chain_work(hash).ok()
    }

    fn accepts(&self, header: &BlockHeader, hash: &Hash) -> bool {
        header.meets_target()
            && target_within_limit(header.bits(), &self.retarget_params())
            && !self.invalid_block_tracker().is_permanently_invalid(hash)
    }
}

/// What to do next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Step {
    /// Ask this peer for the headers of its chain from the first to the last height.
    AskHeaders(PeerId, u64, u64),
    /// Ask this peer for these blocks.
    AskBlocks(PeerId, Vec<Hash>),
    /// Offer this stored block to the chain again: its branch has the most work, but was
    /// never switched to. Report the result with [`SyncTracker::activated`].
    Activate(PeerId, Hash),
}

/// Result of applying the blocks a peer sent.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Delivery {
    /// Blocks we asked for and now have.
    pub blocks: usize,
    pub bytes: usize,
    /// Something was invalid, or not what we asked for.
    pub bad: bool,
}

struct PeerSync {
    height: u64,
    work: u64,
    failures: u32,
    failed_at: Option<Instant>,
    /// Blocks to ask for at once. Shrinks for peers with a slow connection.
    batch: usize,
    /// Place in the queue for the next sync. Lower means waiting for longer.
    turn: u64,
}

impl Default for PeerSync {
    fn default() -> Self {
        Self {
            height: 0,
            work: 0,
            failures: 0,
            failed_at: None,
            batch: MAX_BLOCKS,
            turn: 0,
        }
    }
}

impl PeerSync {
    fn is_ahead(&self, chain: &impl ChainView) -> bool {
        self.height > chain.height() || self.work > chain.announced_work()
    }

    fn has_waited(&self, wait: Duration, now: Instant) -> bool {
        self.failed_at.is_none_or(|t| now.duration_since(t) >= wait)
    }

    fn is_cooling(&self, now: Instant) -> bool {
        let doublings = self.failures.saturating_sub(1).min(10);
        let cooldown = BASE_COOLDOWN
            .saturating_mul(1 << doublings)
            .min(MAX_COOLDOWN);
        !self.has_waited(cooldown, now)
    }
}

enum Phase {
    /// Following the headers of the peer's chain.
    Headers {
        /// Heights asked for.
        from: u64,
        to: u64,
        step_back: u64,
        batches: u32,
        /// Last header that connects to our blocks, with the total work up to there.
        /// `None` until the last common block is found.
        tail: Option<(Hash, Work)>,
    },
    /// Downloading the blocks of a chain that is proven to have more work than ours.
    Blocks { asked: usize },
}

/// The exchange with one peer.
struct Session {
    peer: PeerId,
    started: Instant,
    /// When the current request was sent. `None` while it waits for the next tick.
    sent: Option<Instant>,
    phase: Phase,
    /// Blocks of the peer's chain that we may still need, oldest first.
    pending: VecDeque<Hash>,
}

/// Claims of all peers, and the sync in progress with one of them.
#[derive(Default)]
pub(crate) struct SyncTracker {
    peers: HashMap<PeerId, PeerSync>,
    session: Option<Session>,
    last_good: Option<PeerId>,
    requests: u32,
    last_turn: u64,
}

impl SyncTracker {
    /// `peer` described its own chain.
    pub fn set_status(&mut self, peer: PeerId, height: u64, work: u64) {
        let entry = self.entry(peer);
        (entry.height, entry.work) = (height, work);
    }

    /// `peer` sent a block whose parent we lack. That says its chain is at least this long,
    /// but nothing about how much longer it is.
    pub fn saw_block(&mut self, peer: PeerId, height: u64, work: u64) {
        let entry = self.entry(peer);
        entry.height = entry.height.max(height);
        entry.work = entry.work.max(work);
    }

    /// What we know about `peer`. A new one goes to the end of the queue.
    fn entry(&mut self, peer: PeerId) -> &mut PeerSync {
        let last_turn = &mut self.last_turn;
        self.peers.entry(peer).or_insert_with(|| {
            *last_turn = last_turn.saturating_add(1);
            PeerSync {
                turn: *last_turn,
                ..PeerSync::default()
            }
        })
    }

    pub fn remove(&mut self, peer: &PeerId) {
        self.peers.remove(peer);
        if self.session.as_ref().is_some_and(|s| s.peer == *peer) {
            self.session = None;
        }
        if self.last_good == Some(*peer) {
            self.last_good = None;
        }
    }

    /// Blocks we lack, for [`SyncStatus`].
    ///
    /// A longer chain counts once it is proven to have more work than ours. Before that it
    /// counts only if our own tip is old, as after a longer downtime. Otherwise a peer could
    /// make a synced node look unready by sending cheap headers.
    pub fn lag(&self, tip_is_old: impl FnOnce() -> bool) -> u64 {
        let Some(session) = &self.session else {
            return 0;
        };
        let pending = u64::try_from(session.pending.len()).unwrap_or(u64::MAX);
        match session.phase {
            Phase::Blocks { .. } => pending,
            Phase::Headers { .. } if tip_is_old() => pending.max(SyncStatus::TOLERANCE + 1),
            Phase::Headers { .. } => 0,
        }
    }

    /// Whether `peer` still owes us blocks.
    pub fn awaits_blocks_from(&self, peer: &PeerId) -> bool {
        self.session.as_ref().is_some_and(|s| {
            s.peer == *peer && s.sent.is_some() && matches!(s.phase, Phase::Blocks { .. })
        })
    }

    /// Whether the current request includes this block.
    pub fn asked_for(&self, hash: &Hash) -> bool {
        self.session.as_ref().is_some_and(|s| match s.phase {
            Phase::Blocks { asked } => s.pending.iter().take(asked).any(|h| h == hash),
            Phase::Headers { .. } => false,
        })
    }

    /// Call every few seconds: gives up on overdue answers and continues or starts a sync.
    pub fn tick(&mut self, chain: &impl ChainView, now: Instant) -> Option<Step> {
        self.requests = 0;
        let overdue = self.session.as_ref().and_then(|s| {
            let timeout = match s.phase {
                Phase::Headers { .. } => HEADERS_TIMEOUT,
                Phase::Blocks { .. } => BLOCKS_TIMEOUT,
            };
            (now.duration_since(s.sent?) >= timeout)
                .then_some((s.peer, matches!(s.phase, Phase::Blocks { .. })))
        });
        if let Some((peer, was_blocks)) = overdue {
            tracing::warn!("Sync: {} did not answer in time", peer);
            if let Some(entry) = self.peers.get_mut(&peer).filter(|_| was_blocks) {
                entry.batch = (entry.batch / 2).max(1);
            }
            self.fail(peer, now);
        }
        if self.session.as_ref().is_some_and(|s| s.sent.is_none()) {
            return self.send(now);
        }
        self.start(chain, now)
    }

    /// Start a sync if none is running and some peer claims a better chain.
    pub fn start(&mut self, chain: &impl ChainView, now: Instant) -> Option<Step> {
        if self.session.is_some() {
            return None;
        }
        let peer = self.choose(chain, now)?;
        self.last_turn = self.last_turn.saturating_add(1);
        let entry = self.peers.get_mut(&peer)?;
        entry.turn = self.last_turn;
        let theirs = entry.height;
        // The first block we lack if their chain extends ours. If it does not, the answer
        // will not connect, and we look further back.
        let from = chain.height().saturating_add(1).min(theirs).max(1);
        self.session = Some(Session {
            peer,
            started: now,
            sent: None,
            phase: Phase::Headers {
                from,
                to: last_height(from, theirs),
                step_back: FIRST_STEP_BACK,
                batches: 0,
                tail: None,
            },
            pending: VecDeque::new(),
        });
        self.send(now)
    }

    /// Handle headers from `peer`.
    pub fn on_headers(
        &mut self,
        peer: PeerId,
        headers: &[BlockHeader],
        chain: &impl ChainView,
        now: Instant,
    ) -> Option<Step> {
        let claimed_height = self.peers.get(&peer).map_or(0, |p| p.height);
        let session = self
            .session
            .as_mut()
            .filter(|s| s.peer == peer && s.sent.is_some())?;
        let Phase::Headers {
            from,
            to,
            step_back,
            batches,
            tail,
        } = &mut session.phase
        else {
            return None;
        };
        *batches += 1;
        let requested = to.saturating_sub(*from).saturating_add(1);
        let is_late =
            now.duration_since(session.started) > PROOF_TIME + PROOF_TIME_PER_BATCH * *batches;

        let Some(batch) = checked_batch(headers, chain).filter(|b| {
            !is_late && b.len() as u64 <= requested && session.pending.len() < MAX_PENDING
        }) else {
            tracing::warn!("Sync: {} sent invalid headers, or too slowly", peer);
            return self.fail_and_restart(peer, chain, now);
        };
        let parent = *headers.first()?.prev_block_hash();
        let start = match *tail {
            Some((hash, work)) => (hash == parent).then_some(work),
            None => chain.work_of(&parent),
        };
        let Some(mut work) = start else {
            if tail.is_some() || *from <= 1 {
                tracing::warn!("Sync: the headers of {} do not connect to our chain", peer);
                return self.fail_and_restart(peer, chain, now);
            }
            // Their chain split off before this point.
            *from = from.saturating_sub(*step_back).max(1);
            *to = last_height(*from, claimed_height);
            *step_back = step_back.saturating_mul(2);
            return self.send(now);
        };

        let mut last = parent;
        for (hash, block_work) in batch {
            work = work.saturating_add(block_work);
            session.pending.push_back(hash);
            last = hash;
        }
        *tail = Some((last, work));

        let Some(our_work) = chain.work() else {
            self.session = None;
            return None;
        };
        if work > our_work && work >= chain.minimum_work() {
            tracing::info!(
                "Sync: {} has a better chain, {} header(s)",
                peer,
                session.pending.len()
            );
            session.phase = Phase::Blocks { asked: 0 };
            return self.next_blocks(chain, now);
        }
        if headers.len() as u64 == requested && *to < claimed_height {
            *from = to.saturating_add(1);
            *to = last_height(*from, claimed_height);
            return self.send(now);
        }
        // That was the whole chain, and it is not better than ours. The claim was false,
        // unless we have caught up in the meantime.
        if self.peers.get(&peer).is_some_and(|p| p.is_ahead(chain)) {
            tracing::debug!("Sync: {} does not have the better chain it claims", peer);
            return self.fail_and_restart(peer, chain, now);
        }
        self.session = None;
        self.start(chain, now)
    }

    /// Continue after the blocks from `peer` have been applied.
    pub fn on_blocks(
        &mut self,
        peer: PeerId,
        delivery: Delivery,
        chain: &impl ChainView,
        now: Instant,
    ) -> Option<Step> {
        let session = self
            .session
            .as_ref()
            .filter(|s| s.peer == peer && s.sent.is_some())?;
        let Phase::Blocks { asked } = session.phase else {
            return None;
        };
        let is_short = delivery.blocks < asked && delivery.bytes < FULL_RESPONSE_BYTES;
        if delivery.bad || delivery.blocks == 0 || is_short {
            tracing::warn!("Sync: {} sent bad blocks, or too few", peer);
            return self.fail_and_restart(peer, chain, now);
        }
        let entry = self.entry(peer);
        entry.failures = 0;
        entry.failed_at = None;
        entry.batch = entry.batch.saturating_mul(2).min(MAX_BLOCKS);
        self.last_good = Some(peer);
        self.next_blocks(chain, now)
    }

    /// Continue after [`Step::Activate`].
    pub fn activated(
        &mut self,
        peer: PeerId,
        ok: bool,
        chain: &impl ChainView,
        now: Instant,
    ) -> Option<Step> {
        if !ok {
            return self.fail_and_restart(peer, chain, now);
        }
        self.start(chain, now)
    }

    /// A message to `peer` could not be sent, so the answer we wait for will not come.
    pub fn unsent(&mut self, peer: PeerId, chain: &impl ChainView, now: Instant) -> Option<Step> {
        if self.session.as_ref().is_none_or(|s| s.peer != peer) {
            return None;
        }
        self.fail_and_restart(peer, chain, now)
    }

    /// Ask for the next blocks we lack, or finish.
    fn next_blocks(&mut self, chain: &impl ChainView, now: Instant) -> Option<Step> {
        let session = self.session.as_mut()?;
        let peer = session.peer;
        let mut last_stored = None;
        while let Some(work) = session.pending.front().and_then(|hash| chain.work_of(hash)) {
            last_stored = session.pending.pop_front().map(|hash| (hash, work));
        }
        if !session.pending.is_empty() {
            let batch = self.peers.get(&peer).map_or(MAX_BLOCKS, |p| p.batch);
            session.phase = Phase::Blocks {
                asked: batch.min(session.pending.len()),
            };
            return self.send(now);
        }
        self.session = None;
        match last_stored {
            Some((hash, work)) if chain.work().is_some_and(|ours| work > ours) => {
                Some(Step::Activate(peer, hash))
            }
            _ => self.start(chain, now),
        }
    }

    /// The current request, unless there have been too many since the last tick. The next
    /// tick sends it then.
    fn send(&mut self, now: Instant) -> Option<Step> {
        let session = self.session.as_mut()?;
        if self.requests >= REQUESTS_PER_TICK {
            session.sent = None;
            return None;
        }
        self.requests += 1;
        session.sent = Some(now);
        Some(match session.phase {
            Phase::Headers { from, to, .. } => Step::AskHeaders(session.peer, from, to),
            Phase::Blocks { asked } => Step::AskBlocks(
                session.peer,
                session.pending.iter().take(asked).copied().collect(),
            ),
        })
    }

    fn fail(&mut self, peer: PeerId, now: Instant) {
        // A peer that has disconnected must not come back to the list.
        if let Some(entry) = self.peers.get_mut(&peer) {
            entry.failures = entry.failures.saturating_add(1);
            entry.failed_at = Some(now);
        }
        if self.last_good == Some(peer) {
            self.last_good = None;
        }
        self.session = None;
    }

    fn fail_and_restart(
        &mut self,
        peer: PeerId,
        chain: &impl ChainView,
        now: Instant,
    ) -> Option<Step> {
        self.fail(peer, now);
        self.start(chain, now)
    }

    /// Next peer that claims a better chain: the one that last delivered, else the one that
    /// has waited longest. The size of a claim is free to invent and must not matter, nor
    /// may a peer gain anything by reconnecting, which makes us forget its failures. Peers
    /// that failed are set aside for a growing period. If only such peers are left, they
    /// take turns, so that a small network never locks itself out.
    fn choose(&self, chain: &impl ChainView, now: Instant) -> Option<PeerId> {
        let ahead = || self.peers.iter().filter(|(_, p)| p.is_ahead(chain));
        ahead()
            .filter(|(_, p)| !p.is_cooling(now))
            .max_by_key(|(id, p)| (self.last_good == Some(**id), Reverse(p.turn)))
            .or_else(|| {
                ahead()
                    .filter(|(_, p)| p.has_waited(BASE_COOLDOWN, now))
                    .max_by_key(|(_, p)| Reverse(p.failed_at))
            })
            .map(|(id, _)| *id)
    }
}

/// Last height of a request that starts at `from`.
fn last_height(from: u64, claimed_height: u64) -> u64 {
    from.saturating_add(MAX_HEADERS - 1)
        .min(claimed_height)
        .max(from)
}

/// Hash and work of each header, or `None` unless all are valid and follow each other.
fn checked_batch(headers: &[BlockHeader], chain: &impl ChainView) -> Option<Vec<(Hash, Work)>> {
    let mut batch: Vec<(Hash, Work)> = Vec::with_capacity(headers.len());
    for header in headers {
        let hash = header.hash();
        let follows = batch
            .last()
            .is_none_or(|(prev, _)| prev == header.prev_block_hash());
        if !follows || !chain.accepts(header, &hash) {
            return None;
        }
        batch.push((hash, work_from_target(&header.target())?));
    }
    (!batch.is_empty()).then_some(batch)
}

/// Block data served to each peer per minute. Far above what one syncing node can
/// verify, but it stops tiny requests from tying up our disk and uplink.
const SERVE_BYTES_PER_MINUTE: usize = 64 * 1024 * 1024;

/// Block data that may be on its way to a peer. What a peer does not read stays in our
/// memory until it disconnects, so it gets no more until it confirms what it was sent.
const MAX_UNCONFIRMED_BYTES: usize = 2 * MAX_RESPONSE_BYTES;

/// Per-peer allowance for answering block requests.
#[derive(Default)]
pub(crate) struct ServeBudget {
    used: HashMap<PeerId, Served>,
}

struct Served {
    /// Start of the current minute and bytes sent in it.
    window: (Instant, usize),
    /// Answers the peer has not confirmed yet, oldest first: the number it has to send
    /// back, and the size.
    unconfirmed: VecDeque<(u64, usize)>,
}

impl Served {
    fn unconfirmed_bytes(&self) -> usize {
        self.unconfirmed
            .iter()
            .fold(0, |sum, (_, bytes)| sum.saturating_add(*bytes))
    }
}

impl ServeBudget {
    /// Whether `peer` still has allowance. Ask before reading anything from disk.
    pub fn allows(&mut self, peer: PeerId, now: Instant) -> bool {
        let entry = self.used.entry(peer).or_insert_with(|| Served {
            window: (now, 0),
            unconfirmed: VecDeque::new(),
        });
        if now.duration_since(entry.window.0) >= Duration::from_secs(60) {
            entry.window = (now, 0);
        }
        entry.window.1 < SERVE_BYTES_PER_MINUTE && entry.unconfirmed_bytes() < MAX_UNCONFIRMED_BYTES
    }

    /// Count an answer. Send the returned number as a ping right after it: messages arrive
    /// in order, so the pong shows that the peer has read the answer.
    pub fn charge(&mut self, peer: PeerId, bytes: usize) -> u64 {
        let nonce = rand::random();
        if let Some(entry) = self.used.get_mut(&peer) {
            entry.window.1 = entry.window.1.saturating_add(bytes);
            entry.unconfirmed.push_back((nonce, bytes));
        }
        nonce
    }

    /// `peer` has read everything up to the answer with this number.
    pub fn confirm(&mut self, peer: &PeerId, nonce: u64) {
        if let Some(entry) = self.used.get_mut(peer) {
            if let Some(i) = entry.unconfirmed.iter().position(|(n, _)| *n == nonce) {
                entry.unconfirmed.drain(..=i);
            }
        }
    }

    /// The number that confirms everything sent to `peer`, to ask again if a ping was lost.
    pub fn last_unconfirmed(&self, peer: &PeerId) -> Option<u64> {
        self.used.get(peer)?.unconfirmed.back().map(|(n, _)| *n)
    }

    pub fn remove(&mut self, peer: &PeerId) {
        self.used.remove(peer);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    /// Easy enough to mine in a test. `HARD` has 16 times the work.
    const EASY: u32 = 0x207f_ffff;
    const HARD: u32 = 0x2007_ffff;

    /// Our own chain, as far as the sync needs to know it.
    struct Ours {
        height: u64,
        tip: Hash,
        stored: HashMap<Hash, Work>,
        minimum: Work,
        invalid: HashSet<Hash>,
    }

    impl ChainView for Ours {
        fn height(&self) -> u64 {
            self.height
        }
        fn work(&self) -> Option<Work> {
            self.work_of(&self.tip)
        }
        fn announced_work(&self) -> u64 {
            self.stored[&self.tip].as_u64()
        }
        fn minimum_work(&self) -> Work {
            self.minimum
        }
        fn work_of(&self, hash: &Hash) -> Option<Work> {
            self.stored.get(hash).copied()
        }
        fn accepts(&self, header: &BlockHeader, hash: &Hash) -> bool {
            header.meets_target() && !self.invalid.contains(hash)
        }
    }

    fn work(header: &BlockHeader) -> Work {
        work_from_target(&header.target()).unwrap()
    }

    fn total(chain: &[BlockHeader]) -> Work {
        chain.iter().fold(Work::zero(), |sum, h| sum + work(h))
    }

    /// `count` headers on top of `base`, which starts at height 0. `tag` makes them unique.
    fn grow(base: &[BlockHeader], count: usize, bits: u32, tag: u64) -> Vec<BlockHeader> {
        let mut chain = base.to_vec();
        for _ in 0..count {
            let prev = chain.last().map_or([0; 32], BlockHeader::hash);
            let mut header = BlockHeader::new(1, prev, [0; 32], tag, bits, 0);
            while !header.meets_target() {
                header.nonce += 1;
            }
            chain.push(header);
        }
        chain
    }

    impl Ours {
        fn new(chain: &[BlockHeader]) -> Self {
            let mut stored = HashMap::new();
            let mut sum = Work::zero();
            for header in chain {
                sum = sum + work(header);
                stored.insert(header.hash(), sum);
            }
            Self {
                height: chain.len() as u64 - 1,
                tip: chain.last().unwrap().hash(),
                stored,
                minimum: Work::zero(),
                invalid: HashSet::new(),
            }
        }
    }

    /// Peers that serve these chains honestly, and what we asked them for.
    #[derive(Default)]
    struct Network {
        chains: HashMap<PeerId, Vec<BlockHeader>>,
        heights: HashMap<Hash, usize>,
        headers_served: usize,
        blocks_served: usize,
    }

    impl Network {
        fn join(&mut self, sync: &mut SyncTracker, chain: &[BlockHeader]) -> PeerId {
            let peer = PeerId::random();
            sync.set_status(peer, chain.len() as u64 - 1, total(chain).as_u64());
            self.chains.insert(peer, chain.to_vec());
            self.heights
                .extend(chain.iter().enumerate().map(|(i, h)| (h.hash(), i)));
            peer
        }

        /// Answer requests until there are none.
        fn run(
            &mut self,
            sync: &mut SyncTracker,
            ours: &mut Ours,
            first: Option<Step>,
            now: Instant,
        ) {
            let mut next = first;
            while let Some(step) = next.take() {
                next = match step {
                    Step::AskHeaders(peer, from, to) => {
                        let chain = &self.chains[&peer];
                        let to = (to as usize).min(chain.len() - 1);
                        let headers = &chain[from as usize..=to];
                        self.headers_served += headers.len();
                        sync.on_headers(peer, headers, ours, now)
                    }
                    Step::AskBlocks(peer, hashes) => {
                        let mut delivery = Delivery::default();
                        for hash in hashes {
                            assert!(sync.awaits_blocks_from(&peer) && sync.asked_for(&hash));
                            let height = self.heights[&hash];
                            let header = &self.chains[&peer][height];
                            let sum = ours.stored[header.prev_block_hash()] + work(header);
                            if sum > ours.stored[&ours.tip] {
                                (ours.tip, ours.height) = (hash, height as u64);
                            }
                            ours.stored.insert(hash, sum);
                            delivery.blocks += 1;
                            self.blocks_served += 1;
                        }
                        sync.on_blocks(peer, delivery, ours, now)
                    }
                    Step::Activate(peer, hash) => {
                        (ours.tip, ours.height) = (hash, self.heights[&hash] as u64);
                        sync.activated(peer, true, ours, now)
                    }
                }
            }
        }
    }

    fn asked(step: &Option<Step>) -> Option<PeerId> {
        match step {
            Some(Step::AskHeaders(peer, ..) | Step::AskBlocks(peer, _)) => Some(*peer),
            _ => None,
        }
    }

    /// A chain with more work must win however far back it splits off, and even if it is
    /// shorter than ours.
    #[test]
    fn heavier_chain_is_found_below_a_deep_fork() {
        let shared = grow(&[], 3, EASY, 0);
        let mine = grow(&shared, 900, EASY, 1);
        let theirs = grow(&shared, 100, HARD, 2);
        assert!(total(&theirs) > total(&mine));

        let (mut sync, mut net, mut ours) =
            (SyncTracker::default(), Network::default(), Ours::new(&mine));
        net.join(&mut sync, &theirs);
        let now = Instant::now();
        let first = sync.tick(&ours, now);
        net.run(&mut sync, &mut ours, first, now);
        assert_eq!((ours.height, ours.tip), (102, theirs[102].hash()));
        assert_eq!(net.blocks_served, 100, "downloaded blocks we did not need");
        assert_eq!(sync.tick(&ours, now), None);
    }

    /// A longer chain with less work costs us a few headers, but never a block.
    #[test]
    fn lighter_chain_is_not_downloaded() {
        let shared = grow(&[], 3, EASY, 0);
        let mine = grow(&shared, 100, HARD, 1);
        let theirs = grow(&shared, 900, EASY, 2);
        assert!(total(&theirs) < total(&mine));

        let (mut sync, mut net, mut ours) =
            (SyncTracker::default(), Network::default(), Ours::new(&mine));
        net.join(&mut sync, &theirs);
        let now = Instant::now();
        let first = sync.tick(&ours, now);
        net.run(&mut sync, &mut ours, first, now);
        assert_eq!(ours.tip, mine.last().unwrap().hash());
        assert_eq!(net.blocks_served, 0);
        assert!(net.headers_served >= 900);
        assert_eq!(
            sync.tick(&ours, now),
            None,
            "asked the same peer again at once"
        );
    }

    /// A new node must not download anything until a chain has the work that the release
    /// demands, and must not exceed the request limit of its peers on the way.
    #[test]
    fn minimum_work_is_proven_before_the_download() {
        let theirs = grow(&[], 8_000, EASY, 0);
        let mut ours = Ours::new(&theirs[..1]);
        ours.minimum = total(&theirs[..7_900]);
        let (mut sync, mut net) = (SyncTracker::default(), Network::default());
        net.join(&mut sync, &theirs);

        let mut now = Instant::now();
        let first = sync.tick(&ours, now);
        net.run(&mut sync, &mut ours, first, now);
        assert_eq!(
            net.headers_served,
            REQUESTS_PER_TICK as usize * MAX_HEADERS as usize
        );
        assert_eq!(
            net.blocks_served, 0,
            "downloaded blocks of an unproven chain"
        );
        assert_eq!(
            (sync.lag(|| false), sync.lag(|| true)),
            (0, net.headers_served as u64)
        );

        while ours.height < 7_999 {
            now += Duration::from_secs(5);
            let step = sync.tick(&ours, now);
            assert!(step.is_some(), "stopped at height {}", ours.height);
            net.run(&mut sync, &mut ours, step, now);
        }
        assert_eq!(net.headers_served, 7_999, "fetched headers twice");

        // A chain that ends below the minimum is not downloaded at all.
        let mut ours = Ours::new(&theirs[..1]);
        ours.minimum = total(&theirs) + Work::one();
        let (mut sync, mut net) = (SyncTracker::default(), Network::default());
        net.join(&mut sync, &theirs);
        for i in 0..10 {
            let now = now + Duration::from_secs(5 * i);
            let step = sync.tick(&ours, now);
            net.run(&mut sync, &mut ours, step, now);
        }
        assert_eq!((ours.height, net.blocks_served), (0, 0));
    }

    /// Whatever a peer answers, if it does not bring us closer to the chain it claims to
    /// have, the next peer gets its turn.
    #[test]
    fn useless_answers_set_the_peer_aside() {
        let mine = grow(&[], 10, EASY, 0);
        let better = grow(&mine, 5, EASY, 1);
        let mut no_work = better[10..].to_vec();
        no_work[2].bits = 0x0300_0001;
        let mut gap = better[10..].to_vec();
        gap.remove(1);
        let foreign = grow(&[], 15, EASY, 7)[10..].to_vec();
        let too_many = grow(&better, 300, EASY, 1)[10..].to_vec();
        let answers: [(&str, &[BlockHeader]); 6] = [
            ("nothing", &[]),
            ("headers we have", &mine[..1]),
            ("a header without proof of work", &no_work),
            ("a gap", &gap),
            ("another chain", &foreign),
            ("more than we asked for", &too_many),
        ];
        for (what, headers) in answers {
            let ours = Ours::new(&mine);
            let mut sync = SyncTracker::default();
            let (liar, honest) = (PeerId::random(), PeerId::random());
            sync.set_status(liar, 14, u64::MAX);
            sync.set_status(honest, 14, total(&better).as_u64());
            let now = Instant::now();
            let mut step = sync.tick(&ours, now);
            assert_eq!(asked(&step), Some(liar));
            // "Another chain" is given the chance to show where it splits off.
            for _ in 0..3 {
                if asked(&step) == Some(liar) {
                    step = sync.on_headers(liar, headers, &ours, now);
                }
            }
            assert_eq!(asked(&step), Some(honest), "after {what}");
            for seconds in 1..30 {
                let step = sync.start(&ours, now + Duration::from_secs(seconds));
                assert_ne!(asked(&step), Some(liar), "after {what}");
            }
        }
    }

    #[test]
    fn invalid_or_missing_blocks_set_the_peer_aside() {
        let mine = grow(&[], 10, EASY, 0);
        let better = grow(&mine, 40, EASY, 1);
        let enough = Delivery {
            blocks: 40,
            bytes: 40_000,
            bad: false,
        };
        for (delivery, ok) in [
            (enough, true),
            (
                Delivery {
                    bad: true,
                    ..enough
                },
                false,
            ),
            (Delivery::default(), false),
            // One small block at a time would take forever.
            (
                Delivery {
                    blocks: 1,
                    ..enough
                },
                false,
            ),
            (
                Delivery {
                    blocks: 5,
                    bytes: 9 << 20,
                    bad: false,
                },
                true,
            ),
        ] {
            let mut ours = Ours::new(&mine);
            let mut sync = SyncTracker::default();
            let peer = PeerId::random();
            sync.set_status(peer, 49, total(&better).as_u64());
            let now = Instant::now();
            sync.tick(&ours, now);
            let step = sync.on_headers(peer, &better[10..], &ours, now);
            assert!(matches!(&step, Some(Step::AskBlocks(_, hashes)) if hashes.len() == 40));
            assert_eq!(sync.lag(|| false), 40);
            for header in &better[10..10 + delivery.blocks] {
                let sum = ours.stored[header.prev_block_hash()] + work(header);
                ours.stored.insert(header.hash(), sum);
            }
            sync.on_blocks(peer, delivery, &ours, now);
            assert_eq!(sync.peers[&peer].is_cooling(now), !ok, "{delivery:?}");
        }
    }

    #[test]
    fn status_reports_how_far_behind_the_node_is() {
        let status = SyncStatus::default();
        assert!(!status.is_syncing());
        status.set(100, SyncStatus::TOLERANCE);
        assert!(!status.is_syncing());
        assert_eq!(status.progress(), 1.0);
        status.set(100, 300);
        assert!(status.is_syncing());
        assert_eq!((status.height(), status.progress()), (100, 0.25));
    }

    /// Cheap headers must not make a synced node look unready, or a load balancer would take it
    /// out of service. A node whose own tip is old does report that it is syncing.
    #[test]
    fn only_a_proven_chain_counts_as_lag() {
        let mine = grow(&[], 10, EASY, 0);
        let better = grow(&mine, 5, EASY, 1);
        let ours = Ours::new(&mine);
        let mut sync = SyncTracker::default();
        assert_eq!(sync.lag(|| true), 0);
        let peer = PeerId::random();
        sync.set_status(peer, 14, total(&better).as_u64());
        let now = Instant::now();
        assert_eq!(asked(&sync.tick(&ours, now)), Some(peer));
        assert_eq!(sync.lag(|| false), 0);
        assert!(sync.lag(|| true) > SyncStatus::TOLERANCE);
        assert!(sync.on_headers(peer, &better[10..], &ours, now).is_some());
        assert_eq!(sync.lag(|| false), 5);
    }

    /// A peer that claims an absurd height and never answers must not keep the node from
    /// syncing with an honest one.
    #[test]
    fn stalling_peer_is_set_aside() {
        let mine = grow(&[], 2, EASY, 0);
        let better = grow(&mine, 1_000, EASY, 1);
        let mut ours = Ours::new(&mine);
        let (mut sync, mut net) = (SyncTracker::default(), Network::default());
        let liar = PeerId::random();
        sync.set_status(liar, u64::MAX, u64::MAX);
        net.join(&mut sync, &better);
        let mut now = Instant::now();
        let mut turns = 0;
        while ours.height < 1_001 {
            let step = sync.tick(&ours, now);
            if asked(&step) == Some(liar) {
                turns += 1;
            } else {
                net.run(&mut sync, &mut ours, step, now);
            }
            now += Duration::from_secs(5);
        }
        assert_eq!(turns, 1, "went back to the stalling peer");
    }

    /// With one or two peers, some lost answers must not lead to ever longer pauses.
    #[test]
    fn small_network_is_never_locked_out() {
        let mine = grow(&[], 2, EASY, 0);
        let ours = Ours::new(&mine);
        for count in [1, 2] {
            let mut sync = SyncTracker::default();
            let peers: Vec<_> = (0..count).map(|_| PeerId::random()).collect();
            for peer in &peers {
                sync.set_status(*peer, 50, 1_000);
            }
            let mut now = Instant::now();
            let mut last_turn = HashMap::new();
            for _ in 0..2_000 {
                if let Some(peer) = asked(&sync.tick(&ours, now)) {
                    if let Some(previous) = last_turn.insert(peer, now) {
                        let pause = now.duration_since(previous);
                        assert!(
                            pause <= Duration::from_secs(60),
                            "{count} peer(s): {pause:?}"
                        );
                    }
                }
                now += Duration::from_secs(5);
            }
            assert_eq!(last_turn.len(), count);
        }
    }

    /// A slow connection is asked for less at a time instead of being given up on.
    #[test]
    fn slow_peer_gets_smaller_requests() {
        let mine = grow(&[], 2, EASY, 0);
        let better = grow(&mine, 200, EASY, 1);
        let ours = Ours::new(&mine);
        let mut sync = SyncTracker::default();
        let peer = PeerId::random();
        sync.set_status(peer, 201, total(&better).as_u64());
        let mut now = Instant::now();
        let mut sizes = Vec::new();
        while sizes.len() < 9 {
            let mut step = sync.tick(&ours, now);
            if matches!(step, Some(Step::AskHeaders(..))) {
                step = sync.on_headers(peer, &better[2..], &ours, now);
            }
            if let Some(Step::AskBlocks(_, hashes)) = step {
                sizes.push(hashes.len());
            }
            now += Duration::from_secs(5);
        }
        assert_eq!(sizes, [128, 64, 32, 16, 8, 4, 2, 1, 1]);
    }

    #[test]
    fn a_block_never_lowers_the_known_height() {
        let ours = Ours::new(&grow(&[], 11, EASY, 0));
        let mut sync = SyncTracker::default();
        let peer = PeerId::random();
        sync.set_status(peer, 500, 1_000);
        sync.saw_block(peer, 20, 40);
        assert_eq!(
            sync.start(&ours, Instant::now()),
            Some(Step::AskHeaders(peer, 11, 266))
        );
        assert_eq!(
            (sync.peers[&peer].height, sync.peers[&peer].work),
            (500, 1_000)
        );
        // The peer itself may correct its height, for example after a reorg.
        sync.set_status(peer, 20, 40);
        assert_eq!(sync.peers[&peer].height, 20);
    }

    #[test]
    fn unsolicited_answers_are_ignored() {
        let mine = grow(&[], 2, EASY, 0);
        let better = grow(&mine, 5, EASY, 1);
        let ours = Ours::new(&mine);
        let mut sync = SyncTracker::default();
        let (peer, stranger) = (PeerId::random(), PeerId::random());
        let now = Instant::now();
        assert_eq!(sync.on_headers(stranger, &better[2..], &ours, now), None);
        sync.set_status(peer, 6, total(&better).as_u64());
        assert_eq!(asked(&sync.tick(&ours, now)), Some(peer));
        assert_eq!(sync.on_headers(stranger, &better[2..], &ours, now), None);
        assert!(!sync.awaits_blocks_from(&peer));
        assert!(sync.on_headers(peer, &better[2..], &ours, now).is_some());
        assert!(sync.awaits_blocks_from(&peer) && !sync.awaits_blocks_from(&stranger));
        assert_eq!(
            sync.on_blocks(stranger, Delivery::default(), &ours, now),
            None
        );
        assert!(!sync.asked_for(&better[1].hash()) && sync.asked_for(&better[2].hash()));
        sync.remove(&peer);
        assert!(!sync.awaits_blocks_from(&peer));
    }

    /// Blocks of a better branch may all be stored already, for example after a crash.
    #[test]
    fn stored_better_branch_is_activated() {
        let shared = grow(&[], 2, EASY, 0);
        let mine = grow(&shared, 3, EASY, 1);
        let theirs = grow(&shared, 5, EASY, 2);
        let mut ours = Ours::new(&mine);
        ours.stored.extend(Ours::new(&theirs).stored);
        let (mut sync, mut net) = (SyncTracker::default(), Network::default());
        let peer = net.join(&mut sync, &theirs);
        let now = Instant::now();
        let first = sync.tick(&ours, now);
        net.run(&mut sync, &mut ours, first, now);
        assert_eq!((ours.tip, net.blocks_served), (theirs[6].hash(), 0));

        // If that fails, the block is invalid, and so is everything the peer can offer.
        let mut ours = Ours::new(&mine);
        ours.invalid.insert(theirs[4].hash());
        let mut sync = SyncTracker::default();
        sync.set_status(peer, 6, total(&theirs).as_u64());
        sync.tick(&ours, now);
        assert_eq!(
            sync.on_headers(peer, &theirs[5..], &ours, now),
            Some(Step::AskHeaders(peer, 1, 6))
        );
        assert_eq!(sync.on_headers(peer, &theirs[1..], &ours, now), None);
        assert!(sync.peers[&peer].is_cooling(now));
    }

    #[test]
    fn serving_is_bounded_per_peer_and_minute() {
        let (greedy, other) = (PeerId::random(), PeerId::random());
        let mut budget = ServeBudget::default();
        let now = Instant::now();
        let response = 12 * 1024 * 1024;
        let served = (0..100)
            .filter(|_| {
                let ok = budget.allows(greedy, now);
                if ok {
                    let nonce = budget.charge(greedy, response);
                    budget.confirm(&greedy, nonce);
                }
                ok
            })
            .count();
        assert_eq!(served, SERVE_BYTES_PER_MINUTE.div_ceil(response));
        assert!(budget.allows(other, now));
        assert!(budget.allows(greedy, now + Duration::from_secs(60)));
    }

    /// Whatever a peer does not read waits in our memory.
    #[test]
    fn a_peer_that_reads_nothing_gets_no_more_blocks() {
        let peer = PeerId::random();
        let mut budget = ServeBudget::default();
        let start = Instant::now();
        let mut sent = 0;
        for second in 0..3_600 {
            if budget.allows(peer, start + Duration::from_secs(second)) {
                budget.charge(peer, MAX_RESPONSE_BYTES);
                sent += MAX_RESPONSE_BYTES;
            }
        }
        assert!(sent <= 3 * MAX_RESPONSE_BYTES, "{} MiB are waiting", sent >> 20);
    }

    #[test]
    fn confirmed_answers_make_room_for_more() {
        let peer = PeerId::random();
        let mut budget = ServeBudget::default();
        let now = Instant::now();
        assert!(budget.allows(peer, now));
        let first = budget.charge(peer, MAX_RESPONSE_BYTES);
        let second = budget.charge(peer, MAX_RESPONSE_BYTES);
        assert!(!budget.allows(peer, now));
        budget.confirm(&peer, first.wrapping_add(second) ^ 1);
        assert!(!budget.allows(peer, now), "accepted an invented number");
        budget.confirm(&peer, first);
        assert!(budget.allows(peer, now));
        assert_eq!(budget.last_unconfirmed(&peer), Some(second));
        budget.confirm(&peer, second);
        assert_eq!(budget.last_unconfirmed(&peer), None);
    }

    /// A peer that disconnects in time to avoid being set aside, and comes back at once with
    /// the best claim, must not keep the node from syncing with an honest one.
    #[test]
    fn reconnecting_does_not_buy_another_turn() {
        let mine = grow(&[], 2, EASY, 0);
        let better = grow(&mine, 20, EASY, 1);
        let ours = Ours::new(&mine);
        let mut sync = SyncTracker::default();
        let (mut liar, honest) = (PeerId::random(), PeerId::random());
        sync.set_status(liar, u64::MAX, u64::MAX);
        sync.set_status(honest, 21, total(&better).as_u64());
        let mut now = Instant::now();
        let mut step = sync.tick(&ours, now);
        for _ in 0..100 {
            if asked(&step) == Some(honest) {
                return;
            }
            now += Duration::from_secs(5);
            sync.remove(&liar);
            liar = PeerId::random();
            sync.set_status(liar, u64::MAX, u64::MAX);
            step = sync.start(&ours, now);
        }
        panic!("the honest peer was never asked");
    }
}
