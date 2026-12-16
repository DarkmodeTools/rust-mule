use super::*;
use crate::download::legacy::{KnownMet, LegacyWorkspace, Record, decode_part, encode_part};
use std::fs;

fn stage(slots: &[&str]) -> PathBuf {
    let root = temp_dir("imule");
    let source = root.join("source");
    fs::create_dir_all(&source).unwrap();
    let record = Record::new(
        1,
        hex_hash(HELLO_HASH),
        "sample.bin",
        5,
        &[ByteRange { start: 2, end: 4 }],
    )
    .unwrap();
    let mut inputs = Vec::new();
    for slot in slots {
        let met = source.join(format!("{slot}.part.met"));
        fs::write(&met, encode_part(&record).unwrap()).unwrap();
        fs::write(source.join(format!("{slot}.part")), b"he").unwrap();
        inputs.push(met);
    }
    LegacyWorkspace::stage(&root.join("imule"), &inputs).unwrap();
    root
}

fn primary(root: &Path) -> Record {
    decode_part(&fs::read(root.join("imule/001.part.met")).unwrap()).unwrap()
}

async fn start(root: &Path) -> RunningService {
    start_for_storage(root, DownloadStorage::Imule)
        .await
        .unwrap()
}

async fn stop(handle: DownloadServiceHandle, task: tokio::task::JoinHandle<Result<()>>) {
    handle.shutdown().await.unwrap();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn absent_unmarked_aliased_and_foreign_stores_fail_closed() {
    let root = temp_dir("absent");
    assert!(
        start_for_storage(&root, DownloadStorage::Imule)
            .await
            .is_err()
    );
    assert!(!root.exists());
    fs::create_dir_all(root.join("imule")).unwrap();
    assert!(
        start_for_storage(&root, DownloadStorage::Imule)
            .await
            .is_err()
    );
    assert!(!root.join("imule/rust-mule.lock").exists());
    fs::remove_dir_all(root).unwrap();
    let root = stage(&["1", "001"]);
    assert!(
        start_for_storage(&root, DownloadStorage::Imule)
            .await
            .is_err()
    );
    fs::remove_dir_all(root).unwrap();
    let root = stage(&["001"]);
    let known = root.join("imule/known.met");
    fs::write(&known, b"[]").unwrap();
    assert!(
        start_for_storage(&root, DownloadStorage::Imule)
            .await
            .is_err()
    );
    assert_eq!(fs::read(known).unwrap(), b"[]");
    assert!(!root.join("download").exists());
    fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn staged_resume_persists_only_received_bytes_and_keeps_the_workspace_locked() {
    let root = stage(&["001"]);
    fs::write(root.join("known.met"), b"native sentinel").unwrap();
    let (h, status, task) = start(&root).await;
    assert_eq!(status.borrow().recovered_on_start, 1);
    assert!(
        start_for_storage(&root, DownloadStorage::Imule)
            .await
            .is_err()
    );
    assert!(h.create_download(hello_download()).await.is_err());
    assert!(h.cancel(1).await.is_err());
    assert!(h.delete(1).await.is_err());
    let blocks = h
        .reserve_blocks_for_peer(1, "p".into(), 2, 2)
        .await
        .unwrap();
    assert_eq!(
        blocks,
        [
            BlockRange { start: 2, end: 3 },
            BlockRange { start: 4, end: 4 }
        ]
    );
    assert!(
        h.mark_block_received_by_peer(1, "p".into(), blocks[0])
            .await
            .is_err()
    );
    assert_eq!(
        primary(&root).missing_ranges(),
        [ByteRange { start: 2, end: 4 }]
    );
    h.ingest_inbound_packet(1, "p".into(), part_packet(2, b"ll"))
        .await
        .unwrap();
    assert_eq!(
        primary(&root).missing_ranges(),
        [ByteRange { start: 4, end: 4 }]
    );
    let old = decode_part(&fs::read(root.join("imule/001.part.met.bak")).unwrap()).unwrap();
    assert_eq!(old.missing_ranges(), [ByteRange { start: 2, end: 4 }]);
    h.pause(1).await.unwrap();
    assert!(primary(&root).paused().unwrap());
    stop(h, task).await;

    let (h, _, task) = start(&root).await;
    let item = &h.list().await.unwrap()[0];
    assert_eq!(
        (item.state, item.downloaded_bytes, item.inflight_ranges),
        (PartState::Paused, 4, 0)
    );
    h.resume(1).await.unwrap();
    assert!(!primary(&root).paused().unwrap());
    assert_eq!(
        h.reserve_blocks_for_peer(1, "q".into(), 1, 5)
            .await
            .unwrap(),
        [blocks[1]]
    );
    fs::write(root.join("incoming/sample.bin"), b"other").unwrap();
    let done = h
        .ingest_inbound_packet(1, "q".into(), part_packet(4, b"o"))
        .await
        .unwrap();
    assert_eq!(done.state, PartState::Completed);
    assert!(h.list().await.unwrap().is_empty());
    assert!(LegacyWorkspace::open(&root.join("imule")).is_err());
    stop(h, task).await;

    let name = "sample.bin.001.completed";
    assert_eq!(
        fs::read(root.join("incoming/sample.bin")).unwrap(),
        b"other"
    );
    assert_eq!(
        fs::read(root.join("incoming").join(name)).unwrap(),
        b"hello"
    );
    assert_eq!(fs::read(root.join("imule/001.part")).unwrap(), b"hello");
    assert_eq!(fs::read(root.join("source/001.part")).unwrap(), b"he");
    assert!(primary(&root).missing_ranges().is_empty());
    assert_eq!(
        fs::read(root.join("known.met")).unwrap(),
        b"native sentinel"
    );
    assert!(!root.join("download").exists());
    let index = root.join("imule/known.met");
    let known = KnownMet::decode(&fs::read(&index).unwrap()).unwrap();
    assert_eq!(known.records.len(), 1);
    assert_eq!(known.records[0].file_name(), name);
    assert_eq!(known.records[0].file_hash, hex_hash(HELLO_HASH));

    // Simulate a crash between publication and the known.met rename.
    fs::remove_file(&index).unwrap();
    let (h, _, task) = start(&root).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while !h.list().await.unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    stop(h, task).await;
    assert_eq!(KnownMet::decode(&fs::read(&index).unwrap()).unwrap(), known);
    assert_eq!(fs::read_dir(root.join("incoming")).unwrap().count(), 2);
    let (h, status, task) = start(&root).await;
    assert_eq!(status.borrow().recovered_on_start, 0);
    stop(h, task).await;
    fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn mismatched_part_reopens_the_whole_range_before_publication() {
    let root = stage(&["001"]);
    let (h, _, task) = start(&root).await;
    h.reserve_blocks_for_peer(1, "p".into(), 1, 5)
        .await
        .unwrap();
    assert!(
        h.ingest_inbound_packet(1, "p".into(), part_packet(2, b"lp!"))
            .await
            .is_err()
    );
    assert_eq!(h.list().await.unwrap()[0].downloaded_bytes, 0);
    assert_eq!(
        primary(&root).missing_ranges(),
        [ByteRange { start: 0, end: 4 }]
    );
    assert!(!root.join("imule/known.met").exists());
    assert_eq!(fs::read_dir(root.join("incoming")).unwrap().count(), 0);
    stop(h, task).await;
    let (h, _, task) = start(&root).await;
    assert_eq!(
        h.reserve_blocks_for_peer(1, "p".into(), 1, 5)
            .await
            .unwrap(),
        [BlockRange { start: 0, end: 4 }]
    );
    h.ingest_inbound_packet(1, "p".into(), part_packet(0, b"hello"))
        .await
        .unwrap();
    stop(h, task).await;
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn linked_paths_cannot_redirect_writes_to_the_source() {
    let root = stage(&["001"]);
    let incoming = root.join("incoming");
    std::os::unix::fs::symlink(root.join("source"), &incoming).unwrap();
    assert!(
        start_for_storage(&root, DownloadStorage::Imule)
            .await
            .is_err()
    );
    fs::remove_file(incoming).unwrap();
    let (h, _, task) = start(&root).await;
    h.reserve_blocks_for_peer(1, "p".into(), 1, 5)
        .await
        .unwrap();
    let payload = root.join("imule/001.part");
    let source = root.join("source/001.part");
    fs::remove_file(&payload).unwrap();
    fs::hard_link(&source, &payload).unwrap();
    assert!(
        h.ingest_inbound_packet(1, "p".into(), part_packet(2, b"llo"))
            .await
            .is_err()
    );
    assert_eq!(fs::read(&source).unwrap(), b"he");
    assert_eq!(
        primary(&root).missing_ranges(),
        [ByteRange { start: 2, end: 4 }]
    );
    fs::remove_file(&payload).unwrap();
    fs::copy(&source, &payload).unwrap();
    h.ingest_inbound_packet(1, "p".into(), part_packet(2, b"llo"))
        .await
        .unwrap();
    stop(h, task).await;
    fs::remove_dir_all(root).unwrap();
}
