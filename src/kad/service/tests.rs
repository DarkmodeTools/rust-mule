use super::*;
use crate::nodes::imule::ImuleNode;
use tokio::sync::mpsc;

fn make_node(id_byte: u8, kad_version: u8) -> ImuleNode {
    let mut client_id = [0u8; 16];
    client_id[15] = id_byte;
    let mut udp_dest = [0u8; 387];
    udp_dest[0] = id_byte;
    ImuleNode {
        kad_version,
        client_id,
        udp_dest,
        udp_key: 0,
        udp_key_ip: 0,
        verified: true,
    }
}

#[tokio::test]
async fn refused_hello_does_not_refresh_another_destination_owner() {
    let (_tx, rx) = mpsc::channel(1);
    let my_id = KadId([9; 16]);
    let mut svc = KadService::new(my_id, rx);
    let mut owner = make_node(1, 8);
    owner.udp_key = 42;
    owner.udp_key_ip = 88;
    let dest = owner.udp_dest_b64();
    let now = Instant::now();
    svc.routing.upsert(owner.clone(), now);
    svc.routing.mark_failure_by_dest(&dest);
    let local = std::net::Ipv4Addr::LOCALHOST.into();
    let mut sock = SamKadSocket::UdpForward(
        crate::i2p::sam::SamDatagramSocket::bind_for_forwarding("routing-test", local, 0, local, 0)
            .await
            .unwrap(),
    );
    let crypto = KadServiceCrypto {
        my_kad_id: my_id,
        my_dest_hash: 88,
        udp_key_secret: 77,
        my_dest: [9; I2P_DEST_LEN],
        my_transfer_dest: [10; I2P_DEST_LEN],
    };
    let cfg = KadServiceConfig::default();
    // Exercise both a conflicting claim and a legitimate refresh through
    // the actual response handler, including the sender-key learning path.
    for (claimant, key) in [(make_node(2, 8), 99), (owner.clone(), 42)] {
        let id = KadId(claimant.client_id);
        let hello = encode_kad2_hello(8, id, &owner.udp_dest);
        let packet = KadPacket::encode(KADEMLIA2_HELLO_RES, &hello);
        let payload = udp_crypto::encrypt_kad_packet(&packet, my_id, 0, key).unwrap();
        track_outgoing_request(&mut svc, &dest, KADEMLIA2_HELLO_REQ, None, now, None);
        handle_inbound(&mut svc, &mut sock, dest.clone(), payload, crypto, &cfg)
            .await
            .unwrap();
        let state = svc.routing.get_by_dest(&dest).unwrap();
        assert_eq!(state.node.client_id, owner.client_id);
        assert_eq!((state.node.udp_key, state.node.udp_key_ip), (42, 88));
        let accepted = claimant.client_id == owner.client_id;
        assert_eq!(state.received_hello, accepted);
        assert_eq!(state.peer_agent.is_some(), accepted);
        assert_eq!(state.last_inbound.is_some(), accepted);
        assert_eq!(state.failures, u32::from(!accepted));
    }
    assert_eq!(svc.stats_window.recv_hello_ress, 2);
}

#[tokio::test]
async fn persisted_snapshot_keeps_current_owner_after_move_and_reload() {
    let (_tx, rx) = mpsc::channel(1);
    let my_id = KadId([0; 16]);
    let mut svc = KadService::new(my_id, rx);
    let now = Instant::now();
    let mut original = make_node(1, 7);
    original.verified = false;
    original.udp_key = 101;
    original.udp_key_ip = 202;
    let mut displaced = make_node(2, 7);
    displaced.verified = false;
    displaced.udp_key = 303;
    let seed = make_node(3, 8);
    let mut moved = make_node(1, 8);
    moved.udp_dest = displaced.udp_dest;
    svc.routing.upsert(original.clone(), now);
    svc.routing.upsert(displaced.clone(), now);
    svc.routing.upsert(moved.clone(), now);

    let dir = std::env::temp_dir().join(format!(
        "rust-mule-snapshot-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let path = dir.join("nodes.dat");
    crate::nodes::imule::persist_nodes_dat_v2(
        &path,
        &[original.clone(), displaced.clone(), seed.clone()],
    )
    .await
    .unwrap();
    persist_snapshot(&svc, &path, 10).await;
    let saved = crate::nodes::imule::nodes_dat_contacts(&path)
        .await
        .unwrap();
    assert_eq!(saved.len(), 2);
    let restored = RoutingTable::from_nodes(my_id, saved);
    assert_eq!(restored.len(), 2);
    assert!(restored.get_by_dest(&original.udp_dest_b64()).is_none());
    assert!(!restored.contains_id(KadId(displaced.client_id)));
    let current = restored.get_by_dest(&moved.udp_dest_b64()).unwrap();
    assert_eq!(current.node.client_id, moved.client_id);
    assert_eq!((current.node.udp_key, current.node.udp_key_ip), (0, 0));
    assert!(restored.contains_id(KadId(seed.client_id)));

    persist_snapshot(&svc, &path, 1).await;
    let limited = crate::nodes::imule::nodes_dat_contacts(&path)
        .await
        .unwrap();
    assert_eq!(limited.len(), 1);
    assert_eq!(limited[0].client_id, moved.client_id);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn closest_peers_with_fallback_keeps_distance_order() {
    let (_tx, rx) = mpsc::channel(1);
    let mut svc = KadService::new(KadId([0u8; 16]), rx);
    let now = Instant::now();

    let nodes = vec![
        make_node(1, 3),
        make_node(2, 3),
        make_node(3, 3),
        make_node(4, 3),
    ];
    for n in nodes {
        let _ = svc.routing_mut().upsert(n, now);
    }

    let target = KadId([0u8; 16]);
    let peers = closest_peers_with_fallback(&svc, target, 2, 3, 0);
    let ids: Vec<u8> = peers.iter().map(|p| p.client_id[15]).collect();

    assert_eq!(ids, vec![1, 2, 3, 4]);
}

#[test]
fn closest_peers_with_fallback_filters_kad_version() {
    let (_tx, rx) = mpsc::channel(1);
    let mut svc = KadService::new(KadId([0u8; 16]), rx);
    let now = Instant::now();

    let nodes = vec![make_node(1, 2), make_node(2, 3), make_node(3, 4)];
    for n in nodes {
        let _ = svc.routing_mut().upsert(n, now);
    }

    let target = KadId([0u8; 16]);
    let peers = closest_peers_with_fallback(&svc, target, 2, 3, 0);
    let ids: Vec<u8> = peers.iter().map(|p| p.client_id[15]).collect();

    assert_eq!(ids, vec![2, 3]);
}

#[test]
fn closest_peers_with_fallback_prefers_stable_over_unreliable() {
    let (_tx, rx) = mpsc::channel(1);
    let mut svc = KadService::new(KadId([0u8; 16]), rx);
    let now = Instant::now();

    // id=1 is closer in XOR than id=2 for target=0, but we mark id=1 unreliable
    // and id=2 stable, so fallback ordering should prefer id=2.
    for n in [make_node(1, 3), make_node(2, 3)] {
        let _ = svc.routing_mut().upsert(n, now);
    }
    let d1_b64 = svc
        .routing()
        .get_by_id(KadId({
            let mut id = [0u8; 16];
            id[15] = 1;
            id
        }))
        .expect("node 1 present")
        .dest_b64
        .clone();
    let d2_b64 = svc
        .routing()
        .get_by_id(KadId({
            let mut id = [0u8; 16];
            id[15] = 2;
            id
        }))
        .expect("node 2 present")
        .dest_b64
        .clone();

    svc.routing_mut().mark_seen_by_dest(&d2_b64, now); // stable (verified + recent inbound)
    svc.routing_mut().mark_failure_by_dest(&d1_b64);
    svc.routing_mut().mark_failure_by_dest(&d1_b64);
    svc.routing_mut().mark_failure_by_dest(&d1_b64); // unreliable

    let target = KadId([0u8; 16]);
    let peers = closest_peers_with_fallback(&svc, target, 2, 3, 0);
    let ids: Vec<u8> = peers.iter().map(|p| p.client_id[15]).collect();

    assert_eq!(ids, vec![2, 1]);
}

#[test]
fn crawl_send_goal_raises_floor_when_network_is_healthy() {
    let (_tx, rx) = mpsc::channel(1);
    let mut svc = KadService::new(KadId([0u8; 16]), rx);
    let cfg = KadServiceConfig {
        alpha: 1,
        ..KadServiceConfig::default()
    };
    let now = Instant::now();

    let node = make_node(7, 8);
    let _ = svc.routing_mut().upsert(node.clone(), now);
    svc.routing_mut()
        .mark_seen_by_dest(&node.udp_dest_b64(), now);

    assert_eq!(crawl_send_goal(&svc, &cfg, now), 2);
}

#[test]
fn crawl_send_goal_does_not_raise_floor_without_live_peers() {
    let (_tx, rx) = mpsc::channel(1);
    let mut svc = KadService::new(KadId([0u8; 16]), rx);
    let cfg = KadServiceConfig {
        alpha: 1,
        ..KadServiceConfig::default()
    };
    let now = Instant::now();

    let _ = svc.routing_mut().upsert(make_node(9, 8), now);
    assert_eq!(crawl_send_goal(&svc, &cfg, now), 1);
}

#[test]
fn stop_keyword_search_disables_active_job() {
    let (_tx, rx) = mpsc::channel(1);
    let mut svc = KadService::new(KadId([0u8; 16]), rx);
    let now = Instant::now();
    let keyword = KadId([1u8; 16]);

    svc.keyword_jobs.insert(
        keyword,
        KeywordJob {
            created_at: now,
            next_lookup_at: now,
            next_search_at: now,
            next_publish_at: now,
            keyword_label: None,
            sent_to_search: HashSet::new(),
            sent_to_publish: HashSet::new(),
            want_search: true,
            publish: Some(KeywordPublishSpec {
                file: KadId([2u8; 16]),
                filename: "f.bin".to_string(),
                file_size: 1,
                file_type: None,
            }),
            got_publish_ack: false,
            publish_ack_file: None,
        },
    );

    assert!(stop_keyword_search(&mut svc, keyword));
    let job = svc.keyword_jobs.get(&keyword).expect("job must exist");
    assert!(!job.want_search);
    assert!(job.publish.is_none());
    assert!(job.got_publish_ack);
}

#[test]
fn delete_keyword_search_purges_cached_results() {
    let (_tx, rx) = mpsc::channel(1);
    let mut svc = KadService::new(KadId([0u8; 16]), rx);
    let now = Instant::now();
    let keyword = KadId([3u8; 16]);
    let file = KadId([4u8; 16]);

    svc.keyword_jobs.insert(
        keyword,
        KeywordJob {
            created_at: now,
            next_lookup_at: now,
            next_search_at: now,
            next_publish_at: now,
            keyword_label: None,
            sent_to_search: HashSet::new(),
            sent_to_publish: HashSet::new(),
            want_search: true,
            publish: None,
            got_publish_ack: false,
            publish_ack_file: None,
        },
    );

    let mut hits = BTreeMap::new();
    hits.insert(
        file,
        KeywordHitState {
            hit: KadKeywordHit {
                file_id: file,
                filename: "x.bin".to_string(),
                file_size: 1,
                file_type: None,
                publish_info: None,
                origin: KadKeywordHitOrigin::Local,
            },
            last_seen: now,
        },
    );
    svc.keyword_hits_by_keyword.insert(keyword, hits);
    svc.keyword_hits_total = 1;
    svc.keyword_interest.insert(keyword, now);

    let mut store_hits = BTreeMap::new();
    store_hits.insert(
        file,
        KeywordHitState {
            hit: KadKeywordHit {
                file_id: file,
                filename: "x.bin".to_string(),
                file_size: 1,
                file_type: None,
                publish_info: None,
                origin: KadKeywordHitOrigin::Network,
            },
            last_seen: now,
        },
    );
    svc.keyword_store_by_keyword.insert(keyword, store_hits);
    svc.keyword_store_total = 1;

    assert!(delete_keyword_search(&mut svc, keyword, true));
    assert!(!svc.keyword_jobs.contains_key(&keyword));
    assert!(!svc.keyword_hits_by_keyword.contains_key(&keyword));
    assert!(!svc.keyword_interest.contains_key(&keyword));
    assert!(!svc.keyword_store_by_keyword.contains_key(&keyword));
    assert_eq!(svc.keyword_hits_total, 0);
    assert_eq!(svc.keyword_store_total, 0);
}

#[test]
fn tracked_out_request_requires_matching_response() {
    let (_tx, rx) = mpsc::channel(1);
    let mut svc = KadService::new(KadId([0u8; 16]), rx);
    let now = Instant::now();
    let dest = "peer-a".to_string();

    track_outgoing_request(
        &mut svc,
        &dest,
        KADEMLIA2_SEARCH_KEY_REQ,
        Some(KadId([7; 16])),
        now,
        None,
    );
    assert!(
        consume_tracked_out_request(
            &mut svc,
            &dest,
            KADEMLIA2_SEARCH_RES,
            &[KADEMLIA2_SEARCH_KEY_REQ],
            Some(KadId([7; 16])),
            now
        )
        .is_some()
    );
    assert!(
        consume_tracked_out_request(
            &mut svc,
            &dest,
            KADEMLIA2_SEARCH_RES,
            &[KADEMLIA2_SEARCH_KEY_REQ],
            Some(KadId([7; 16])),
            now
        )
        .is_none()
    );

    track_outgoing_request(
        &mut svc,
        &dest,
        KADEMLIA2_PUBLISH_SOURCE_REQ,
        Some(KadId([7; 16])),
        now,
        None,
    );
    assert!(
        consume_tracked_out_request(
            &mut svc,
            &dest,
            KADEMLIA2_HELLO_RES,
            &[KADEMLIA2_HELLO_REQ],
            None,
            now
        )
        .is_none()
    );
}

#[test]
fn inbound_request_limit_drops_flood_after_threshold() {
    let (_tx, rx) = mpsc::channel(1);
    let mut svc = KadService::new(KadId([0u8; 16]), rx);
    let now = Instant::now();
    let from_dest = "peer-a";

    for _ in 0..30 {
        assert!(inbound_request_allowed(
            &mut svc,
            from_dest,
            KADEMLIA2_REQ,
            now
        ));
    }
    assert!(!inbound_request_allowed(
        &mut svc,
        from_dest,
        KADEMLIA2_REQ,
        now
    ));
    assert!(inbound_request_allowed(
        &mut svc,
        from_dest,
        KADEMLIA2_REQ,
        now + Duration::from_secs(61)
    ));
}

#[test]
fn inbound_request_limit_uses_full_destination_key() {
    let (_tx, rx) = mpsc::channel(1);
    let mut svc = KadService::new(KadId([0u8; 16]), rx);
    let now = Instant::now();

    for _ in 0..30 {
        assert!(inbound_request_allowed(
            &mut svc,
            "peer-a",
            KADEMLIA2_REQ,
            now
        ));
    }

    assert!(inbound_request_allowed(
        &mut svc,
        "peer-b",
        KADEMLIA2_REQ,
        now
    ));
    assert!(!inbound_request_allowed(
        &mut svc,
        "peer-a",
        KADEMLIA2_REQ,
        now
    ));
}

#[test]
fn inbound_request_tracker_caps_number_of_sources() {
    let (_tx, rx) = mpsc::channel(1);
    let mut svc = KadService::new(KadId([0u8; 16]), rx);
    let now = Instant::now();

    for i in 0..(TRACKED_IN_MAX_SOURCES + 128) {
        assert!(inbound_request_allowed(
            &mut svc,
            &format!("peer-{i}"),
            KADEMLIA2_REQ,
            now
        ));
    }

    assert!(
        svc.tracked_in_requests.len() <= TRACKED_IN_MAX_SOURCES,
        "tracked_in_requests exceeded source cap"
    );
}

#[test]
fn inbound_request_tracker_caps_opcodes_per_source() {
    let (_tx, rx) = mpsc::channel(1);
    let mut svc = KadService::new(KadId([0u8; 16]), rx);
    let now = Instant::now();
    let from_dest = "peer-a";

    let per_dest = svc
        .tracked_in_requests
        .entry(from_dest.to_string())
        .or_default();
    for op in 0..32u8 {
        per_dest.insert(
            op,
            TrackedInCounter {
                first_added: now,
                count: 1,
                warned: false,
            },
        );
    }

    assert!(inbound_request_allowed(
        &mut svc,
        from_dest,
        KADEMLIA2_REQ,
        now
    ));
    let per_dest_len = svc
        .tracked_in_requests
        .get(from_dest)
        .map(|m| m.len())
        .unwrap_or(0);
    assert!(
        per_dest_len <= TRACKED_IN_MAX_OPCODES_PER_SOURCE,
        "per-source opcode tracker exceeded cap"
    );
}

#[test]
fn lookup_queue_coalesces_refresh_by_bucket_and_caps_growth() {
    let (_tx, rx) = mpsc::channel(1);
    let mut svc = KadService::new(KadId([0u8; 16]), rx);
    let now = Instant::now();
    let bucket_count = svc.routing.bucket_count();

    for i in 0..(LOOKUP_QUEUE_MAX * 2) {
        start_lookup(
            &mut svc,
            KadId([i as u8; 16]),
            LookupKind::Refresh {
                bucket: i % bucket_count,
            },
            None,
            now,
        );
    }

    assert!(svc.lookup_queue.len() <= LOOKUP_QUEUE_MAX);
    start_lookup(
        &mut svc,
        KadId([9u8; 16]),
        LookupKind::Refresh { bucket: 7 },
        None,
        now,
    );
    let bucket_seven = svc
        .lookup_queue
        .iter()
        .filter(|task| matches!(task.kind, LookupKind::Refresh { bucket: 7 }))
        .count();
    assert_eq!(bucket_seven, 1);
}

#[test]
fn lookup_queue_preserves_debug_lookup_when_full() {
    let (_tx, rx) = mpsc::channel(1);
    let mut svc = KadService::new(KadId([0u8; 16]), rx);
    let now = Instant::now();

    for i in 0..LOOKUP_QUEUE_MAX {
        start_lookup(
            &mut svc,
            KadId([i as u8; 16]),
            LookupKind::Refresh { bucket: i },
            None,
            now,
        );
    }

    let debug_target = KadId([200u8; 16]);
    start_lookup(&mut svc, debug_target, LookupKind::Debug, None, now);

    assert!(svc.lookup_queue.len() <= LOOKUP_QUEUE_MAX);
    assert!(
        svc.lookup_queue
            .iter()
            .any(|task| matches!(task.kind, LookupKind::Debug) && task.target == debug_target)
    );
}

#[test]
fn build_status_reports_source_store_totals() {
    let (_tx, rx) = mpsc::channel(1);
    let mut svc = KadService::new(KadId([0u8; 16]), rx);
    let started = Instant::now();

    let file_a = KadId([1u8; 16]);
    let file_b = KadId([2u8; 16]);
    let source_a = KadId([3u8; 16]);
    let source_b = KadId([4u8; 16]);
    let source_c = KadId([5u8; 16]);

    svc.sources_by_file.entry(file_a).or_default().insert(
        source_a,
        KadSourceEntry {
            source_id: source_a,
            tcp_dest: [11u8; I2P_DEST_LEN],
            udp_dest: [11u8; I2P_DEST_LEN],
        },
    );
    svc.sources_by_file.entry(file_a).or_default().insert(
        source_b,
        KadSourceEntry {
            source_id: source_b,
            tcp_dest: [12u8; I2P_DEST_LEN],
            udp_dest: [12u8; I2P_DEST_LEN],
        },
    );
    svc.sources_by_file.entry(file_b).or_default().insert(
        source_c,
        KadSourceEntry {
            source_id: source_c,
            tcp_dest: [13u8; I2P_DEST_LEN],
            udp_dest: [13u8; I2P_DEST_LEN],
        },
    );

    let st = status::build_status_impl(&mut svc, started);
    assert_eq!(st.source_store_files, 2);
    assert_eq!(st.source_store_entries_total, 3);
}

#[test]
fn source_store_limits_bound_files_per_file_and_total_entries() {
    let (_tx, rx) = mpsc::channel(1);
    let mut svc = KadService::new(KadId([0u8; 16]), rx);
    let cfg = KadServiceConfig {
        source_store_max_files: 2,
        source_store_max_sources_per_file: 2,
        source_store_max_total_sources: 3,
        ..KadServiceConfig::default()
    };

    for file_byte in 1..=3 {
        let file = KadId([file_byte; 16]);
        for source_byte in 1..=3 {
            let source = KadId([file_byte * 10 + source_byte; 16]);
            svc.sources_by_file.entry(file).or_default().insert(
                source,
                KadSourceEntry {
                    source_id: source,
                    tcp_dest: [source_byte; I2P_DEST_LEN],
                    udp_dest: [source_byte; I2P_DEST_LEN],
                },
            );
        }
    }

    enforce_source_store_limits(&mut svc, &cfg);

    let (files, entries) = source_store_totals(&svc);
    assert!(files <= cfg.source_store_max_files);
    assert!(entries <= cfg.source_store_max_total_sources);
    assert!(
        svc.sources_by_file
            .values()
            .all(|sources| sources.len() <= cfg.source_store_max_sources_per_file)
    );
}

#[test]
fn source_probe_tracks_first_send_response_latency_and_results() {
    let (_tx, rx) = mpsc::channel(1);
    let mut svc = KadService::new(KadId([0u8; 16]), rx);
    let file = KadId([9u8; 16]);
    let t0 = Instant::now();
    let t1 = t0 + Duration::from_millis(25);
    let t2 = t0 + Duration::from_millis(40);
    let t3 = t0 + Duration::from_millis(75);

    mark_source_publish_sent(&mut svc, file, t0);
    mark_source_search_sent(&mut svc, file, t1);
    on_source_publish_response(&mut svc, file, "peer-a", t2);
    on_source_search_response(&mut svc, file, "peer-a", 3, t3);

    let st = svc
        .source_probe_by_file
        .get(&file)
        .expect("probe state exists");
    assert_eq!(st.search_result_events, 1);
    assert_eq!(st.search_results_total, 3);
    assert_eq!(st.last_search_results, 3);
    assert!(st.first_publish_sent_at.is_some());
    assert!(st.first_search_sent_at.is_some());
    assert!(st.first_publish_res_at.is_some());
    assert!(st.first_search_res_at.is_some());

    let status = status::build_status_impl(&mut svc, t0);
    assert_eq!(status.source_probe_first_publish_responses, 1);
    assert_eq!(status.source_probe_first_search_responses, 1);
    assert_eq!(status.source_probe_search_results_total, 3);
    assert_eq!(status.source_probe_publish_latency_ms_total, 40);
    assert_eq!(status.source_probe_search_latency_ms_total, 50);
}

#[test]
fn shared_publish_status_combines_source_and_keyword_response_state() {
    let (_tx, rx) = mpsc::channel(1);
    let mut svc = KadService::new(KadId([7u8; 16]), rx);
    let file = KadId([9u8; 16]);
    let keyword_a = KadId([1u8; 16]);
    let keyword_b = KadId([2u8; 16]);
    let t0 = Instant::now();
    let t1 = t0 + Duration::from_millis(40);

    svc.sources_by_file.entry(file).or_default().insert(
        svc.routing.my_id(),
        KadSourceEntry {
            source_id: svc.routing.my_id(),
            tcp_dest: [0u8; I2P_DEST_LEN],
            udp_dest: [0u8; I2P_DEST_LEN],
        },
    );
    mark_source_publish_sent(&mut svc, file, t0);
    on_source_publish_response(&mut svc, file, "peer-a", t1);
    svc.keyword_jobs.insert(
        keyword_a,
        KeywordJob {
            created_at: t0,
            next_lookup_at: t0,
            next_search_at: t0,
            next_publish_at: t0,
            keyword_label: None,
            sent_to_search: HashSet::new(),
            sent_to_publish: HashSet::new(),
            want_search: false,
            publish: Some(KeywordPublishSpec {
                file,
                filename: "shared.bin".to_string(),
                file_size: 1,
                file_type: None,
            }),
            got_publish_ack: true,
            publish_ack_file: Some(file),
        },
    );
    svc.keyword_jobs.insert(
        keyword_b,
        KeywordJob {
            created_at: t0,
            next_lookup_at: t0,
            next_search_at: t0,
            next_publish_at: t0,
            keyword_label: None,
            sent_to_search: HashSet::new(),
            sent_to_publish: HashSet::new(),
            want_search: false,
            publish: Some(KeywordPublishSpec {
                file,
                filename: "shared.bin".to_string(),
                file_size: 1,
                file_type: None,
            }),
            got_publish_ack: false,
            publish_ack_file: None,
        },
    );

    let status = shared_publish_status_for_file(&svc, file);
    assert!(status.local_source_cached);
    assert!(status.source_publish_response_received);
    assert_eq!(status.source_publish_first_response_latency_ms, Some(40));
    assert_eq!(status.keyword_publish_total, 2);
    assert_eq!(status.keyword_publish_acked, 1);
}

#[test]
fn shared_publish_status_keeps_counting_acked_keywords_after_publish_is_cleared() {
    let (_tx, rx) = mpsc::channel(1);
    let mut svc = KadService::new(KadId([1u8; 16]), rx);
    let file = KadId([9u8; 16]);
    let keyword = KadId([2u8; 16]);
    let now = Instant::now();

    svc.keyword_jobs.insert(
        keyword,
        KeywordJob {
            created_at: now,
            next_lookup_at: now,
            next_search_at: now,
            next_publish_at: now,
            keyword_label: None,
            sent_to_search: HashSet::new(),
            sent_to_publish: HashSet::new(),
            want_search: false,
            publish: None,
            got_publish_ack: true,
            publish_ack_file: Some(file),
        },
    );

    let status = shared_publish_status_for_file(&svc, file);
    assert_eq!(status.keyword_publish_total, 1);
    assert_eq!(status.keyword_publish_acked, 1);
}

#[test]
fn cache_local_published_source_inserts_local_entry_once() {
    let (_tx, rx) = mpsc::channel(1);
    let my_id = KadId([9u8; 16]);
    let mut svc = KadService::new(my_id, rx);
    let file = KadId([7u8; 16]);
    let mut my_dest = [0u8; I2P_DEST_LEN];
    my_dest[0] = 42;
    let crypto = KadServiceCrypto {
        my_kad_id: my_id,
        my_dest_hash: 0,
        udp_key_secret: 0,
        my_dest,
        my_transfer_dest: [0x24; I2P_DEST_LEN],
    };
    let cfg = KadServiceConfig::default();

    cache_local_published_source(&mut svc, crypto, &cfg, file);
    cache_local_published_source(&mut svc, crypto, &cfg, file);

    let by_file = svc.sources_by_file.get(&file).expect("file entry exists");
    assert_eq!(by_file.len(), 1);
    let entry = by_file.get(&crypto.my_kad_id).expect("local source entry");
    assert_eq!(entry.tcp_dest, crypto.my_transfer_dest);
    assert_eq!(entry.udp_dest, crypto.my_dest);
}

#[test]
fn source_store_zero_limits_preserve_local_source_entries() {
    let (_tx, rx) = mpsc::channel(1);
    let local_id = KadId([7u8; 16]);
    let mut svc = KadService::new(local_id, rx);
    let cfg = KadServiceConfig {
        source_store_max_files: 0,
        source_store_max_sources_per_file: 0,
        source_store_max_total_sources: 0,
        ..KadServiceConfig::default()
    };
    let local_file = KadId([1u8; 16]);
    let remote_file = KadId([2u8; 16]);
    let remote_source = KadId([3u8; 16]);

    svc.sources_by_file.entry(local_file).or_default().insert(
        local_id,
        KadSourceEntry {
            source_id: local_id,
            tcp_dest: [1u8; I2P_DEST_LEN],
            udp_dest: [1u8; I2P_DEST_LEN],
        },
    );
    svc.sources_by_file.entry(remote_file).or_default().insert(
        remote_source,
        KadSourceEntry {
            source_id: remote_source,
            tcp_dest: [2u8; I2P_DEST_LEN],
            udp_dest: [2u8; I2P_DEST_LEN],
        },
    );

    enforce_source_store_limits(&mut svc, &cfg);

    assert!(
        svc.sources_by_file
            .get(&local_file)
            .is_some_and(|sources| sources.contains_key(&local_id))
    );
    assert!(!svc.sources_by_file.contains_key(&remote_file));
}

#[test]
fn tracked_out_cleanup_and_match_counters_are_reported() {
    let (_tx, rx) = mpsc::channel(1);
    let mut svc = KadService::new(KadId([0u8; 16]), rx);
    let started = Instant::now();
    let now = started + Duration::from_secs(5);
    let old = now - TRACKED_OUT_REQUEST_TTL - Duration::from_secs(1);

    track_outgoing_request(
        &mut svc,
        "peer-old",
        KADEMLIA2_SEARCH_KEY_REQ,
        Some(KadId([7; 16])),
        old,
        None,
    );
    track_outgoing_request(
        &mut svc,
        "peer-a",
        KADEMLIA2_SEARCH_KEY_REQ,
        Some(KadId([7; 16])),
        now,
        None,
    );
    assert!(
        consume_tracked_out_request(
            &mut svc,
            "peer-a",
            KADEMLIA2_SEARCH_RES,
            &[KADEMLIA2_SEARCH_KEY_REQ],
            Some(KadId([7; 16])),
            now
        )
        .is_some()
    );
    assert!(
        consume_tracked_out_request(
            &mut svc,
            "peer-b",
            KADEMLIA2_SEARCH_RES,
            &[KADEMLIA2_SEARCH_KEY_REQ],
            Some(KadId([7; 16])),
            now
        )
        .is_none()
    );

    let st = status::build_status_impl(&mut svc, started);
    assert_eq!(st.tracked_out_matched, 1);
    assert_eq!(st.tracked_out_unmatched, 1);
    assert_eq!(st.tracked_out_expired, 1);
    assert_eq!(st.tracked_out_requests, 0);
}

#[test]
fn build_status_reports_cumulative_totals_across_windows() {
    let (_tx, rx) = mpsc::channel(1);
    let mut svc = KadService::new(KadId([0u8; 16]), rx);
    let started = Instant::now();

    svc.stats_window.sent_reqs = 2;
    svc.stats_window.recv_ress = 1;
    svc.stats_window.timeouts = 1;
    svc.stats_window.tracked_out_matched = 1;
    svc.stats_window.tracked_out_unmatched = 1;
    svc.stats_window.tracked_out_expired = 1;
    svc.stats_window.outbound_shaper_delayed = 3;
    svc.stats_window.dropped_legacy_kad1 = 2;
    svc.stats_window.dropped_unhandled_opcode = 3;
    svc.note_sam_framing_desync();
    let st1 = status::build_status_impl(&mut svc, started);
    assert_eq!(st1.sent_reqs_total, 2);
    assert_eq!(st1.recv_ress_total, 1);
    assert_eq!(st1.timeouts_total, 1);
    assert_eq!(st1.tracked_out_matched_total, 1);
    assert_eq!(st1.tracked_out_unmatched_total, 1);
    assert_eq!(st1.tracked_out_expired_total, 1);
    assert_eq!(st1.outbound_shaper_delayed_total, 3);
    assert_eq!(st1.dropped_legacy_kad1_total, 2);
    assert_eq!(st1.dropped_unhandled_opcode_total, 3);
    assert_eq!(st1.sam_framing_desync_total, 1);
    assert_eq!(st1.recv_req_total, st1.sent_reqs_total);
    assert_eq!(st1.recv_res_total, st1.recv_ress_total);

    svc.stats_window.sent_reqs = 5;
    svc.stats_window.recv_ress = 4;
    svc.stats_window.timeouts = 2;
    svc.stats_window.tracked_out_matched = 2;
    svc.stats_window.tracked_out_unmatched = 2;
    svc.stats_window.tracked_out_expired = 2;
    svc.stats_window.outbound_shaper_delayed = 7;
    svc.stats_window.dropped_legacy_kad1 = 1;
    svc.stats_window.dropped_unhandled_opcode = 4;
    svc.note_sam_framing_desync();
    let st2 = status::build_status_impl(&mut svc, started);
    assert_eq!(st2.sent_reqs_total, 7);
    assert_eq!(st2.recv_ress_total, 5);
    assert_eq!(st2.timeouts_total, 3);
    assert_eq!(st2.tracked_out_matched_total, 3);
    assert_eq!(st2.tracked_out_unmatched_total, 3);
    assert_eq!(st2.tracked_out_expired_total, 3);
    assert_eq!(st2.outbound_shaper_delayed_total, 10);
    assert_eq!(st2.dropped_legacy_kad1_total, 3);
    assert_eq!(st2.dropped_unhandled_opcode_total, 7);
    assert_eq!(st2.sam_framing_desync_total, 2);
}

#[test]
fn build_status_reports_pending_overdue_metrics() {
    let (_tx, rx) = mpsc::channel(1);
    let mut svc = KadService::new(KadId([0u8; 16]), rx);
    let started = Instant::now();
    let now = Instant::now();
    svc.pending_reqs.insert(
        ("peer-late".to_string(), KadId([1; 16])),
        now - Duration::from_millis(750),
    );
    svc.pending_reqs.insert(
        ("peer-future".to_string(), KadId([1; 16])),
        now + Duration::from_secs(5),
    );

    let st = status::build_status_impl(&mut svc, started);
    assert_eq!(st.pending, 2);
    assert_eq!(st.pending_overdue, 1);
    assert!(st.pending_max_overdue_ms >= 700);
}

#[test]
fn kad_opcode_name_labels_legacy_kad1_publish_req() {
    assert_eq!(
        kad_opcode_name(KADEMLIA_PUBLISH_REQ_DEPRECATED),
        "KADEMLIA_PUBLISH_REQ"
    );
}

#[test]
fn shaper_enforces_peer_and_global_caps() {
    let (_tx, rx) = mpsc::channel(1);
    let mut svc = KadService::new(KadId([0u8; 16]), rx);
    let mut cfg = KadServiceConfig {
        outbound_shaper_base_delay_ms: 0,
        outbound_shaper_jitter_ms: 0,
        outbound_shaper_global_min_interval_ms: 0,
        outbound_shaper_peer_min_interval_ms: 0,
        outbound_shaper_global_max_per_sec: 10,
        outbound_shaper_peer_max_per_sec: 1,
        ..Default::default()
    };

    let now = Instant::now();
    let first = shaper_schedule_send(&mut svc, &cfg, OutboundClass::Query, "peer-a", now);
    assert!(first.is_some());
    shaper_mark_sent(&mut svc, OutboundClass::Query, "peer-a", now);

    let second = shaper_schedule_send(&mut svc, &cfg, OutboundClass::Query, "peer-a", now);
    assert!(second.is_none());
    assert_eq!(svc.stats_window.outbound_shaper_drop_peer_cap, 1);

    cfg.outbound_shaper_peer_max_per_sec = 10;
    cfg.outbound_shaper_global_max_per_sec = 1;
    let third = shaper_schedule_send(&mut svc, &cfg, OutboundClass::Query, "peer-b", now);
    assert!(third.is_none());
    assert_eq!(svc.stats_window.outbound_shaper_drop_global_cap, 1);
}

#[test]
fn shaper_applies_peer_min_interval_delay() {
    let (_tx, rx) = mpsc::channel(1);
    let mut svc = KadService::new(KadId([0u8; 16]), rx);
    let cfg = KadServiceConfig {
        outbound_shaper_base_delay_ms: 0,
        outbound_shaper_jitter_ms: 0,
        outbound_shaper_global_min_interval_ms: 0,
        outbound_shaper_peer_min_interval_ms: 100,
        outbound_shaper_global_max_per_sec: 10,
        outbound_shaper_peer_max_per_sec: 10,
        ..Default::default()
    };

    let now = Instant::now();
    let scheduled = shaper_schedule_send(&mut svc, &cfg, OutboundClass::Query, "peer-a", now)
        .expect("first schedule");
    shaper_mark_sent(&mut svc, OutboundClass::Query, "peer-a", now);
    assert!(scheduled >= now);

    let next = shaper_schedule_send(&mut svc, &cfg, OutboundClass::Query, "peer-a", now)
        .expect("second schedule");
    assert!(next >= now + Duration::from_millis(100));
}

#[test]
fn shaper_response_lane_bypasses_query_delay_budget() {
    let (_tx, rx) = mpsc::channel(1);
    let mut svc = KadService::new(KadId([0u8; 16]), rx);
    let cfg = KadServiceConfig {
        outbound_shaper_base_delay_ms: 5,
        outbound_shaper_jitter_ms: 0,
        outbound_shaper_global_min_interval_ms: 100,
        outbound_shaper_peer_min_interval_ms: 100,
        ..Default::default()
    };
    let now = Instant::now();

    shaper_mark_sent(&mut svc, OutboundClass::Response, "peer-a", now);
    let q = shaper_schedule_send(&mut svc, &cfg, OutboundClass::Query, "peer-a", now)
        .expect("query schedule");
    assert_eq!(q, now);

    let r = shaper_schedule_send(&mut svc, &cfg, OutboundClass::Response, "peer-a", now)
        .expect("response schedule");
    assert_eq!(r, now);
}

#[test]
fn shaper_query_lane_does_not_require_base_delay() {
    let (_tx, rx) = mpsc::channel(1);
    let mut svc = KadService::new(KadId([0u8; 16]), rx);
    let cfg = KadServiceConfig {
        outbound_shaper_base_delay_ms: 25,
        outbound_shaper_jitter_ms: 25,
        outbound_shaper_global_min_interval_ms: 0,
        outbound_shaper_peer_min_interval_ms: 0,
        ..Default::default()
    };
    let now = Instant::now();
    let q = shaper_schedule_send(&mut svc, &cfg, OutboundClass::Query, "peer-a", now)
        .expect("query schedule");
    assert_eq!(q, now);
}

#[test]
fn shaper_response_lane_caps_can_be_disabled_with_zero_base_caps() {
    let (_tx, rx) = mpsc::channel(1);
    let mut svc = KadService::new(KadId([0u8; 16]), rx);
    let cfg = KadServiceConfig {
        outbound_shaper_global_max_per_sec: 0,
        outbound_shaper_peer_max_per_sec: 0,
        ..Default::default()
    };
    let now = Instant::now();

    for _ in 0..64 {
        let scheduled =
            shaper_schedule_send(&mut svc, &cfg, OutboundClass::Response, "peer-a", now)
                .expect("response send should not be capped when base caps are disabled");
        assert_eq!(scheduled, now);
        shaper_mark_sent(&mut svc, OutboundClass::Response, "peer-a", now);
    }

    assert_eq!(svc.stats_window.outbound_shaper_drop_global_cap, 0);
    assert_eq!(svc.stats_window.outbound_shaper_drop_peer_cap, 0);
}

#[test]
fn shaper_cleanup_evicts_stale_peer_state() {
    let (_tx, rx) = mpsc::channel(1);
    let mut svc = KadService::new(KadId([0u8; 16]), rx);
    let now = Instant::now();
    let stale = now - SHAPER_PEER_STATE_TTL - Duration::from_secs(1);

    svc.shaper_last_peer_send
        .insert("old-peer".to_string(), stale);
    svc.shaper_last_peer_send
        .insert("new-peer".to_string(), now - Duration::from_secs(10));

    shaper_cleanup_stale_peers(&mut svc, now);
    assert!(!svc.shaper_last_peer_send.contains_key("old-peer"));
    assert!(svc.shaper_last_peer_send.contains_key("new-peer"));
}

async fn loopback_kad() -> (
    KadService,
    SamKadSocket,
    tokio::net::UdpSocket,
    KadServiceCrypto,
    KadServiceConfig,
) {
    let local = std::net::Ipv4Addr::LOCALHOST;
    let bridge = tokio::net::UdpSocket::bind((local, 0)).await.unwrap();
    let sock = crate::i2p::sam::SamDatagramSocket::bind_for_forwarding(
        "test",
        local.into(),
        bridge.local_addr().unwrap().port(),
        local.into(),
        0,
    )
    .await
    .unwrap();
    let (_tx, rx) = mpsc::channel(1);
    let crypto = KadServiceCrypto {
        my_kad_id: KadId([9; 16]),
        my_dest_hash: 42,
        udp_key_secret: 10,
        my_dest: [9; I2P_DEST_LEN],
        my_transfer_dest: [10; I2P_DEST_LEN],
    };
    let cfg = KadServiceConfig {
        outbound_shaper_global_min_interval_ms: 0,
        outbound_shaper_peer_min_interval_ms: 0,
        ..Default::default()
    };
    (
        KadService::new(crypto.my_kad_id, rx),
        SamKadSocket::UdpForward(sock),
        bridge,
        crypto,
        cfg,
    )
}

#[tokio::test]
async fn source_reply_counts_only_sent_records_and_honors_offset() {
    let (mut svc, mut sock, bridge, crypto, cfg) = loopback_kad().await;
    let file = KadId([8; 16]);
    let dest = make_node(1, 8).udp_dest_b64();
    for i in 0..64u8 {
        let source_id = KadId([i; 16]);
        svc.sources_by_file.entry(file).or_default().insert(
            source_id,
            KadSourceEntry {
                source_id,
                tcp_dest: [i; I2P_DEST_LEN],
                udp_dest: [i; I2P_DEST_LEN],
            },
        );
    }
    let request = KadPacket::encode(
        KADEMLIA2_SEARCH_SOURCE_REQ,
        &encode_kad2_search_source_req(file, 7, 2048),
    );
    handle_inbound(
        &mut svc,
        &mut sock,
        dest.clone(),
        request.clone(),
        crypto,
        &cfg,
    )
    .await
    .unwrap();
    let mut bytes = vec![0; 10_000];
    let mut answers = Vec::new();
    for count in [10, 10, 10, 10, 10, 7] {
        let n = tokio::time::timeout(Duration::from_secs(2), bridge.recv(&mut bytes))
            .await
            .unwrap()
            .unwrap();
        let (_, frame) = bytes[..n].split_at(bytes[..n].iter().position(|&b| b == 10).unwrap() + 1);
        assert!(frame.len() <= sock.reply_budget());
        let decoded = decode_kad2_search_res(&KadPacket::decode(frame).unwrap().payload).unwrap();
        assert_eq!(decoded.results.len(), count);
        answers.extend(decoded.results.into_iter().map(|row| row.answer));
    }
    assert_eq!(
        answers,
        (7..64).map(|id| KadId([id; 16])).collect::<Vec<_>>()
    );
    assert_eq!(svc.stats_window.source_search_results_served, 57);

    // A shaper drop is still a store hit, but serves no additional records.
    svc.shaper_global_sent_in_window
        .insert(OutboundClass::Response, u32::MAX);
    handle_inbound(&mut svc, &mut sock, dest, request, crypto, &cfg)
        .await
        .unwrap();
    assert_eq!(svc.stats_window.source_search_hits, 2);
    assert_eq!(svc.stats_window.source_search_results_served, 57);
}

#[tokio::test]
async fn node_replies_match_peer_and_target_before_learning_or_consuming() {
    let (mut svc, mut sock, _bridge, crypto, cfg) = loopback_kad().await;
    let peer = make_node(1, 8);
    let dest = peer.udp_dest_b64();
    let first = KadId([3; 16]);
    let second = KadId([4; 16]);
    for target in [first, second] {
        assert!(
            send_kad2_req(&mut svc, &mut sock, crypto, &cfg, 4, target, &peer)
                .await
                .unwrap()
        );
    }
    let learned = KadId([5; 16]);
    let reply = |target| {
        let contact = crate::kad::wire::Kad2Contact {
            node_id: learned,
            kad_version: 8,
            udp_dest: [5; I2P_DEST_LEN],
        };
        KadPacket::encode(KADEMLIA2_RES, &encode_kad2_res(target, &[contact]))
    };
    let mut broken = reply(first);
    broken.pop();
    for (sender, packet) in [
        (dest.clone(), broken),
        (make_node(2, 8).udp_dest_b64(), reply(first)),
        (dest.clone(), reply(KadId([6; 16]))),
    ] {
        handle_inbound(&mut svc, &mut sock, sender, packet, crypto, &cfg)
            .await
            .unwrap();
        assert_eq!(svc.stats_window.tracked_out_matched, 0);
        assert!(!svc.routing.contains_id(learned));
    }
    assert_eq!(svc.pending_reqs.len(), 2);
    for (target, pending) in [(second, 1), (second, 1), (first, 0)] {
        handle_inbound(
            &mut svc,
            &mut sock,
            dest.clone(),
            reply(target),
            crypto,
            &cfg,
        )
        .await
        .unwrap();
        assert_eq!(svc.pending_reqs.len(), pending);
        assert_eq!(svc.stats_window.tracked_out_matched, 2 - pending as u64);
    }
    assert!(svc.routing.contains_id(learned));
    assert_eq!(svc.stats_window.recv_ress, 2);
}

#[tokio::test]
async fn expired_lookup_reply_cannot_clear_a_newer_target() {
    let (mut svc, mut sock, _bridge, crypto, cfg) = loopback_kad().await;
    let peer = make_node(1, 8);
    let old = KadId([3; 16]);
    let new = KadId([4; 16]);
    assert!(
        send_kad2_req(&mut svc, &mut sock, crypto, &cfg, 4, old, &peer)
            .await
            .unwrap()
    );
    for deadline in svc.pending_reqs.values_mut() {
        *deadline = Instant::now() - Duration::from_secs(1);
    }
    maintenance(&mut svc, &cfg).await;
    assert!(
        send_kad2_req(&mut svc, &mut sock, crypto, &cfg, 4, new, &peer)
            .await
            .unwrap()
    );
    let old_reply = KadPacket::encode(KADEMLIA2_RES, &encode_kad2_res(old, &[]));
    handle_inbound(
        &mut svc,
        &mut sock,
        peer.udp_dest_b64(),
        old_reply,
        crypto,
        &cfg,
    )
    .await
    .unwrap();
    assert_eq!(svc.pending_reqs.len(), 1);
    assert_eq!(svc.stats_window.tracked_out_matched, 0);
    assert_eq!(svc.stats_window.timeouts, 1);
}

#[tokio::test]
async fn search_replies_match_family_key_and_peer_in_reverse_order() {
    let (mut svc, mut sock, _bridge, crypto, cfg) = loopback_kad().await;
    let peer = make_node(1, 8);
    let dest = peer.udp_dest_b64();
    let file = KadId([2; 16]);
    let keyword = KadId([3; 16]);
    let sender = KadId(peer.client_id);
    for (op, key, payload, expected) in [
        (
            KADEMLIA2_SEARCH_SOURCE_REQ,
            file,
            encode_kad2_search_source_req(file, 0, 7),
            true,
        ),
        (
            KADEMLIA2_SEARCH_KEY_REQ,
            keyword,
            encode_kad2_search_key_req(keyword, 0),
            true,
        ),
        // An empty result could not distinguish these two searches.
        (
            KADEMLIA2_SEARCH_KEY_REQ,
            file,
            encode_kad2_search_key_req(file, 0),
            false,
        ),
    ] {
        let sent = send_kad2_packet(
            &mut svc, &mut sock, &cfg, &peer, crypto, op, key, &payload, None,
        )
        .await
        .unwrap();
        assert_eq!(sent.is_some(), expected);
    }
    let row = (KadId([4; 16]), [5; I2P_DEST_LEN], [6; I2P_DEST_LEN]);
    let source = |key| crate::kad::wire::encode_kad2_search_res_sources(sender, key, &[row]);
    let page = crate::kad::wire::encode_kad2_search_res_keyword(
        sender,
        keyword,
        &[(file, "sample".into(), 7, None)],
    );
    let mut broken = source(file);
    broken.pop();
    for (body, count) in [
        (broken, 0),
        (source(keyword), 0),
        (source(KadId([7; 16])), 0),
        (page.clone(), 1),
        (page, 1),
        (source(file), 2),
    ] {
        let packet = KadPacket::encode(KADEMLIA2_SEARCH_RES, &body);
        handle_inbound(&mut svc, &mut sock, dest.clone(), packet, crypto, &cfg)
            .await
            .unwrap();
        assert_eq!(svc.stats_window.tracked_out_matched, count);
    }
    assert!(svc.sources_by_file.contains_key(&file));
    assert!(!svc.sources_by_file.contains_key(&keyword));
    assert_eq!(svc.stats_window.recv_search_ress, 2);
}

#[tokio::test]
async fn publish_acks_require_matching_shape_and_echoed_id() {
    let (mut svc, mut sock, _bridge, crypto, cfg) = loopback_kad().await;
    let dest = make_node(1, 8).udp_dest_b64();
    let file = KadId([2; 16]);
    let key = KadId([3; 16]);
    for (op, target) in [
        (KADEMLIA2_PUBLISH_KEY_REQ, key),
        (KADEMLIA2_PUBLISH_SOURCE_REQ, file),
    ] {
        track_outgoing_request(&mut svc, &dest, op, Some(target), Instant::now(), None);
    }
    for (body, count) in [
        (encode_kad2_publish_res_for_key(file, 0), 0),
        (encode_kad2_publish_res_for_source(key, 1, 1, 0), 0),
        (encode_kad2_publish_res_for_source(file, 1, 1, 0), 1),
        (encode_kad2_publish_res_for_key(key, 0), 2),
    ] {
        let packet = KadPacket::encode(KADEMLIA2_PUBLISH_RES, &body);
        handle_inbound(&mut svc, &mut sock, dest.clone(), packet, crypto, &cfg)
            .await
            .unwrap();
        assert_eq!(svc.stats_window.tracked_out_matched, count);
    }
}

#[tokio::test]
async fn queued_lookup_gets_a_fresh_window_and_respects_outstanding_alpha() {
    let (mut svc, mut sock, _bridge, crypto, cfg) = loopback_kad().await;
    let now = Instant::now();
    for i in 1..=8 {
        svc.routing.upsert(make_node(i, 8), now);
    }
    let target = KadId([8; 16]);
    let queued = now - Duration::from_secs(cfg.req_timeout_secs * 2);
    start_lookup(&mut svc, target, LookupKind::Debug, Some(2), queued);
    tick_lookups(&mut svc, &mut sock, crypto, &cfg)
        .await
        .unwrap();
    let task = svc
        .active_lookup
        .as_ref()
        .expect("queued time is not active time");
    assert!(task.started_at >= now);
    assert_eq!(task.inflight.len(), 2);
    tick_lookups(&mut svc, &mut sock, crypto, &cfg)
        .await
        .unwrap();
    assert_eq!(svc.pending_reqs.len(), 2);
    let ((expired, _), deadline) = svc.pending_reqs.iter_mut().next().unwrap();
    let expired = expired.clone();
    *deadline = now;
    tick_lookups(&mut svc, &mut sock, crypto, &cfg)
        .await
        .unwrap();
    let task = svc.active_lookup.as_ref().unwrap();
    assert_eq!(task.inflight.len(), 2);
    assert!(!task.inflight.contains(&expired));
    assert_eq!(svc.stats_window.sent_reqs, 3);
    assert_eq!(svc.stats_window.timeouts, 1);
}

#[tokio::test]
async fn lookup_reclaims_slot_when_expiry_runs_during_dispatch() {
    let (mut svc, mut sock, _bridge, crypto, cfg) = loopback_kad().await;
    let now = Instant::now();
    for i in 1..=3 {
        svc.routing.upsert(make_node(i, 8), now);
    }
    start_lookup(&mut svc, KadId([6; 16]), LookupKind::Debug, Some(1), now);
    tick_lookups(&mut svc, &mut sock, crypto, &cfg)
        .await
        .unwrap();
    // A dispatch owns the task locally while its send path cleans up
    // expired requests. The next tick must not count a phantom request.
    let active = svc.active_lookup.take().unwrap();
    let original = active.inflight.iter().next().unwrap().clone();
    *svc.pending_reqs.values_mut().next().unwrap() = now;
    cleanup_tracked_out_requests(&mut svc, Instant::now());
    svc.active_lookup = Some(active);
    tick_lookups(&mut svc, &mut sock, crypto, &cfg)
        .await
        .unwrap();
    let inflight = &svc.active_lookup.as_ref().unwrap().inflight;
    assert_eq!(inflight.len(), 1);
    assert!(!inflight.contains(&original));
    assert_eq!(svc.stats_window.sent_reqs, 2);
    assert_eq!(svc.stats_window.timeouts, 1);
}

mod imule_interop {
    use super::*;
    use crate::kad::wire;
    fn destination(n: u8) -> [u8; 387] {
        let mut out = [n; 387];
        out[384..].fill(0);
        out
    }
    async fn next_frame(bridge: &tokio::net::UdpSocket) -> KadPacket {
        let mut b = vec![0u8; 12000];
        let n = tokio::time::timeout(Duration::from_secs(2), bridge.recv(&mut b))
            .await
            .unwrap()
            .unwrap();
        let offset = b[..n].iter().position(|&v| v == 10).unwrap() + 1;
        KadPacket::decode(&b[offset..n]).unwrap()
    }
    #[tokio::test]
    async fn hello_version() {
        let (mut svc, mut sock, bridge, mut crypto, cfg) = loopback_kad().await;
        crypto.my_dest = destination(9);
        let peer = make_node(1, 8);
        let now = Instant::now();
        let _ = svc.routing.upsert(peer.clone(), now);
        maybe_send_hello_to_peer(
            &mut svc,
            &mut sock,
            crypto,
            &cfg,
            &peer,
            now,
            Duration::from_secs(60),
        )
        .await
        .unwrap();
        let pkt = next_frame(&bridge).await;
        assert_eq!(pkt.opcode, KADEMLIA2_HELLO_REQ);
        assert_eq!(
            wire::decode_kad2_hello(&pkt.payload).unwrap().kad_version,
            8
        );
    }
    #[tokio::test]
    async fn bootstrap_stream_address() {
        let (mut svc, mut sock, bridge, mut crypto, cfg) = loopback_kad().await;
        crypto.my_dest = destination(9);
        crypto.my_transfer_dest = destination(10);
        handle_inbound(
            &mut svc,
            &mut sock,
            make_node(1, 8).udp_dest_b64(),
            KadPacket::encode(KADEMLIA2_BOOTSTRAP_REQ, &[]),
            crypto,
            &cfg,
        )
        .await
        .unwrap();
        let pkt = next_frame(&bridge).await;
        assert_eq!(pkt.opcode, KADEMLIA2_BOOTSTRAP_RES);
        let res = wire::decode_kad2_bootstrap_res(&pkt.payload).unwrap();
        assert!(
            res.sender_tcp_dest == crypto.my_transfer_dest,
            "TCP field contains datagram address = {}",
            res.sender_tcp_dest == crypto.my_dest
        );
    }
    #[tokio::test]
    async fn verified_referrals() {
        let (mut svc, mut sock, bridge, crypto, cfg) = loopback_kad().await;
        let mut candidate = make_node(4, 8);
        candidate.verified = false;
        let _ = svc.routing.upsert(candidate.clone(), Instant::now());
        let req = wire::encode_kad2_req(
            5,
            KadId([3; 16]),
            crypto.my_kad_id,
            KadId(make_node(1, 8).client_id),
        );
        handle_inbound(
            &mut svc,
            &mut sock,
            make_node(1, 8).udp_dest_b64(),
            KadPacket::encode(KADEMLIA2_REQ, &req),
            crypto,
            &cfg,
        )
        .await
        .unwrap();
        let mut b = [0; 8192];
        let n = tokio::time::timeout(Duration::from_secs(2), bridge.recv(&mut b))
            .await
            .unwrap()
            .unwrap();
        let offset = b[..n].iter().position(|&v| v == 10).unwrap() + 1;
        let packet = KadPacket::decode(&b[offset..n]).unwrap();
        assert_eq!(packet.opcode, KADEMLIA2_RES);
        let res = wire::decode_kad2_res(&packet.payload).unwrap();
        assert!(
            !res.contacts
                .iter()
                .any(|c| c.node_id.0 == candidate.client_id),
            "Unverified contact appeared in a KAD2 node reply"
        );
    }
}

#[tokio::test]
async fn search_window_matches_once_and_expires_without_becoming_a_timeout() {
    let (mut svc, mut sock, _bridge, crypto, cfg) = loopback_kad().await;
    let peer = make_node(1, 8);
    let key = KadId([2; 16]);
    let now = Instant::now();
    track_outgoing_request(
        &mut svc,
        &peer.udp_dest_b64(),
        KADEMLIA2_SEARCH_SOURCE_REQ,
        Some(key),
        now,
        None,
    );
    let page = |range: std::ops::RangeInclusive<u8>| {
        let rows: Vec<_> = range
            .map(|id| (KadId([id; 16]), [id; 387], [id; 387]))
            .collect();
        KadPacket::encode(
            KADEMLIA2_SEARCH_RES,
            &crate::kad::wire::encode_kad2_search_res_sources(KadId(peer.client_id), key, &rows),
        )
    };
    handle_inbound(
        &mut svc,
        &mut sock,
        make_node(2, 8).udp_dest_b64(),
        page(1..=12),
        crypto,
        &cfg,
    )
    .await
    .unwrap();
    assert!(!svc.sources_by_file.contains_key(&key));
    for range in [13..=13, 13..=13, 1..=12, 5..=13] {
        handle_inbound(
            &mut svc,
            &mut sock,
            peer.udp_dest_b64(),
            page(range),
            crypto,
            &cfg,
        )
        .await
        .unwrap();
    }
    assert_eq!(svc.sources_by_file[&key].len(), 13);
    assert_eq!(svc.stats_window.search_results, 13);
    assert_eq!(svc.stats_window.recv_search_ress, 2);
    assert_eq!(svc.stats_window.tracked_out_matched, 1);
    cleanup_tracked_out_requests(&mut svc, Instant::now() + Duration::from_secs(16));
    handle_inbound(
        &mut svc,
        &mut sock,
        peer.udp_dest_b64(),
        page(14..=14),
        crypto,
        &cfg,
    )
    .await
    .unwrap();
    assert_eq!(svc.sources_by_file[&key].len(), 13);
    assert_eq!(svc.stats_window.tracked_out_expired, 0);
    assert_eq!(svc.stats_window.tracked_out_unmatched, 2);
}

#[tokio::test]
async fn hello_ack_requires_challenge_key_and_destination_owner() {
    let (mut svc, mut sock, _bridge, crypto, cfg) = loopback_kad().await;
    let peer = make_node(1, 8);
    let id = KadId(peer.client_id);
    let dest = peer.udp_dest_b64();
    let key = udp_crypto::udp_verify_key(crypto.udp_key_secret, peer.udp_dest_hash_code());
    let req = KadPacket::encode(
        KADEMLIA2_HELLO_REQ,
        &encode_kad2_hello_req(8, id, &peer.udp_dest),
    );
    handle_inbound(&mut svc, &mut sock, dest.clone(), req, crypto, &cfg)
        .await
        .unwrap();
    for (claim, k, tags, total) in [
        (id, key, 1, 0),
        (KadId([5; 16]), key, 0, 0),
        (id, 0, 0, 0),
        (id, key, 0, 1),
        (id, key, 0, 1),
    ] {
        let mut body = claim.to_crypt_bytes().to_vec();
        body.push(tags);
        let plain = KadPacket::encode(KADEMLIA2_HELLO_RES_ACK, &body);
        let packet = udp_crypto::encrypt_kad_packet(&plain, crypto.my_kad_id, k, 19).unwrap();
        handle_inbound(&mut svc, &mut sock, dest.clone(), packet, crypto, &cfg)
            .await
            .unwrap();
        assert_eq!(svc.stats_window.recv_hello_acks, total);
        assert_eq!(
            svc.routing.get_by_dest(&dest).unwrap().node.verified,
            total == 1
        );
    }
}

#[tokio::test]
async fn empty_search_is_terminal_and_repeat_pages_are_bounded() {
    let (mut svc, mut sock, _bridge, crypto, cfg) = loopback_kad().await;
    let peer = make_node(1, 8);
    let id = KadId(peer.client_id);
    let dest = peer.udp_dest_b64();
    for n in [1, 2] {
        let key = KadId([n; 16]);
        track_outgoing_request(
            &mut svc,
            &dest,
            KADEMLIA2_SEARCH_KEY_REQ,
            Some(key),
            Instant::now(),
            None,
        );
        for i in 0..34 {
            let rows = if n == 1 && i == 0 {
                vec![]
            } else {
                vec![(KadId([i; 16]), "name".to_owned(), 42, None)]
            };
            let packet = KadPacket::encode(
                KADEMLIA2_SEARCH_RES,
                &crate::kad::wire::encode_kad2_search_res_keyword(id, key, &rows),
            );
            handle_inbound(&mut svc, &mut sock, dest.clone(), packet, crypto, &cfg)
                .await
                .unwrap();
        }
    }
    assert_eq!(svc.stats_window.tracked_out_matched, 2);
    assert_eq!(svc.stats_window.search_results, 32);
    assert_eq!(svc.stats_window.recv_search_ress, 33);
    assert!(
        sock.send_to(&dest, &vec![0; sock.reply_budget() + 1])
            .await
            .is_err()
    );
}

mod discovery;
