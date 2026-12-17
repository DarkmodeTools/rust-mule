//! File-local, short-lived SX1 hints. The pump owns all state. A hint
//! never becomes a KAD contact and never starts another exchange.
use super::peer::{Destination, Identity};
use crate::{
    download::DownloadSummary,
    kad::{KadId, service::KadSourceEntry},
};
use std::{collections::HashMap, time::Duration};
use tokio::{sync::oneshot, time::Instant};

const MAX_FILES: usize = 128;
const REASK: Duration = Duration::from_secs(90 * 60);
const LIFETIME: Duration = Duration::from_secs(30 * 60);

pub(super) struct Candidate {
    pub peer_id: String,
    pub dest: Destination,
    pub reply: Option<oneshot::Sender<Vec<Destination>>>,
}

struct Entry {
    asked: Destination,
    started: Instant,
    waiting: Option<oneshot::Receiver<Vec<Destination>>>,
    hints: Vec<Destination>,
    try_hint: bool,
}

#[derive(Default)]
pub(super) struct Exchange {
    entries: HashMap<KadId, Entry>,
}

impl Exchange {
    pub fn retain_downloads(&mut self, downloads: &[DownloadSummary]) {
        self.entries.retain(|id, e| {
            if e.started.elapsed() >= REASK {
                return false;
            }
            if let Some(rx) = &mut e.waiting {
                match rx.try_recv() {
                    Ok(hints) => {
                        e.waiting = None;
                        e.hints = hints;
                    }
                    Err(oneshot::error::TryRecvError::Closed) => return false,
                    Err(oneshot::error::TryRecvError::Empty) => {}
                }
            }
            if e.started.elapsed() >= LIFETIME {
                e.hints.clear();
            }
            let hash = id.to_hex_lower();
            downloads
                .iter()
                .any(|d| d.file_hash_md4_hex.eq_ignore_ascii_case(&hash))
        });
    }

    pub fn select(
        &mut self,
        id: KadId,
        kad: &[KadSourceEntry],
        round: usize,
        identity: &Identity,
    ) -> Option<Candidate> {
        if let Some(entry) = self.entries.get_mut(&id) {
            if entry.try_hint || kad.is_empty() {
                while let Some(dest) = entry.hints.pop() {
                    if dest == entry.asked
                        || identity.is_local(&dest)
                        || kad.iter().any(|s| s.tcp_dest == dest)
                    {
                        continue;
                    }
                    entry.try_hint = false;
                    // Local lease label only. Ignore the remote's claimed user ID.
                    let label = KadId(crate::kad::md4::digest(&dest)).to_hex_lower();
                    return Some(Candidate {
                        peer_id: label,
                        dest,
                        reply: None,
                    });
                }
            }
            entry.try_hint = true;
        }
        let source = kad.get(round % kad.len().max(1))?;
        let mut reply = None;
        if identity.source_exchange
            && kad.len() < 4
            && self.entries.len() < MAX_FILES
            && !self.entries.contains_key(&id)
            && !self.entries.values().any(|e| e.asked == source.tcp_dest)
        {
            let (tx, rx) = oneshot::channel();
            self.entries.insert(
                id,
                Entry {
                    asked: source.tcp_dest,
                    started: Instant::now(),
                    waiting: Some(rx),
                    hints: vec![],
                    try_hint: true,
                },
            );
            reply = Some(tx);
        }
        Some(Candidate {
            peer_id: source.source_id.to_hex_lower(),
            dest: source.tcp_dest,
            reply,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: KadId = KadId([1; 16]);

    fn download() -> DownloadSummary {
        DownloadSummary {
            part_number: 1,
            file_name: "f".into(),
            file_hash_md4_hex: ID.to_hex_lower(),
            file_size: 5,
            state: crate::download::PartState::Queued,
            downloaded_bytes: 0,
            rate_bps_5s: 0,
            rate_bps_30s: 0,
            progress_pct: 0,
            missing_ranges: 1,
            inflight_ranges: 0,
            retry_count: 0,
            last_error: None,
        }
    }

    fn source() -> KadSourceEntry {
        KadSourceEntry {
            source_id: ID,
            tcp_dest: [2; 387],
            udp_dest: [3; 387],
        }
    }

    #[test]
    fn hints_are_opt_in_file_local_single_use_and_non_recursive() {
        let mut ex = Exchange::default();
        let mut me = Identity::new(&[9; 387], [8; 387]);
        assert!(ex.select(ID, &[source()], 0, &me).unwrap().reply.is_none());
        me.source_exchange = true;
        assert!(
            ex.select(ID, &[source(), source(), source(), source()], 0, &me)
                .unwrap()
                .reply
                .is_none()
        );
        let tx = ex.select(ID, &[source()], 0, &me).unwrap().reply.unwrap();
        tx.send(vec![
            [4; 387],
            source().tcp_dest,
            [5; 387],
            [9; 387],
            [8; 387],
            [6; 387],
        ])
        .unwrap();
        ex.retain_downloads(&[download()]);
        let other = KadId([7; 16]);
        assert!(ex.select(other, &[], 0, &me).is_none());
        assert!(
            ex.select(other, &[source()], 0, &me)
                .unwrap()
                .reply
                .is_none()
        );
        let hint = ex
            .select(
                ID,
                &[KadSourceEntry {
                    tcp_dest: [6; 387],
                    ..source()
                }],
                0,
                &me,
            )
            .unwrap();
        assert_eq!(hint.dest, [5; 387]);
        assert!(hint.reply.is_none());
        let original = ex.select(ID, &[source()], 0, &me).unwrap();
        assert_eq!(original.dest, source().tcp_dest);
        assert!(original.reply.is_none());
        assert_eq!(ex.select(ID, &[], 0, &me).unwrap().dest, [4; 387]);
        assert!(ex.select(ID, &[], 0, &me).is_none());
        ex.retain_downloads(&[]);
        assert!(ex.entries.is_empty());
    }

    #[test]
    fn full_exchange_table_keeps_kad_available_and_releases_abandoned_requests() {
        let mut ex = Exchange::default();
        let mut me = Identity::new(&[9; 387], [8; 387]);
        me.source_exchange = true;
        let mut pending = vec![];
        for i in 0..MAX_FILES {
            let id = KadId([i as u8; 16]);
            let peer = KadSourceEntry {
                tcp_dest: [i as u8; 387],
                ..source()
            };
            pending.push(ex.select(id, &[peer], 0, &me).unwrap().reply.unwrap());
        }
        let another = KadSourceEntry {
            tcp_dest: [255; 387],
            ..source()
        };
        let kad = ex.select(KadId([255; 16]), &[another], 0, &me).unwrap();
        assert_eq!(kad.dest, [255; 387]);
        assert!(kad.reply.is_none());
        assert_eq!(ex.entries.len(), MAX_FILES);
        drop(pending);
        ex.retain_downloads(&[download()]);
        assert!(ex.select(ID, &[source()], 0, &me).unwrap().reply.is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn hints_expire_before_exchange_cooldown() {
        let mut ex = Exchange::default();
        let mut me = Identity::new(&[9; 387], [8; 387]);
        me.source_exchange = true;
        let tx = ex.select(ID, &[source()], 0, &me).unwrap().reply.unwrap();
        tx.send(vec![[4; 387]]).unwrap();
        ex.retain_downloads(&[download()]);
        tokio::time::advance(LIFETIME).await;
        ex.retain_downloads(&[download()]);
        assert!(ex.select(ID, &[], 0, &me).is_none());
        assert!(ex.select(ID, &[source()], 0, &me).unwrap().reply.is_none());
        tokio::time::advance(REASK - LIFETIME).await;
        ex.retain_downloads(&[download()]);
        assert!(ex.select(ID, &[source()], 0, &me).unwrap().reply.is_some());
    }
}
