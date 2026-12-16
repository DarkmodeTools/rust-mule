//! Live FIFO admission. Never hold the queue lock across an await.
//! Only a waiting stream that lost its transport may reclaim its ordering.
//! A disconnected peer never owns a slot and cannot displace an active peer.
use std::{
    collections::VecDeque,
    num::NonZeroU16,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::watch, time::Instant};

const MAX_WAITERS: usize = 128;
const RECONNECT_GRACE: Duration = Duration::from_secs(60);

// SAM supplies the remote destination. A self-asserted HELLO hash cannot
// establish continuity between two streams.
#[derive(PartialEq, Eq)]
struct Key(String, [u8; 16]);

struct Member {
    key: Option<Key>,
    order: u64,
    rank: watch::Sender<u16>,
}

#[derive(Default)]
struct State {
    live: Vec<Member>,
    recent: VecDeque<(Instant, Key, u64)>,
    next: u64,
}

pub(crate) struct Queue {
    slots: usize,
    state: Mutex<State>,
}

// Never log SAM destinations.
impl std::fmt::Debug for Queue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UploadQueue")
            .field("slots", &self.slots)
            .finish_non_exhaustive()
    }
}

pub(crate) struct Ticket {
    queue: Arc<Queue>,
    rank: watch::Receiver<u16>,
    order: u64,
    disconnected: bool,
}

impl Queue {
    pub(super) fn new(slots: NonZeroU16) -> Self {
        Self {
            slots: slots.get().into(),
            state: Mutex::default(),
        }
    }

    pub(super) fn join(self: &Arc<Self>, peer: Option<&str>, hash: [u8; 16]) -> Option<Ticket> {
        let key = peer.map(|dest| Key(dest.to_owned(), hash));
        let mut state = super::recover_lock(&self.state, "upload queue");
        if state.live.len() >= self.slots + MAX_WAITERS
            || (key.is_some() && state.live.iter().any(|m| m.key == key))
        {
            return None;
        }
        let now = Instant::now();
        state.recent.retain(|(until, _, _)| *until > now);
        let previous = state
            .recent
            .iter()
            .position(|(_, k, _)| Some(k) == key.as_ref())
            .and_then(|i| state.recent.remove(i));
        let order = if let Some((_, _, order)) = previous {
            order
        } else {
            state.next = state.next.checked_add(1)?;
            state.next
        };
        let index = state
            .live
            .iter()
            .enumerate()
            .skip(self.slots)
            .find(|(_, m)| m.order > order)
            .map_or(state.live.len(), |(i, _)| i);
        let (tx, rank) = watch::channel((index + 1).saturating_sub(self.slots) as u16);
        state.live.insert(
            index,
            Member {
                key,
                order,
                rank: tx,
            },
        );
        self.refresh(&state, index + 1);
        Some(Ticket {
            queue: self.clone(),
            rank,
            order,
            disconnected: false,
        })
    }

    fn refresh(&self, state: &State, start: usize) {
        for (i, m) in state
            .live
            .iter()
            .enumerate()
            .skip(start.max(self.slots - 1))
        {
            m.rank.send_replace((i + 1 - self.slots) as u16);
        }
    }
}

impl Ticket {
    pub(crate) fn rank(&mut self) -> u16 {
        *self.rank.borrow_and_update()
    }
    pub(crate) async fn changed(&mut self) {
        let _ = self.rank.changed().await;
    }
    pub(crate) fn disconnected(&mut self) {
        self.disconnected = true;
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let mut state = super::recover_lock(&self.queue.state, "upload queue");
        let Some(index) = state.live.iter().position(|m| m.order == self.order) else {
            return;
        };
        let member = state.live.remove(index);
        if self.disconnected
            && index >= self.queue.slots
            && let Some(key) = member.key
        {
            if state.recent.len() >= MAX_WAITERS {
                state.recent.pop_front();
            }
            state
                .recent
                .push_back((Instant::now() + RECONNECT_GRACE, key, member.order));
        }
        self.queue.refresh(&state, index);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn returning_peer_keeps_order_only_for_same_destination_and_file_within_grace() {
        let queue = Arc::new(Queue::new(NonZeroU16::MIN));
        let active = queue.join(Some("active"), [0; 16]).unwrap();
        let mut first = queue.join(Some("first"), [1; 16]).unwrap();
        let mut next = queue.join(Some("next"), [2; 16]).unwrap();
        assert!(queue.join(Some("first"), [1; 16]).is_none());
        first.disconnected();
        drop(first);
        assert_eq!(next.rank(), 1);
        assert_eq!(queue.join(Some("first"), [3; 16]).unwrap().rank(), 2);
        assert_eq!(queue.join(Some("other"), [1; 16]).unwrap().rank(), 2);
        let mut restored = queue.join(Some("first"), [1; 16]).unwrap();
        assert_eq!(restored.rank(), 1);
        assert_eq!(next.rank(), 2);
        restored.disconnected();
        drop(restored);
        tokio::time::advance(RECONNECT_GRACE).await;
        assert_eq!(queue.join(Some("first"), [1; 16]).unwrap().rank(), 2);
        drop(active);
        assert_eq!(next.rank(), 0);
    }

    #[test]
    fn dropped_waiter_cannot_preempt_a_promoted_peer() {
        let queue = Arc::new(Queue::new(NonZeroU16::MIN));
        let active = queue.join(None, [0; 16]).unwrap();
        let mut lost = queue.join(Some("lost"), [1; 16]).unwrap();
        let mut promoted = queue.join(Some("next"), [2; 16]).unwrap();
        lost.disconnected();
        drop(lost);
        drop(active);
        let mut returning = queue.join(Some("lost"), [1; 16]).unwrap();
        assert_eq!(promoted.rank(), 0);
        assert_eq!(returning.rank(), 1);
    }
}
