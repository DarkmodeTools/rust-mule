use super::*;
use crate::config::DownloadStorage;
use crate::download::{
    ByteRange, PartState,
    hash::PART_SIZE,
    legacy::{KnownMet, LegacyWorkspace, Record, decode_part, encode_part},
    service::start_for_storage,
    transfer::request_block,
};
use crate::share::{canonicalize_share_roots, load_or_rebuild_shared_library};
use std::fs;

#[tokio::test]
async fn staged_multipart_transfer_installs_the_indexed_hashset_before_reserving() {
    let root = std::env::temp_dir().join(format!(
        "rust-mule-hashset-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let shared = root.join("share");
    let source = root.join("source");
    let data = root.join("data");
    for dir in [&shared, &source, &data] {
        fs::create_dir_all(dir).unwrap();
    }
    let size = PART_SIZE as u64 + 65536;
    let bytes = vec![42; size as usize];
    fs::write(shared.join("shared.bin"), &bytes).unwrap();
    let roots = canonicalize_share_roots(&[shared.display().to_string()], &data).unwrap();
    let cache = data.join("library.json");
    let initial = load_or_rebuild_shared_library(&roots, &cache)
        .await
        .unwrap();
    let hash = initial.library.files()[0].file_id.0;
    let expected = initial.library.part_hashes(&hash).unwrap();
    assert_eq!(expected.len(), 2);
    let mut corrupt: serde_json::Value =
        serde_json::from_slice(&fs::read(&cache).unwrap()).unwrap();
    let entry = corrupt["entries"]
        .as_object_mut()
        .unwrap()
        .values_mut()
        .next()
        .unwrap();
    entry["parts"][0][0] = serde_json::json!(expected[0][0] ^ 1);
    fs::write(&cache, serde_json::to_vec(&corrupt).unwrap()).unwrap();
    let rebuilt = load_or_rebuild_shared_library(&roots, &cache)
        .await
        .unwrap();
    assert_eq!(rebuilt.stats.hashed_entries, 1);
    let cached = load_or_rebuild_shared_library(&roots, &cache)
        .await
        .unwrap();
    assert_eq!(cached.stats.reused_entries, 1);
    let uploads = Arc::new(UploadService::new(Arc::new(RwLock::new(cached.library))));
    let part = source.join("001.part");
    fs::write(&part, &bytes[..PART_SIZE]).unwrap();
    let record = Record::new(
        1,
        hash,
        "local.bin",
        size,
        &[ByteRange {
            start: PART_SIZE as u64,
            end: size - 1,
        }],
    )
    .unwrap();
    let path = source.join("001.part.met");
    fs::write(&path, encode_part(&record).unwrap()).unwrap();
    LegacyWorkspace::stage(&data.join("imule"), &[path]).unwrap();
    let staged = data.join("imule/001.part.met");
    let before = fs::read(&staged).unwrap();
    let (handle, _, join) = start_for_storage(&data, DownloadStorage::Imule)
        .await
        .unwrap();
    let (mut client, mut server) = tokio::io::duplex(1024);
    let mut local = identity();
    local.source_exchange = true;
    let handler =
        tokio::spawn(
            async move { handle_transfer_io(&mut server, Some("peer"), uploads, local).await },
        );
    let available = peer::select_file(&mut client, &local, hash, size)
        .await
        .unwrap();
    assert!(handle.peer_hashset(1, hash, size, None).await.unwrap());
    let parts = peer::request_hashset(&mut client, hash, size)
        .await
        .unwrap();
    assert_eq!(parts, expected.as_ref());
    let mut bad = parts.clone();
    bad[1][0] ^= 1;
    assert!(handle.peer_hashset(1, hash, size, Some(bad)).await.is_err());
    assert_eq!(fs::read(&staged).unwrap(), before);
    assert!(
        handle
            .peer_hashset(1, hash, size + 1, Some(parts.clone()))
            .await
            .is_err()
    );
    handle
        .peer_hashset(1, hash, size, Some(parts.clone()))
        .await
        .unwrap();
    assert!(
        handle
            .peer_hashset(1, hash, size, Some(parts.clone()))
            .await
            .is_err()
    );
    assert_eq!(
        decode_part(&fs::read(&staged).unwrap())
            .unwrap()
            .part_hashes,
        parts
    );
    assert_eq!(handle.list().await.unwrap()[0].inflight_ranges, 0);
    handle.shutdown().await.unwrap();
    join.await.unwrap().unwrap();

    let (handle, _, join) = start_for_storage(&data, DownloadStorage::Imule)
        .await
        .unwrap();
    assert!(!handle.peer_hashset(1, hash, size, None).await.unwrap());
    assert!(available.source_exchange);
    assert!(
        peer::await_upload(&mut client, hash, available.source_exchange)
            .await
            .unwrap()
            .is_empty()
    );
    let block = handle
        .reserve_blocks_for_peer(1, "server".into(), 1, 65536)
        .await
        .unwrap()[0];
    assert_eq!(block.start, PART_SIZE as u64);
    assert!(available.covers(block));
    let packet = request_block(&mut client, hash, block).await.unwrap();
    let done = handle
        .ingest_inbound_packet(1, "server".into(), packet)
        .await
        .unwrap();
    assert_eq!(done.state, PartState::Completed);
    peer::cancel(&mut client).await.unwrap();
    handler.await.unwrap().unwrap();
    handle.shutdown().await.unwrap();
    join.await.unwrap().unwrap();
    let index = KnownMet::decode(&fs::read(data.join("imule/known.met")).unwrap()).unwrap();
    assert_eq!(index.records[0].part_hashes, parts);
    assert_eq!(fs::read(data.join("incoming/local.bin")).unwrap(), bytes);
    assert_eq!(fs::read(part).unwrap(), bytes[..PART_SIZE]);
    fs::remove_dir_all(root).unwrap();
}
