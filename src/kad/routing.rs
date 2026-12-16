use crate::{kad::KadId, nodes::imule::ImuleNode};
use std::collections::{BTreeMap, HashMap};
use tokio::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct NodeState {
    pub node: ImuleNode,
    pub dest_b64: String,
    pub last_seen: Instant,
    /// Optional vendor/agent string learned from Kad2 HELLO tags.
    ///
    /// This is not persisted to disk (nodes.dat is iMule format); it is a runtime hint to
    /// distinguish rust-mule peers from iMule/aMule peers for feature gating/debugging.
    pub peer_agent: Option<String>,
    /// Last time we received *any* packet from this destination.
    pub last_inbound: Option<Instant>,
    pub last_queried: Option<Instant>,
    pub last_bootstrap: Option<Instant>,
    pub last_hello: Option<Instant>,
    pub received_hello: bool,
    pub needs_hello: bool,
    pub failures: u32,
}

/// Minimal Kademlia routing table.
///
/// This is not a full bucketed Kademlia implementation yet; it is a stable in-memory set of
/// known nodes with helpers to pick the closest peers for lookups and to snapshot/persist nodes.
#[derive(Debug)]
pub struct RoutingTable {
    my_id: KadId,
    by_id: BTreeMap<KadId, NodeState>,
    by_dest: HashMap<String, KadId>,
    bucket_activity: Vec<Option<Instant>>,
    bucket_last_refresh: Vec<Option<Instant>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpsertOutcome {
    Inserted,
    Updated,
    IgnoredZeroId,
    IgnoredSelf,
    /// A protected ID, key, version or destination prevented this claim.
    IgnoredConflict,
}

impl UpsertOutcome {
    pub(crate) fn accepted(self) -> bool {
        matches!(self, Self::Inserted | Self::Updated)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerHealthClass {
    Unknown,
    Verified,
    Stable,
    Unreliable,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PeerHealthCounts {
    pub unknown: usize,
    pub verified: usize,
    pub stable: usize,
    pub unreliable: usize,
}

impl RoutingTable {
    pub fn new(my_id: KadId) -> Self {
        Self {
            my_id,
            by_id: BTreeMap::new(),
            by_dest: HashMap::new(),
            bucket_activity: vec![None; BUCKET_COUNT],
            bucket_last_refresh: vec![None; BUCKET_COUNT],
        }
    }

    /// Apply the same ID and destination ownership rules to persisted
    /// contacts and bootstrap discoveries as to live routing updates.
    pub(crate) fn from_nodes(my_id: KadId, nodes: impl IntoIterator<Item = ImuleNode>) -> Self {
        let mut routing = Self::new(my_id);
        let now = Instant::now();
        for node in nodes {
            routing.upsert(node, now);
        }
        routing
    }

    pub fn len(&self) -> usize {
        self.by_id.len()
    }

    pub fn my_id(&self) -> KadId {
        self.my_id
    }

    pub fn is_empty(&self) -> bool {
        self.by_id.is_empty()
    }

    pub fn live_count(&self) -> usize {
        self.by_id
            .values()
            .filter(|st| st.last_inbound.is_some())
            .count()
    }

    pub fn live_count_recent(&self, now: Instant, window: Duration) -> usize {
        self.by_id
            .values()
            .filter(|st| is_recent_inbound(st, now, window))
            .count()
    }

    pub fn peer_health_counts(&self, now: Instant) -> PeerHealthCounts {
        let mut counts = PeerHealthCounts::default();
        for st in self.by_id.values() {
            match classify_peer_health(st, now) {
                PeerHealthClass::Unknown => counts.unknown += 1,
                PeerHealthClass::Verified => counts.verified += 1,
                PeerHealthClass::Stable => counts.stable += 1,
                PeerHealthClass::Unreliable => counts.unreliable += 1,
            }
        }
        counts
    }

    pub fn peer_health_class_by_dest(
        &self,
        dest_b64: &str,
        now: Instant,
    ) -> Option<PeerHealthClass> {
        let st = self.get_by_dest(dest_b64)?;
        Some(classify_peer_health(st, now))
    }

    pub fn contains_id(&self, id: KadId) -> bool {
        self.by_id.contains_key(&id)
    }

    pub fn get_by_id(&self, id: KadId) -> Option<&NodeState> {
        self.by_id.get(&id)
    }

    pub fn get_by_dest(&self, dest_b64: &str) -> Option<&NodeState> {
        let id = self.by_dest.get(dest_b64)?;
        self.by_id.get(id)
    }

    pub fn id_for_dest(&self, dest_b64: &str) -> Option<KadId> {
        self.by_dest.get(dest_b64).copied()
    }

    pub fn get_mut_by_dest(&mut self, dest_b64: &str) -> Option<&mut NodeState> {
        let id = *self.by_dest.get(dest_b64)?;
        self.by_id.get_mut(&id)
    }

    pub fn upsert(&mut self, node: ImuleNode, now: Instant) -> UpsertOutcome {
        let id = KadId(node.client_id);
        if id.is_zero() {
            return UpsertOutcome::IgnoredZeroId;
        }
        if id == self.my_id {
            return UpsertOutcome::IgnoredSelf;
        }

        let dest_b64 = node.udp_dest_b64();
        // Decide ownership before changing either index. In particular a
        // refused move must leave the claimant's old reverse entry intact.
        let displaced = self
            .by_dest
            .get(&dest_b64)
            .copied()
            .filter(|owner| *owner != id);
        if let Some(owner) = displaced.and_then(|owner| self.by_id.get(&owner))
            && (owner.node.verified
                || (!node.verified && owner.node.kad_version >= node.kad_version))
        {
            return UpsertOutcome::IgnoredConflict;
        }

        if let Some(old) = self.by_id.get_mut(&id) {
            let moving = old.dest_b64 != dest_b64;
            let legacy = (1..6).contains(&old.node.kad_version) && old.received_hello;
            if moving && (old.node.verified || node.kad_version < old.node.kad_version) {
                return UpsertOutcome::IgnoredConflict;
            }
            if old.node.udp_key != 0 && node.udp_key != 0 && old.node.udp_key != node.udp_key {
                return UpsertOutcome::IgnoredConflict;
            }
            if legacy && (moving || old.node.kad_version != node.kad_version) {
                return UpsertOutcome::IgnoredConflict;
            }

            if !moving {
                // A legacy contact that completed HELLO can only refresh timers.
                if !legacy {
                    old.node.kad_version = old.node.kad_version.max(node.kad_version);
                    old.node.verified |= node.verified;
                    if node.udp_key != 0 && old.node.udp_key == 0 {
                        old.node.udp_key = node.udp_key;
                        old.node.udp_key_ip = node.udp_key_ip;
                    }
                }
                old.last_seen = now;
                old.failures = 0;
                self.touch_bucket_by_id(id, now);
                return UpsertOutcome::Updated;
            }
        }

        // Fresh IDs and accepted moves both start with only the new
        // endpoint's credentials. Never transfer health or HELLO state.
        let state = NodeState {
            node,
            dest_b64: dest_b64.clone(),
            last_seen: now,
            peer_agent: None,
            last_inbound: None,
            last_queried: None,
            last_bootstrap: None,
            last_hello: None,
            received_hello: false,
            needs_hello: true,
            failures: 0,
        };
        if let Some(owner) = displaced {
            self.by_id.remove(&owner);
        }
        let outcome = if let Some(old) = self.by_id.insert(id, state) {
            self.by_dest.remove(&old.dest_b64);
            UpsertOutcome::Updated
        } else {
            UpsertOutcome::Inserted
        };
        self.by_dest.insert(dest_b64, id);
        self.touch_bucket_by_id(id, now);
        outcome
    }

    pub fn mark_seen_by_dest(&mut self, dest_b64: &str, now: Instant) {
        if let Some(st) = self.get_mut_by_dest(dest_b64) {
            st.last_seen = now;
            st.last_inbound = Some(now);
            st.failures = 0;
            let id = KadId(st.node.client_id);
            self.touch_bucket_by_id(id, now);
        }
    }

    pub fn mark_queried_by_dest(&mut self, dest_b64: &str, now: Instant) {
        if let Some(st) = self.get_mut_by_dest(dest_b64) {
            st.last_queried = Some(now);
        }
    }

    pub fn mark_bootstrap_sent_by_dest(&mut self, dest_b64: &str, now: Instant) {
        if let Some(st) = self.get_mut_by_dest(dest_b64) {
            st.last_bootstrap = Some(now);
        }
    }

    pub fn mark_hello_sent_by_dest(&mut self, dest_b64: &str, now: Instant) {
        if let Some(st) = self.get_mut_by_dest(dest_b64) {
            st.last_hello = Some(now);
            st.needs_hello = false;
        }
    }

    pub fn mark_received_hello_by_dest(&mut self, dest_b64: &str, now: Instant) {
        if let Some(st) = self.get_mut_by_dest(dest_b64) {
            st.received_hello = true;
            st.needs_hello = false;
            st.last_seen = now;
            st.last_inbound = Some(now);
            st.failures = 0;
            let id = KadId(st.node.client_id);
            self.touch_bucket_by_id(id, now);
        }
    }

    pub fn mark_failure_by_dest(&mut self, dest_b64: &str) {
        if let Some(st) = self.get_mut_by_dest(dest_b64) {
            st.failures = st.failures.saturating_add(1);
        }
    }

    pub fn update_sender_keys_by_dest(
        &mut self,
        dest_b64: &str,
        now: Instant,
        sender_verify_key: u32,
        my_dest_hash: u32,
        verified: bool,
    ) {
        let id = match self.by_dest.get(dest_b64).copied() {
            Some(id) => id,
            None => return,
        };
        if let Some(st) = self.by_id.get_mut(&id) {
            st.last_seen = now;
            st.last_inbound = Some(now);
            st.failures = 0;
            if sender_verify_key != 0 && st.node.udp_key != sender_verify_key {
                st.node.udp_key = sender_verify_key;
                st.node.udp_key_ip = my_dest_hash;
            }
            if verified {
                st.node.verified = true;
            }
        }
        self.touch_bucket_by_id(id, now);
    }

    pub fn closest_to(&self, target: KadId, max: usize, exclude_dest_hash: u32) -> Vec<ImuleNode> {
        self.closest_eligible(target, max, exclude_dest_hash, false)
    }

    pub(crate) fn closest_verified_to(
        &self,
        target: KadId,
        max: usize,
        exclude_dest_hash: u32,
    ) -> Vec<ImuleNode> {
        self.closest_eligible(target, max, exclude_dest_hash, true)
    }

    fn closest_eligible(
        &self,
        target: KadId,
        max: usize,
        exclude_dest_hash: u32,
        verified_only: bool,
    ) -> Vec<ImuleNode> {
        let mut out: Vec<ImuleNode> = self
            .by_id
            .values()
            .filter(|st| !verified_only || st.node.verified)
            .map(|st| st.node.clone())
            .filter(|n| n.kad_version != 0)
            .filter(|n| n.udp_dest_hash_code() != exclude_dest_hash)
            .collect();

        out.sort_by_key(|n| xor_distance(KadId(n.client_id), target));
        out.truncate(max);
        out
    }

    /// Like `closest_to`, but prefers nodes we have heard from recently.
    pub fn closest_to_prefer_live(
        &self,
        target: KadId,
        max: usize,
        exclude_dest_hash: u32,
        now: Instant,
        live_window: Duration,
        min_kad_version: u8,
    ) -> Vec<ImuleNode> {
        let mut out: Vec<&NodeState> = self
            .by_id
            .values()
            .filter(|st| st.node.kad_version >= min_kad_version)
            .filter(|st| st.node.udp_dest_hash_code() != exclude_dest_hash)
            .collect();

        out.sort_by_key(|st| {
            (
                !is_recent_inbound(st, now, live_window),
                xor_distance(KadId(st.node.client_id), target),
                st.last_queried,
                std::cmp::Reverse(st.last_seen),
            )
        });

        out.into_iter()
            .take(max)
            .map(|st| st.node.clone())
            .collect()
    }

    /// Like `closest_to`, but uses "recently live" as a *tiebreaker* (distance is always primary).
    ///
    /// This is important for DHT correctness: publish/search should target the nodes closest to the
    /// key in XOR-space. Prioritizing liveness over distance can cause us to store/query far away
    /// nodes which other clients won't naturally query.
    pub fn closest_to_distance_first_prefer_live(
        &self,
        target: KadId,
        max: usize,
        exclude_dest_hash: u32,
        now: Instant,
        live_window: Duration,
        min_kad_version: u8,
    ) -> Vec<ImuleNode> {
        let mut out: Vec<&NodeState> = self
            .by_id
            .values()
            .filter(|st| st.node.kad_version >= min_kad_version)
            .filter(|st| st.node.udp_dest_hash_code() != exclude_dest_hash)
            .collect();

        out.sort_by_key(|st| {
            (
                xor_distance(KadId(st.node.client_id), target),
                !is_recent_inbound(st, now, live_window),
                st.last_queried,
                std::cmp::Reverse(st.last_seen),
            )
        });

        out.into_iter()
            .take(max)
            .map(|st| st.node.clone())
            .collect()
    }

    pub fn snapshot_nodes(&self, max: usize) -> Vec<ImuleNode> {
        let mut out: Vec<&NodeState> = self.by_id.values().collect();
        out.sort_by_key(|st| {
            (
                std::cmp::Reverse(st.node.verified),
                std::cmp::Reverse(st.node.udp_key != 0),
                std::cmp::Reverse(st.node.kad_version),
                std::cmp::Reverse(st.last_seen),
                st.failures,
            )
        });

        out.into_iter()
            .take(max)
            .map(|st| st.node.clone())
            .collect()
    }

    /// Fill remaining space with older seeds. An obsolete destination for
    /// a current ID, or a previous owner of a current destination, must not
    /// be able to undo a move when nodes.dat is reloaded.
    pub(crate) fn snapshot_with_seeds(
        &self,
        seeds: impl IntoIterator<Item = ImuleNode>,
        max: usize,
    ) -> Vec<ImuleNode> {
        let mut nodes = self.snapshot_nodes(max);
        if nodes.len() < max {
            let unused = seeds.into_iter().filter(|seed| {
                !self.contains_id(KadId(seed.client_id))
                    && !self.by_dest.contains_key(&seed.udp_dest_b64())
            });
            let fallback = Self::from_nodes(self.my_id, unused);
            nodes.extend(fallback.snapshot_nodes(max - nodes.len()));
        }
        nodes
    }

    pub fn snapshot_states(&self) -> Vec<NodeState> {
        self.by_id.values().cloned().collect()
    }

    pub fn bucket_count(&self) -> usize {
        BUCKET_COUNT
    }

    pub fn bucket_index_for(&self, id: KadId) -> Option<usize> {
        bucket_index(self.my_id, id)
    }

    pub fn bucket_last_activity(&self, bucket: usize) -> Option<Instant> {
        self.bucket_activity.get(bucket).copied().flatten()
    }

    pub fn bucket_last_refresh(&self, bucket: usize) -> Option<Instant> {
        self.bucket_last_refresh.get(bucket).copied().flatten()
    }

    pub fn mark_bucket_refreshed(&mut self, bucket: usize, now: Instant) {
        if let Some(entry) = self.bucket_last_refresh.get_mut(bucket) {
            *entry = Some(now);
        }
    }

    fn touch_bucket_by_id(&mut self, id: KadId, now: Instant) {
        let Some(idx) = bucket_index(self.my_id, id) else {
            return;
        };
        if let Some(entry) = self.bucket_activity.get_mut(idx) {
            *entry = Some(now);
        }
    }

    pub fn select_query_candidates(
        &self,
        max: usize,
        now: Instant,
        base_interval: Duration,
        max_failures: u32,
    ) -> Vec<ImuleNode> {
        let mut out: Vec<&NodeState> = self
            .by_id
            .values()
            .filter(|st| st.node.kad_version >= 2)
            .filter(|st| st.failures < max_failures)
            .filter(|st| match st.last_queried {
                Some(t) => {
                    now.saturating_duration_since(t) >= backoff_interval(base_interval, st.failures)
                }
                None => true,
            })
            .collect();

        // Prefer nodes we've actually heard from, then oldest-queried, then most recently seen.
        out.sort_by_key(|st| {
            (
                st.last_inbound.is_none(),
                peer_health_rank(classify_peer_health(st, now)),
                st.last_queried,
                std::cmp::Reverse(st.last_seen),
            )
        });

        out.into_iter()
            .take(max)
            .map(|st| st.node.clone())
            .collect()
    }

    /// Select query candidates for a specific lookup target (Kademlia-style).
    ///
    /// We prefer nodes we've heard from (`last_inbound`), but we also bias selection by XOR
    /// distance to `target` so that repeated crawls explore different regions.
    pub fn select_query_candidates_for_target(
        &self,
        target: KadId,
        max: usize,
        now: Instant,
        base_interval: Duration,
        max_failures: u32,
    ) -> Vec<ImuleNode> {
        let mut out: Vec<&NodeState> = self
            .by_id
            .values()
            .filter(|st| st.node.kad_version >= 2)
            .filter(|st| st.failures < max_failures)
            .filter(|st| match st.last_queried {
                Some(t) => {
                    now.saturating_duration_since(t) >= backoff_interval(base_interval, st.failures)
                }
                None => true,
            })
            .collect();

        out.sort_by_key(|st| {
            (
                st.last_inbound.is_none(),
                peer_health_rank(classify_peer_health(st, now)),
                xor_distance(KadId(st.node.client_id), target),
                st.last_queried,
                std::cmp::Reverse(st.last_seen),
            )
        });

        out.into_iter()
            .take(max)
            .map(|st| st.node.clone())
            .collect()
    }

    pub fn select_hello_candidates(
        &self,
        max: usize,
        now: Instant,
        base_interval: Duration,
        max_failures: u32,
    ) -> Vec<ImuleNode> {
        let mut out: Vec<&NodeState> = self
            .by_id
            .values()
            .filter(|st| st.node.kad_version >= 2)
            .filter(|st| st.failures < max_failures)
            .filter(|st| {
                st.needs_hello
                    || match st.last_hello {
                        Some(t) => {
                            now.saturating_duration_since(t)
                                >= backoff_interval(base_interval, st.failures)
                        }
                        None => true,
                    }
            })
            .collect();

        // Prefer nodes which haven't been greeted yet, and among those, prefer nodes we haven't
        // heard from (to explore and establish keys with "cold" peers).
        out.sort_by_key(|st| {
            (
                !st.needs_hello,
                st.last_inbound.is_some(),
                st.last_hello,
                std::cmp::Reverse(st.last_seen),
            )
        });

        out.into_iter()
            .take(max)
            .map(|st| st.node.clone())
            .collect()
    }

    pub fn select_bootstrap_candidates(
        &self,
        max: usize,
        now: Instant,
        base_interval: Duration,
        recent_live_window: Duration,
    ) -> Vec<ImuleNode> {
        let mut out: Vec<&NodeState> = self
            .by_id
            .values()
            .filter(|st| st.node.kad_version >= 2)
            .filter(|st| match st.last_bootstrap {
                Some(t) => {
                    now.saturating_duration_since(t)
                        >= bootstrap_backoff_interval(base_interval, st.failures)
                }
                None => true,
            })
            .collect();

        // Discovery strategy:
        // - Prefer "cold" peers (no recent inbound) to diversify our view of the network.
        // - Rotate by oldest-bootstrapped to spread probes across the table.
        out.sort_by_key(|st| {
            (
                is_recent_inbound(st, now, recent_live_window),
                st.last_bootstrap,
                std::cmp::Reverse(st.last_seen),
            )
        });

        out.into_iter()
            .take(max)
            .map(|st| st.node.clone())
            .collect()
    }

    pub fn evict(&mut self, now: Instant, max_failures: u32, max_age: Duration) -> usize {
        let before = self.by_id.len();
        let mut to_remove: Vec<KadId> = Vec::new();
        for (id, st) in &self.by_id {
            if st.failures >= max_failures && now.saturating_duration_since(st.last_seen) >= max_age
            {
                to_remove.push(*id);
            }
        }
        for id in to_remove {
            if let Some(st) = self.by_id.remove(&id) {
                self.by_dest.remove(&st.dest_b64);
            }
        }
        before - self.by_id.len()
    }

    pub fn enforce_capacity(&mut self, max_nodes: usize, now: Instant) -> usize {
        if self.by_id.len() <= max_nodes {
            return 0;
        }

        if max_nodes == 0 {
            let removed = self.by_id.len();
            self.by_id.clear();
            self.by_dest.clear();
            return removed;
        }

        let mut ranked = self
            .by_id
            .iter()
            .map(|(id, st)| {
                (
                    *id,
                    (
                        std::cmp::Reverse(peer_health_rank(classify_peer_health(st, now))),
                        std::cmp::Reverse(st.failures),
                        st.last_inbound.is_some(),
                        st.node.verified,
                        st.node.udp_key != 0,
                        st.last_seen,
                    ),
                )
            })
            .collect::<Vec<_>>();
        ranked.sort_by_key(|(_, rank)| *rank);

        let remove_count = self.by_id.len().saturating_sub(max_nodes);
        for (id, _) in ranked.into_iter().take(remove_count) {
            if let Some(st) = self.by_id.remove(&id) {
                self.by_dest.remove(&st.dest_b64);
            }
        }

        remove_count
    }
}

fn xor_distance(a: KadId, b: KadId) -> [u8; 16] {
    let mut out = [0u8; 16];
    for (i, v) in out.iter_mut().enumerate() {
        *v = a.0[i] ^ b.0[i];
    }
    out
}

const BUCKET_COUNT: usize = 128;

fn bucket_index(my_id: KadId, other: KadId) -> Option<usize> {
    if other == my_id || other.is_zero() {
        return None;
    }
    let dist = xor_distance(my_id, other);
    let lz = leading_zeros_128(&dist);
    if lz >= 128 {
        return None;
    }
    let idx = lz as usize;
    if idx >= BUCKET_COUNT { None } else { Some(idx) }
}

fn leading_zeros_128(bytes: &[u8; 16]) -> u32 {
    let mut count = 0u32;
    for b in bytes {
        if *b == 0 {
            count += 8;
        } else {
            count += b.leading_zeros();
            break;
        }
    }
    count
}

fn backoff_interval(base: Duration, failures: u32) -> Duration {
    // Exponential backoff (capped) to avoid repeatedly hammering dead/stale peers.
    let pow = failures.min(8);
    let mul = 1u32 << pow;
    base.checked_mul(mul)
        .unwrap_or(Duration::from_secs(24 * 60 * 60))
}

fn bootstrap_backoff_interval(base: Duration, failures: u32) -> Duration {
    // We don't want bootstrap refresh to become "effectively disabled" due to timeouts.
    // Keep the per-peer backoff bounded.
    let pow = failures.min(2);
    let mul = 1u32 << pow;
    base.checked_mul(mul)
        .unwrap_or(Duration::from_secs(24 * 60 * 60))
}

fn is_recent_inbound(st: &NodeState, now: Instant, window: Duration) -> bool {
    st.last_inbound
        .is_some_and(|t| now.saturating_duration_since(t) <= window)
}

fn classify_peer_health(st: &NodeState, now: Instant) -> PeerHealthClass {
    const STABLE_RECENT_WINDOW: Duration = Duration::from_secs(10 * 60);
    const UNRELIABLE_FAILURE_THRESHOLD: u32 = 3;

    if st.failures >= UNRELIABLE_FAILURE_THRESHOLD {
        return PeerHealthClass::Unreliable;
    }
    if !st.node.verified {
        return PeerHealthClass::Unknown;
    }
    if is_recent_inbound(st, now, STABLE_RECENT_WINDOW) && st.failures == 0 {
        PeerHealthClass::Stable
    } else {
        PeerHealthClass::Verified
    }
}

fn peer_health_rank(class: PeerHealthClass) -> u8 {
    match class {
        PeerHealthClass::Stable => 0,
        PeerHealthClass::Verified => 1,
        PeerHealthClass::Unknown => 2,
        PeerHealthClass::Unreliable => 3,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_node(id_byte: u8, verified: bool) -> ImuleNode {
        let mut client_id = [0u8; 16];
        client_id[15] = id_byte;
        let mut udp_dest = [0u8; 387];
        udp_dest[0] = id_byte;
        ImuleNode {
            kad_version: 6,
            client_id,
            udp_dest,
            udp_key: 0,
            udp_key_ip: 0,
            verified,
        }
    }

    #[test]
    fn bucket_index_uses_msb_distance() {
        let my = KadId([0u8; 16]);
        let mut far = [0u8; 16];
        far[0] = 0x80; // MSB set
        let mut near = [0u8; 16];
        near[15] = 0x01; // LSB set

        assert_eq!(bucket_index(my, KadId(far)), Some(0));
        assert_eq!(bucket_index(my, KadId(near)), Some(127));
    }

    #[test]
    fn peer_health_counts_reflect_unknown_verified_stable_unreliable() {
        let my = KadId([0u8; 16]);
        let now = Instant::now();
        let mut rt = RoutingTable::new(my);

        let n1 = ImuleNode {
            kad_version: 6,
            client_id: [1u8; 16],
            udp_dest: [1u8; 387],
            udp_key: 0,
            udp_key_ip: 0,
            verified: false,
        };
        let n2 = ImuleNode {
            kad_version: 6,
            client_id: [2u8; 16],
            udp_dest: [2u8; 387],
            udp_key: 0,
            udp_key_ip: 0,
            verified: true,
        };
        let n3 = ImuleNode {
            kad_version: 6,
            client_id: [3u8; 16],
            udp_dest: [3u8; 387],
            udp_key: 0,
            udp_key_ip: 0,
            verified: true,
        };
        let n4 = ImuleNode {
            kad_version: 6,
            client_id: [4u8; 16],
            udp_dest: [4u8; 387],
            udp_key: 0,
            udp_key_ip: 0,
            verified: true,
        };

        let _ = rt.upsert(n1, now);
        let _ = rt.upsert(n2, now);
        let _ = rt.upsert(n3, now);
        let _ = rt.upsert(n4, now);

        let d2 = [2u8; 387];
        let d3 = [3u8; 387];
        let d4 = [4u8; 387];
        let d2_b64 = crate::i2p::b64::encode(&d2);
        let d3_b64 = crate::i2p::b64::encode(&d3);
        let d4_b64 = crate::i2p::b64::encode(&d4);

        rt.mark_seen_by_dest(&d3_b64, now); // stable candidate: verified + recent inbound + 0 failures
        rt.mark_seen_by_dest(&d4_b64, now); // unreliable candidate; then add failures
        rt.mark_failure_by_dest(&d4_b64);
        rt.mark_failure_by_dest(&d4_b64);
        rt.mark_failure_by_dest(&d4_b64);

        // verified-only candidate: older inbound
        if let Some(st) = rt.get_mut_by_dest(&d2_b64) {
            st.last_inbound = Some(now - Duration::from_secs(20 * 60));
        }

        let counts = rt.peer_health_counts(now);
        assert_eq!(counts.unknown, 1);
        assert_eq!(counts.verified, 1);
        assert_eq!(counts.stable, 1);
        assert_eq!(counts.unreliable, 1);
    }

    #[test]
    fn query_candidates_for_target_prefer_stable_over_unreliable() {
        let my = KadId([0u8; 16]);
        let now = Instant::now();
        let mut rt = RoutingTable::new(my);

        let n1 = ImuleNode {
            kad_version: 6,
            client_id: [1u8; 16],
            udp_dest: [1u8; 387],
            udp_key: 0,
            udp_key_ip: 0,
            verified: true,
        };
        let n2 = ImuleNode {
            kad_version: 6,
            client_id: [2u8; 16],
            udp_dest: [2u8; 387],
            udp_key: 0,
            udp_key_ip: 0,
            verified: true,
        };
        let _ = rt.upsert(n1, now);
        let _ = rt.upsert(n2, now);

        let d1_b64 = rt
            .get_by_id(KadId([1u8; 16]))
            .expect("node 1 present")
            .dest_b64
            .clone();
        let d2_b64 = rt
            .get_by_id(KadId([2u8; 16]))
            .expect("node 2 present")
            .dest_b64
            .clone();

        // Mark both as live, then make node1 unreliable.
        rt.mark_seen_by_dest(&d1_b64, now);
        rt.mark_seen_by_dest(&d2_b64, now);
        rt.mark_failure_by_dest(&d1_b64);
        rt.mark_failure_by_dest(&d1_b64);
        rt.mark_failure_by_dest(&d1_b64);

        let target = KadId([0u8; 16]);
        let out = rt.select_query_candidates_for_target(target, 2, now, Duration::from_secs(1), 5);
        let ids: Vec<u8> = out.iter().map(|n| n.client_id[0]).collect();
        assert_eq!(ids, vec![2, 1]);
    }

    #[test]
    fn enforce_capacity_prunes_unhealthy_peers_first() {
        let my = KadId([0u8; 16]);
        let now = Instant::now();
        let mut rt = RoutingTable::new(my);

        let _ = rt.upsert(test_node(1, true), now - Duration::from_secs(5));
        let _ = rt.upsert(test_node(2, true), now - Duration::from_secs(20));
        let _ = rt.upsert(test_node(3, false), now - Duration::from_secs(1));
        let _ = rt.upsert(test_node(4, true), now - Duration::from_secs(1));

        let d1 = crate::i2p::b64::encode(&test_node(1, true).udp_dest);
        let d4 = crate::i2p::b64::encode(&test_node(4, true).udp_dest);
        rt.mark_seen_by_dest(&d1, now);
        rt.mark_seen_by_dest(&d4, now);
        rt.mark_failure_by_dest(&d4);
        rt.mark_failure_by_dest(&d4);
        rt.mark_failure_by_dest(&d4);

        let evicted = rt.enforce_capacity(2, now);

        assert_eq!(evicted, 2);
        assert_eq!(rt.len(), 2);
        assert!(rt.contains_id(KadId(test_node(1, true).client_id)));
        assert!(rt.contains_id(KadId(test_node(2, true).client_id)));
        assert!(!rt.contains_id(KadId(test_node(3, false).client_id)));
        assert!(!rt.contains_id(KadId(test_node(4, true).client_id)));
    }

    fn assert_consistent(rt: &RoutingTable) {
        assert_eq!(rt.by_id.len(), rt.by_dest.len());
        for (id, st) in &rt.by_id {
            assert_eq!(st.node.client_id, id.0);
            assert_eq!(st.dest_b64, st.node.udp_dest_b64());
            assert_eq!(rt.id_for_dest(&st.dest_b64), Some(*id));
        }
    }

    #[test]
    fn endpoint_move_updates_both_indexes_and_resets_peer_state() {
        let mut rt = RoutingTable::new(KadId([0; 16]));
        let now = Instant::now();
        let mut node = test_node(1, false);
        let original = node.udp_dest_b64();
        let id = KadId(node.client_id);
        rt.upsert(node.clone(), now);
        rt.update_sender_keys_by_dest(&original, now, 42, 99, false);
        rt.mark_received_hello_by_dest(&original, now);
        rt.mark_queried_by_dest(&original, now);
        rt.mark_bootstrap_sent_by_dest(&original, now);
        rt.mark_hello_sent_by_dest(&original, now);
        rt.mark_failure_by_dest(&original);
        rt.get_mut_by_dest(&original).unwrap().peer_agent = Some("previous".into());

        node.udp_dest = [33; 387];
        let new_dest = node.udp_dest_b64();
        let later = now + Duration::from_secs(1);
        assert_eq!(rt.upsert(node, later), UpsertOutcome::Updated);
        assert_consistent(&rt);
        assert_eq!(rt.id_for_dest(&original), None);
        assert_eq!(rt.id_for_dest(&new_dest), Some(id));
        let st = rt.get_by_id(id).unwrap();
        assert_eq!((st.node.udp_key, st.node.udp_key_ip), (0, 0));
        assert_eq!(st.last_seen, later);
        assert_eq!(st.failures, 0);
        assert!(st.peer_agent.is_none() && st.last_inbound.is_none());
        assert!(st.last_queried.is_none() && st.last_bootstrap.is_none());
        assert!(st.last_hello.is_none() && !st.received_hello && st.needs_hello);

        let bytes = crate::nodes::imule::encode_nodes_dat_v2(&rt.snapshot_nodes(10)).unwrap();
        let mut reloaded = RoutingTable::new(rt.my_id());
        for n in crate::nodes::imule::parse_nodes_dat(&bytes).unwrap() {
            reloaded.upsert(n, later);
        }
        assert_consistent(&reloaded);
        assert_eq!(reloaded.id_for_dest(&new_dest), Some(id));
        rt.mark_failure_by_dest(&new_dest);
        assert_eq!(rt.evict(later, 1, Duration::ZERO), 1);
        assert_consistent(&rt);
    }

    #[test]
    fn endpoint_move_refusal_preserves_the_previous_mapping() {
        let mut rt = RoutingTable::new(KadId([0; 16]));
        let now = Instant::now();
        let mut node = test_node(1, false);
        let original = node.udp_dest_b64();
        let owner = test_node(2, true);
        rt.upsert(node.clone(), now);
        rt.upsert(owner.clone(), now);
        rt.mark_failure_by_dest(&original);
        node.udp_dest = owner.udp_dest;
        assert_eq!(
            rt.upsert(node, now + Duration::from_secs(10)),
            UpsertOutcome::IgnoredConflict
        );
        assert_consistent(&rt);
        let st = rt.get_by_dest(&original).unwrap();
        assert_eq!(st.last_seen, now);
        assert_eq!(st.failures, 1);
        assert_eq!(
            rt.id_for_dest(&owner.udp_dest_b64()),
            Some(KadId(owner.client_id))
        );
    }

    #[test]
    fn protected_routes_reject_moves_without_displacing_the_target() {
        let now = Instant::now();
        // A movable target must remain in place when the claimant itself
        // fails verification, version, key, or legacy HELLO checks.
        for (verified, old_version, next_version, next_key) in [
            (true, 8, 8, 42),
            (false, 8, 7, 42),
            (false, 8, 8, 77),
            (false, 5, 5, 42),
        ] {
            let mut old = test_node(1, verified);
            old.kad_version = old_version;
            old.udp_key = 42;
            let mut target = test_node(2, false);
            target.kad_version = 3;
            let mut rt = RoutingTable::from_nodes(KadId([0; 16]), [old.clone(), target.clone()]);
            rt.mark_received_hello_by_dest(&old.udp_dest_b64(), now);
            let mut claim = old.clone();
            claim.udp_dest = target.udp_dest;
            claim.kad_version = next_version;
            claim.udp_key = next_key;
            assert_eq!(rt.upsert(claim, now), UpsertOutcome::IgnoredConflict);
            assert_consistent(&rt);
            for node in [old, target] {
                assert_eq!(
                    rt.id_for_dest(&node.udp_dest_b64()),
                    Some(KadId(node.client_id))
                );
            }
        }
    }

    #[test]
    fn repeated_moves_and_capacity_eviction_preserve_unique_ownership() {
        let now = Instant::now();
        let mut rt = RoutingTable::new(KadId([0; 16]));
        for round in 0..32u8 {
            let mut node = test_node(1 + round % 6, false);
            node.udp_dest[0] = 1 + round % 5;
            node.kad_version = 6 + round;
            assert!(rt.upsert(node, now).accepted());
            assert_consistent(&rt);
            rt.enforce_capacity(4, now);
            assert_consistent(&rt);
        }
        rt.enforce_capacity(0, now);
        assert_consistent(&rt);
        assert!(rt.is_empty());
    }

    #[test]
    fn upsert_keeps_one_entry_per_destination() {
        let my = KadId([0u8; 16]);
        let now = Instant::now();
        let mut rt = RoutingTable::new(my);

        let mut first = test_node(1, false);
        first.udp_dest = [42u8; 387];
        let mut replacement = test_node(2, true);
        replacement.udp_dest = [42u8; 387];
        let dest = replacement.udp_dest_b64();

        assert_eq!(rt.upsert(first, now), UpsertOutcome::Inserted);
        assert_eq!(rt.upsert(replacement, now), UpsertOutcome::Inserted);

        assert_eq!(rt.len(), 1);
        assert!(!rt.contains_id(KadId(test_node(1, false).client_id)));
        assert_eq!(
            rt.id_for_dest(&dest),
            Some(KadId(test_node(2, true).client_id))
        );
    }

    #[test]
    fn upsert_keeps_verified_destination_owner() {
        let my = KadId([0u8; 16]);
        let now = Instant::now();
        let mut rt = RoutingTable::new(my);

        let mut verified = test_node(1, true);
        verified.udp_dest = [42u8; 387];
        let mut unverified = test_node(2, false);
        unverified.udp_dest = [42u8; 387];
        let dest = verified.udp_dest_b64();

        assert_eq!(rt.upsert(verified, now), UpsertOutcome::Inserted);
        assert_eq!(rt.upsert(unverified, now), UpsertOutcome::IgnoredConflict);

        assert_eq!(rt.len(), 1);
        assert_eq!(
            rt.id_for_dest(&dest),
            Some(KadId(test_node(1, true).client_id))
        );
        assert!(!rt.contains_id(KadId(test_node(2, false).client_id)));
    }
}
