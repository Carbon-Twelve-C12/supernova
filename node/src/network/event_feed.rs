//! Hands events from the swarm thread to the event loop over a bounded channel.
//!
//! The swarm thread must never block on the event loop, so something has to give when
//! the channel is full. Messages may be dropped. Connection events may not: a missed
//! "closed" leaves a ghost peer holding a slot. They wait here instead, and nothing may
//! pass them, because a message that arrives before its sender's "connected" looks like
//! it came from a peer that was refused.

use std::collections::VecDeque;
use std::sync::Arc;

use libp2p::PeerId;
use tokio::sync::mpsc::{self, error::TrySendError};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// An event on its way to the event loop. Keep it until the event has been handled: the
/// bytes it carries count against the budget until it is dropped.
pub(crate) struct Queued<T> {
    pub event: T,
    _bytes: Option<OwnedSemaphorePermit>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Change {
    /// `first` if the peer had no other connection.
    Connected {
        first: bool,
    },
    Subscribed,
    Closed,
}

struct Waiting<T> {
    peer: PeerId,
    change: Change,
    event: T,
}

pub(crate) struct EventFeed<T> {
    tx: mpsc::Sender<Queued<T>>,
    /// Holds at most one event of each kind per peer.
    waiting: VecDeque<Waiting<T>>,
    bytes: Arc<Semaphore>,
}

impl<T> EventFeed<T> {
    /// A feed that holds up to `capacity` events carrying up to `max_bytes` together.
    pub fn new(capacity: usize, max_bytes: usize) -> (Self, mpsc::Receiver<Queued<T>>) {
        let (tx, rx) = mpsc::channel(capacity);
        let feed = Self {
            tx,
            waiting: VecDeque::new(),
            bytes: Arc::new(Semaphore::new(max_bytes)),
        };
        (feed, rx)
    }

    /// A connection to `peer` opened, which now has `open` of them.
    pub fn connected(&mut self, peer: PeerId, open: u32, event: T) {
        // One is enough to tell the event loop that the peer is there.
        if !self.is_waiting(&peer, |c| matches!(c, Change::Connected { .. })) {
            self.push(peer, Change::Connected { first: open <= 1 }, event);
        }
    }

    /// `peer` announced a topic the event loop reacts to.
    pub fn subscribed(&mut self, peer: PeerId, event: T) {
        if !self.is_waiting(&peer, |c| c == Change::Subscribed) {
            self.push(peer, Change::Subscribed, event);
        }
    }

    /// The last connection to `peer` closed.
    pub fn closed(&mut self, peer: PeerId, event: T) {
        let mut never_seen = false;
        self.waiting.retain(|w| {
            let obsolete = w.peer == peer && w.change != Change::Closed;
            never_seen |= obsolete && w.change == Change::Connected { first: true };
            !obsolete
        });
        // Peers that come and go while the event loop is busy must not pile up here.
        if !never_seen && !self.is_waiting(&peer, |c| c == Change::Closed) {
            self.push(peer, Change::Closed, event);
        }
    }

    /// Hand over an event that may be lost. Returns `false` if it was, which is always
    /// the case while connection events are waiting.
    #[must_use]
    pub fn offer(&mut self, event: T, bytes: usize) -> bool {
        self.flush();
        if !self.waiting.is_empty() {
            return false;
        }
        let Some(permit) = u32::try_from(bytes)
            .ok()
            .and_then(|n| Arc::clone(&self.bytes).try_acquire_many_owned(n).ok())
        else {
            return false;
        };
        self.tx
            .try_send(Queued {
                event,
                _bytes: Some(permit),
            })
            .is_ok()
    }

    /// Wait until the channel has room for the next waiting event and send it. Never
    /// completes if none is waiting. Cancel safe.
    pub async fn deliver(&mut self) {
        if self.waiting.is_empty() {
            std::future::pending::<()>().await;
        }
        match self.tx.reserve().await {
            Ok(permit) => {
                if let Some(Waiting { event, .. }) = self.waiting.pop_front() {
                    permit.send(Queued {
                        event,
                        _bytes: None,
                    });
                }
            }
            // The event loop is gone, and with it everybody who could be told.
            Err(_) => self.waiting.clear(),
        }
    }

    fn is_waiting(&self, peer: &PeerId, change: impl Fn(Change) -> bool) -> bool {
        self.waiting
            .iter()
            .any(|w| w.peer == *peer && change(w.change))
    }

    fn push(&mut self, peer: PeerId, change: Change, event: T) {
        self.waiting.push_back(Waiting {
            peer,
            change,
            event,
        });
        self.flush();
    }

    /// Send as many waiting events as fit right now.
    fn flush(&mut self) {
        while !self.waiting.is_empty() {
            match self.tx.try_reserve() {
                Ok(permit) => {
                    if let Some(Waiting { event, .. }) = self.waiting.pop_front() {
                        permit.send(Queued {
                            event,
                            _bytes: None,
                        });
                    }
                }
                Err(TrySendError::Full(())) => return,
                Err(TrySendError::Closed(())) => self.waiting.clear(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::FutureExt;

    #[derive(Debug, PartialEq, Eq, Clone, Copy)]
    enum Event {
        Up(PeerId),
        Topic(PeerId),
        Down(PeerId),
        Message(PeerId),
        Other,
    }
    use Event::{Down, Message, Other, Topic, Up};

    const PLENTY: usize = 1 << 20;

    /// Take everything the feed can deliver right now.
    fn drain(feed: &mut EventFeed<Event>, rx: &mut mpsc::Receiver<Queued<Event>>) -> Vec<Event> {
        let mut out = Vec::new();
        loop {
            while let Ok(queued) = rx.try_recv() {
                out.push(queued.event);
            }
            if feed.deliver().now_or_never().is_none() {
                return out;
            }
        }
    }

    /// The channel is full when the peer connects and has room again when its message
    /// arrives. The message must not slip into that room ahead of the connection.
    #[test]
    fn message_cannot_overtake_its_senders_connection() {
        let peer = PeerId::random();
        let (mut feed, mut rx) = EventFeed::new(1, PLENTY);
        assert!(feed.offer(Other, 0));
        feed.connected(peer, 1, Up(peer));

        assert!(!feed.offer(Message(peer), 0), "no room yet");
        assert_eq!(rx.try_recv().ok().map(|q| q.event), Some(Other));
        assert!(!feed.offer(Message(peer), 0), "the connection goes first");

        assert_eq!(drain(&mut feed, &mut rx), [Up(peer)]);
        assert!(feed.offer(Message(peer), 0));
        assert_eq!(drain(&mut feed, &mut rx), [Message(peer)]);
    }

    /// Room in the channel is the only thing a waiting event may depend on.
    #[tokio::test]
    async fn waiting_events_are_delivered_as_soon_as_there_is_room() {
        let peers: Vec<PeerId> = (0..5).map(|_| PeerId::random()).collect();
        let (mut feed, mut rx) = EventFeed::new(1, PLENTY);
        for peer in &peers {
            feed.connected(*peer, 1, Up(*peer));
        }
        let receive = async {
            let mut got = Vec::new();
            while got.len() < peers.len() {
                got.extend(rx.recv().await.map(|q| q.event));
            }
            got
        };
        let deliver = async {
            loop {
                feed.deliver().await;
            }
        };
        let got = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::select! {
                got = receive => got,
                () = deliver => Vec::new(),
            }
        })
        .await
        .expect("nothing woke the feed");
        assert_eq!(got, peers.iter().copied().map(Up).collect::<Vec<_>>());
    }

    #[test]
    fn nothing_piles_up_while_the_event_loop_is_busy() {
        let known = PeerId::random();
        let (mut feed, mut rx) = EventFeed::new(1, PLENTY);
        feed.connected(known, 1, Up(known));
        for _ in 0..10_000 {
            let passer_by = PeerId::random();
            feed.connected(passer_by, 1, Up(passer_by));
            feed.subscribed(passer_by, Topic(passer_by));
            feed.closed(passer_by, Down(passer_by));
            // The same for a peer the event loop has already heard of.
            feed.closed(known, Down(known));
            feed.connected(known, 1, Up(known));
            feed.subscribed(known, Topic(known));
            feed.connected(known, 2, Up(known));
            feed.subscribed(known, Topic(known));
        }
        assert!(feed.waiting.len() <= 3, "{} waiting", feed.waiting.len());
        // It has to forget the old connection before it learns of the new one.
        assert_eq!(
            drain(&mut feed, &mut rx),
            [Up(known), Down(known), Up(known), Topic(known)]
        );
    }

    /// The first connection was already announced, so dropping the news of the second
    /// must not also drop the news that both are gone.
    #[test]
    fn closing_is_reported_for_a_peer_the_event_loop_knows() {
        let peer = PeerId::random();
        let (mut feed, mut rx) = EventFeed::new(1, PLENTY);
        feed.connected(peer, 1, Up(peer));
        feed.connected(peer, 2, Up(peer));
        feed.closed(peer, Down(peer));
        assert_eq!(drain(&mut feed, &mut rx), [Up(peer), Down(peer)]);
    }

    #[test]
    fn queued_messages_are_bounded_by_size() {
        let peer = PeerId::random();
        let (mut feed, mut rx) = EventFeed::new(100, 10);
        assert!(feed.offer(Message(peer), 6));
        assert!(!feed.offer(Message(peer), 6));
        assert!(feed.offer(Message(peer), 4));
        // Connection events carry no payload and are not held back by it.
        feed.connected(peer, 1, Up(peer));

        let first = rx.try_recv().expect("queued");
        assert!(!feed.offer(Message(peer), 6), "still being handled");
        drop(first);
        assert!(feed.offer(Message(peer), 6));
    }

    #[test]
    fn a_stopped_event_loop_leaves_nothing_behind() {
        let (mut feed, rx) = EventFeed::new(1, PLENTY);
        feed.connected(PeerId::random(), 1, Other);
        feed.connected(PeerId::random(), 1, Other);
        assert_eq!(feed.waiting.len(), 1);
        drop(rx);
        assert!(!feed.offer(Other, 0));
        assert!(feed.waiting.is_empty());
    }
}
