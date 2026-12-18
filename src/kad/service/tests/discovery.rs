use super::*;
use std::net::{Ipv4Addr, UdpSocket};
use tokio::time::advance;

fn id(n: u8) -> KadId {
    KadId(make_node(n, 8).client_id)
}

struct Peer {
    service: KadService,
    crypto: KadServiceCrypto,
    socket: SamKadSocket,
    bridge: UdpSocket,
    dest: String,
    cfg: KadServiceConfig,
}

impl Peer {
    async fn new(n: u8, neighbours: &[u8]) -> Self {
        let local = Ipv4Addr::LOCALHOST;
        let bridge = UdpSocket::bind((local, 0)).unwrap();
        bridge
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let socket = SamKadSocket::UdpForward(
            crate::i2p::sam::SamDatagramSocket::bind_for_forwarding(
                "probe",
                local.into(),
                bridge.local_addr().unwrap().port(),
                local.into(),
                0,
            )
            .await
            .unwrap(),
        );
        let (_, rx) = mpsc::channel(1);
        let mut service = KadService::new(id(n), rx);
        let now = Instant::now();
        for &p in neighbours {
            let contact = make_node(p, 8);
            let dest = contact.udp_dest_b64();
            assert!(service.routing.upsert(contact, now).accepted());
            service.routing.mark_received_hello_by_dest(&dest, now);
            service.routing.mark_hello_sent_by_dest(&dest, now);
            service.routing.mark_queried_by_dest(&dest, now);
        }
        let node = make_node(n, 8);
        let crypto = KadServiceCrypto {
            my_kad_id: id(n),
            my_dest_hash: node.udp_dest_hash_code(),
            udp_key_secret: u32::from(n) + 100,
            my_dest: node.udp_dest,
            my_transfer_dest: make_node(n + 64, 8).udp_dest,
        };
        Self {
            service,
            crypto,
            socket,
            bridge,
            dest: node.udp_dest_b64(),
            cfg: KadServiceConfig {
                req_min_interval_secs: 300,
                ..Default::default()
            },
        }
    }
    async fn command(&mut self, cmd: KadServiceCommand) {
        handle_command(
            &mut self.service,
            &mut self.socket,
            self.crypto,
            &self.cfg,
            cmd,
        )
        .await
        .unwrap();
    }
    async fn tick(&mut self) {
        progress_keyword_jobs(&mut self.service, &mut self.socket, self.crypto, &self.cfg)
            .await
            .unwrap();
    }
    async fn deliver(&self, other: &mut Peer) {
        let mut frame = [0u8; 9216];
        let count = self
            .bridge
            .recv(&mut frame)
            .expect("expected a loopback SAM frame");
        let sep = frame[..count].iter().position(|&x| x == b'\n').unwrap();
        let header = std::str::from_utf8(&frame[..sep]).unwrap();
        assert_eq!(header.split_whitespace().nth(2), Some(other.dest.as_str()));
        handle_inbound(
            &mut other.service,
            &mut other.socket,
            self.dest.clone(),
            frame[sep + 1..count].to_vec(),
            other.crypto,
            &other.cfg,
        )
        .await
        .unwrap();
        assert_eq!(other.service.stats_window.dropped_undecipherable, 0);
        assert_eq!(other.service.stats_window.dropped_unparsable, 0);
    }
    async fn exchange(&mut self, other: &mut Peer) {
        self.deliver(other).await;
        other.deliver(self).await;
    }
}

async fn keyword_case(index_first: bool, size: u64) -> bool {
    // Only the index and receiver IDs change places. One constant key and file.
    let (i, r) = if index_first { (1, 2) } else { (2, 1) };
    let mut publisher = Peer::new(8, &[i, r]).await;
    let mut receiver = Peer::new(r, &[i, 8]).await;
    let mut index = Peer::new(i, &[r, 8]).await;
    let keyword = id(16);
    let file = id(19);
    publisher
        .command(KadServiceCommand::PublishKeyword {
            keyword,
            keyword_label: None,
            file,
            filename: "probe.bin".into(),
            file_size: size,
            file_type: None,
        })
        .await;
    assert_eq!(publisher.service.stats_window.sent_publish_key_reqs, 1);
    assert_eq!(publisher.service.stats_window.outbound_shaper_delayed, 1);
    let holder = if index_first {
        &mut index
    } else {
        &mut receiver
    };
    publisher.exchange(holder).await;
    assert_eq!(
        holder.service.keyword_store_by_keyword[&keyword][&file]
            .hit
            .file_size,
        size
    );
    assert_eq!(
        publisher.service.keyword_jobs[&keyword].publish_ack_file,
        Some(file)
    );
    advance(Duration::from_secs(1)).await;
    publisher.tick().await;
    assert_eq!(publisher.service.stats_window.sent_publish_key_reqs, 2);
    publisher
        .exchange(if index_first {
            &mut receiver
        } else {
            &mut index
        })
        .await;
    advance(Duration::from_secs(1)).await;
    publisher.tick().await;
    assert!(publisher.service.keyword_jobs[&keyword].publish.is_none());
    receiver
        .command(KadServiceCommand::SearchKeyword {
            keyword,
            keyword_label: None,
        })
        .await;
    receiver.exchange(&mut index).await;
    // The next action queries the original publisher, whose local hit cache
    // is distinct from the publication store used for serving requests.
    for round in 1..=3 {
        advance(Duration::from_secs(45)).await;
        publisher.tick().await;
        receiver.tick().await;
        if round == 1 {
            receiver.exchange(&mut publisher).await;
        }
    }
    assert_eq!(publisher.service.stats_window.sent_publish_key_reqs, 2);
    assert_eq!(receiver.service.stats_window.sent_search_key_reqs, 2);
    assert_eq!(receiver.service.stats_window.recv_search_ress, 2);
    let hit = receiver
        .service
        .keyword_hits_by_keyword
        .get(&keyword)
        .and_then(|m| m.get(&file));
    if let Some(row) = hit {
        assert!(matches!(row.hit.origin, KadKeywordHitOrigin::Network));
        assert_eq!(
            (row.hit.filename.as_str(), row.hit.file_size),
            ("probe.bin", size)
        );
    }
    hit.is_some()
}

#[tokio::test(start_paused = true)]
async fn keyword_discovery_survives_receiver_first_placement() {
    for size in [65_537, 262_144] {
        assert!(keyword_case(true, size).await);
        assert!(keyword_case(false, size).await);
    }
}

#[tokio::test(start_paused = true)]
async fn source_retry_reaches_index_after_empty_reply() {
    let mut index = Peer::new(2, &[8, 9]).await;
    let mut empty = Peer::new(1, &[9]).await;
    let mut sender = Peer::new(8, &[2]).await;
    let mut receiver = Peer::new(9, &[1, 2, 4, 8]).await;
    let file = id(16);
    sender
        .command(KadServiceCommand::PublishSource {
            file,
            file_size: 65_537,
        })
        .await;
    sender.exchange(&mut index).await;
    assert!(index.service.sources_by_file[&file].contains_key(&id(8)));
    for round in 0..2 {
        receiver
            .command(KadServiceCommand::SearchSources {
                file,
                file_size: 65_537,
            })
            .await;
        receiver
            .exchange(if round == 0 { &mut empty } else { &mut index })
            .await;
        advance(Duration::from_secs(30)).await;
    }
    let stats = &receiver.service.stats_window;
    assert_eq!(stats.source_search_batch_candidates, 8);
    assert_eq!(stats.sent_search_source_reqs, 2);
    assert_eq!(stats.source_search_batch_send_fail, 0);
    assert_eq!(stats.outbound_shaper_delayed, 6);
    assert_eq!(empty.service.stats_window.source_search_misses, 1);
    assert_eq!(index.service.stats_window.recv_search_source_reqs, 1);
    assert!(receiver.service.sources_by_file[&file].contains_key(&id(8)));
}

async fn routing_case(peers: &[u8], min_secs: u64, tick_secs: u64) -> Vec<u64> {
    let mut receiver = Peer::new(9, peers).await;
    receiver.cfg.req_min_interval_secs = min_secs;
    for &p in peers {
        receiver
            .service
            .routing
            .get_mut_by_dest(&make_node(p, 8).udp_dest_b64())
            .unwrap()
            .last_queried = None;
    }
    let mut remotes = Vec::new();
    for &n in peers {
        remotes.push(Peer::new(n, &[9]).await);
    }
    let keyword = id(16);
    let mut actions = vec![];
    for round in 0..2 {
        if round == 0 {
            receiver
                .command(KadServiceCommand::SearchKeyword {
                    keyword,
                    keyword_label: None,
                })
                .await;
        } else {
            advance(Duration::from_secs(tick_secs)).await;
            receiver.tick().await;
        }
        let stats = &receiver.service.stats_window;
        if stats.sent_reqs > stats.recv_ress {
            // Reply to the lookup just sent, including correlation and key handling.
            let dest = receiver
                .service
                .tracked_out_requests
                .iter()
                .find(|t| t.request_opcode == KADEMLIA2_REQ)
                .unwrap()
                .dest_b64
                .clone();
            let remote = remotes.iter_mut().find(|r| r.dest == dest).unwrap();
            receiver.exchange(remote).await;
        }
        let stats = &receiver.service.stats_window;
        assert_eq!(stats.sent_reqs, stats.recv_ress);
        actions.push(stats.sent_search_key_reqs);
        if stats.sent_search_key_reqs > 0 {
            break;
        }
    }
    actions
}

#[tokio::test(start_paused = true)]
async fn routing_does_not_starve_search() {
    for interval in [15, 300] {
        for peers in [&[1, 2][..], &[1, 2, 3, 4][..]] {
            for tick in [5, 45] {
                assert_eq!(routing_case(peers, interval, tick).await, [0, 1]);
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn single_holder_suffices_and_cancelled_work_stays_stopped() {
    let mut publisher = Peer::new(8, &[1]).await;
    let mut remote = Peer::new(1, &[8]).await;
    let keyword = id(16);
    publisher
        .command(KadServiceCommand::PublishKeyword {
            keyword,
            keyword_label: None,
            file: id(19),
            filename: "probe.bin".into(),
            file_size: 1,
            file_type: None,
        })
        .await;
    publisher.exchange(&mut remote).await;
    advance(Duration::from_secs(1)).await;
    publisher.tick().await;
    assert!(publisher.service.keyword_jobs[&keyword].publish.is_none());
    for key in [id(17), id(18), id(19)] {
        publisher
            .command(KadServiceCommand::SearchKeyword {
                keyword: key,
                keyword_label: None,
            })
            .await;
    }
    assert!(stop_keyword_search(&mut publisher.service, id(19)));
    advance(Duration::from_secs(5)).await;
    publisher.tick().await;
    assert_eq!(publisher.service.stats_window.sent_search_key_reqs, 2);
    assert!(
        publisher.service.keyword_jobs[&id(19)]
            .sent_to_search
            .is_empty()
    );
}

#[tokio::test(start_paused = true)]
async fn late_ack_does_not_reopen_a_stopped_publication() {
    let mut publisher = Peer::new(8, &[1, 2, 3]).await;
    let mut first = Peer::new(1, &[8]).await;
    let mut second = Peer::new(2, &[8]).await;
    let keyword = id(16);
    publisher
        .command(KadServiceCommand::PublishKeyword {
            keyword,
            keyword_label: None,
            file: id(19),
            filename: "probe.bin".into(),
            file_size: 1,
            file_type: None,
        })
        .await;
    publisher.deliver(&mut first).await;
    // Withhold the first ACK. Only the second holder responds in time.
    advance(Duration::from_secs(5)).await;
    publisher.tick().await;
    publisher.exchange(&mut second).await;
    assert_eq!(
        publisher.service.keyword_jobs[&keyword].publish_ack_file,
        Some(id(19))
    );
    assert!(stop_keyword_search(&mut publisher.service, keyword));
    first.deliver(&mut publisher).await;
    advance(Duration::from_secs(45)).await;
    publisher.tick().await;
    assert!(publisher.service.keyword_jobs[&keyword].publish.is_none());
    assert_eq!(publisher.service.stats_window.sent_publish_key_reqs, 2);
}

#[tokio::test(start_paused = true)]
async fn paced_and_pending_candidates_do_not_advance_source_history() {
    let mut searcher = Peer::new(9, &[1, 2]).await;
    let file = id(16);
    for _ in 0..2 {
        searcher
            .command(KadServiceCommand::SearchSources { file, file_size: 1 })
            .await;
    }
    assert_eq!(
        searcher.service.source_probe_by_file[&file].recent_search_peers,
        [id(1)]
    );
    assert_eq!(searcher.service.stats_window.sent_search_source_reqs, 1);
    advance(Duration::from_secs(1)).await;
    searcher
        .command(KadServiceCommand::SearchSources { file, file_size: 1 })
        .await;
    assert_eq!(
        searcher.service.source_probe_by_file[&file].recent_search_peers,
        [id(1), id(2)]
    );
    assert_eq!(searcher.service.stats_window.sent_search_source_reqs, 2);
    assert_eq!(
        searcher.service.stats_window.source_search_batch_send_fail,
        0
    );
}
