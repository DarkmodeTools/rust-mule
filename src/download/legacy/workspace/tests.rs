use super::*;
use crate::download::{ByteRange, LoadedMetSource, legacy::recover_part};
use crate::kad::md4;

struct Fixture {
    root: PathBuf,
    source: PathBuf,
    dest: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("imule-stage-{:x}", nonce().unwrap()));
        let source = root.join("source");
        let dest = root.join("copy");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&source).unwrap();
        let fixture = Self { root, source, dest };
        let record = Record::new(42, md4::digest(b"abcdefgh"), "safe.bin", 8, &[]).unwrap();
        fs::write(fixture.src("met"), encode_part(&record).unwrap()).unwrap();
        fs::write(fixture.source.join("001.part"), b"abcdefgh").unwrap();
        fixture
    }
    fn src(&self, ext: &str) -> PathBuf {
        self.source.join(format!("001.part.{ext}"))
    }
    fn dst(&self, ext: &str) -> PathBuf {
        self.dest.join(format!("001.part.{ext}"))
    }
    fn payload(&self) -> PathBuf {
        self.dest.join("001.part")
    }
    fn stage(&self) -> io::Result<LegacyWorkspace> {
        LegacyWorkspace::stage(&self.dest, &[self.src("met")])
    }
    fn snapshot(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        fs::read_dir(&self.source)
            .unwrap()
            .map(|entry| {
                let path = entry.unwrap().path();
                let bytes = fs::read(&path).unwrap();
                (path, bytes)
            })
            .collect()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn stage_trims_only_the_copy_preserves_seeds_and_rechecks_corruption() {
    let f = Fixture::new();
    fs::write(f.source.join("001.part"), b"abcdefgh-EXCESS").unwrap();
    fs::write(f.src("met.seeds"), [7; 387]).unwrap();
    fs::write(f.src("met.backup"), b"interrupted").unwrap();
    fs::write(f.src("met.bak"), [0xe0]).unwrap();
    let old = f.snapshot();
    let mut ws = f.stage().unwrap();
    assert_eq!(fs::read(f.payload()).unwrap(), b"abcdefgh");
    assert_eq!(fs::read(f.dst("met.seeds")).unwrap(), [7; 387]);
    assert!(!f.dst("met.backup").exists());
    let first = fs::read(f.dst("met")).unwrap();
    assert_eq!(fs::read(f.dst("met.bak")).unwrap(), first);
    assert!(recover_part(&f.dst("met")).unwrap().complete_and_verified());
    fs::write(f.payload(), b"abcdXfgh").unwrap();
    let r = ws.repair("001").unwrap();
    assert_eq!(r.verification.corrupt_parts, [0]);
    assert_eq!(r.record.missing_ranges(), [ByteRange { start: 0, end: 7 }]);
    assert_eq!(fs::read(f.dst("met.bak")).unwrap(), first);
    assert_eq!(
        decode_part(&fs::read(f.dst("met")).unwrap()).unwrap(),
        r.record
    );
    ws.repair("001").unwrap();
    assert_eq!(
        fs::read(f.dst("met.bak")).unwrap(),
        first,
        "no-op must retain rollback copy"
    );
    assert_eq!(old, f.snapshot());
}

#[test]
fn stage_several_slots_including_backup_only_and_missing_payload() {
    let f = Fixture::new();
    fs::write(f.source.join("001.part"), b"abc").unwrap();
    let backup = f.source.join("1002.part.met.bak");
    fs::copy(f.src("met"), &backup).unwrap();
    let old = f.snapshot();
    let ws = LegacyWorkspace::stage(&f.dest, &[backup, f.src("met")]).unwrap();
    assert_eq!(ws.slots().collect::<Vec<_>>(), ["001", "1002"]);
    let first = decode_part(&fs::read(f.dst("met")).unwrap()).unwrap();
    assert_eq!(first.missing_ranges(), [ByteRange { start: 3, end: 7 }]);
    let second = recover_part(&f.dest.join("1002.part.met")).unwrap();
    assert_eq!(second.available_bytes(), 0);
    assert_eq!(second.payload_len, Some(0));
    assert_eq!(old, f.snapshot());
}

#[test]
fn failed_save_after_rotation_keeps_primary_and_retry_is_safe() {
    let f = Fixture::new();
    let mut ws = f.stage().unwrap();
    let original = fs::read(f.dst("met")).unwrap();
    fs::write(f.payload(), b"abcdef").unwrap();
    ws.repair("001").unwrap();
    let current = fs::read(f.dst("met")).unwrap();
    assert_ne!(current, original);
    assert_eq!(fs::read(f.dst("met.bak")).unwrap(), original);
    fs::write(f.payload(), b"abc").unwrap();
    let err = ws
        .repair_with("001", || {
            assert_eq!(fs::read(f.dst("met"))?, current);
            assert_eq!(fs::read(f.dst("met.bak"))?, current);
            Err(io::Error::other("simulated interruption"))
        })
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Other);
    drop(ws);
    assert_eq!(fs::read(f.dst("met")).unwrap(), current);
    assert!(
        !fs::read_dir(&f.dest).unwrap().any(|e| e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".tmp"))
    );
    let orphan = f.dest.join(".rust-mule-old.tmp");
    fs::write(&orphan, b"stale").unwrap();
    let r = LegacyWorkspace::open(&f.dest)
        .unwrap()
        .repair("001")
        .unwrap();
    assert_eq!(r.record.missing_ranges(), [ByteRange { start: 3, end: 7 }]);
    assert_eq!(fs::read(f.dst("met.bak")).unwrap(), current);
    assert_eq!(fs::read(orphan).unwrap(), b"stale");
}

#[test]
fn repair_never_rotates_a_broken_primary_over_a_good_backup() {
    let f = Fixture::new();
    let mut ws = f.stage().unwrap();
    let good = fs::read(f.dst("met.bak")).unwrap();
    fs::write(f.dst("met"), [0xe0, 1]).unwrap();
    fs::write(f.payload(), b"abcde").unwrap();
    let repaired = ws.repair("001").unwrap();
    assert_eq!(repaired.source, LoadedMetSource::Backup);
    assert_eq!(repaired.available_bytes(), 5);
    assert_eq!(fs::read(f.dst("met.bak")).unwrap(), good);
    fs::remove_file(f.dst("met.bak")).unwrap();
    ws.repair("001").unwrap();
    assert_eq!(
        fs::read(f.dst("met.bak")).unwrap(),
        fs::read(f.dst("met")).unwrap()
    );
    fs::remove_file(f.dst("met")).unwrap();
    assert_eq!(ws.repair("001").unwrap().source, LoadedMetSource::Backup);
    assert!(f.dst("met").is_file());
    fs::write(f.dst("met"), [0xe0]).unwrap();
    fs::write(f.dst("met.bak"), [0xe2]).unwrap();
    assert!(ws.repair("001").is_err());
    assert_eq!(fs::read(f.dst("met")).unwrap(), [0xe0]);
    assert_eq!(fs::read(f.dst("met.bak")).unwrap(), [0xe2]);
}

#[test]
fn exclusive_lock_covers_all_slots_and_releases_on_drop() {
    let f = Fixture::new();
    let ws = f.stage().unwrap();
    assert!(LegacyWorkspace::open(&f.dest).is_err());
    assert!(SingleInstanceLock::acquire(f.dest.join(LOCK)).is_err());
    drop(ws);
    let native = SingleInstanceLock::acquire(f.dest.join(LOCK)).unwrap();
    assert!(LegacyWorkspace::open(&f.dest).is_err());
    drop(native);
    assert!(LegacyWorkspace::open(&f.dest).is_ok());
}

#[tokio::test]
async fn native_queue_rejects_staged_directories_even_after_unlock() {
    let f = Fixture::new();
    drop(f.stage().unwrap());
    let mut cfg = crate::download::DownloadServiceConfig::from_data_dir(&f.root);
    cfg.download_dir = f.dest.clone();
    assert!(crate::download::start_service(cfg).await.is_err());
    assert!(!f.root.join("incoming").exists());
    let cfg = crate::download::DownloadServiceConfig::from_data_dir(&f.dest);
    assert!(crate::download::start_service(cfg).await.is_err());
    assert!(!f.dest.join("download").exists());
}

#[test]
fn refuse_unmarked_nested_existing_or_duplicate_destinations() {
    let f = Fixture::new();
    let before = f.snapshot();
    assert!(LegacyWorkspace::open(&f.source).is_err());
    for target in [&f.source, &f.source.join("nested"), &f.root] {
        assert!(LegacyWorkspace::stage(target, &[f.src("met")]).is_err());
    }
    assert!(LegacyWorkspace::stage(&f.dest, &[f.src("met"), f.src("met.bak")]).is_err());
    assert!(!f.dest.exists());
    let mut ws = f.stage().unwrap();
    assert!(ws.repair("../001").is_err());
    assert!(f.stage().is_err());
    assert_eq!(before, f.snapshot());
}

#[test]
fn unfinished_staging_and_unsafe_names_cannot_be_reopened() {
    let f = Fixture::new();
    let unsafe_record = Record::new(1, [4; 16], "../escape", 4, &[]).unwrap();
    fs::write(f.src("met"), encode_part(&unsafe_record).unwrap()).unwrap();
    let before = f.snapshot();
    assert!(f.stage().is_err());
    assert!(LegacyWorkspace::open(&f.dest).is_err());
    assert!(check_native_directory(&f.dest).is_err());
    assert!(!f.root.join("escape").exists());
    assert_eq!(before, f.snapshot());
}

#[test]
fn refuse_slot_reuse_foreign_backup_and_changed_manifest_before_any_writes() {
    let f = Fixture::new();
    let mut ws = f.stage().unwrap();
    let old = fs::read(f.dst("met")).unwrap();
    let other = Record::new(1, [99; 16], "other", 8, &[]).unwrap();
    fs::write(f.dst("met"), encode_part(&other).unwrap()).unwrap();
    fs::write(f.payload(), b"abcdefghEXTRA").unwrap();
    assert!(ws.repair("001").is_err());
    assert_eq!(fs::read(f.dst("met.bak")).unwrap(), old);
    fs::write(f.dst("met"), &old).unwrap();
    fs::write(f.dst("met.bak"), b"{}").unwrap();
    assert!(ws.repair("001").is_err());
    assert_eq!(fs::read(f.dst("met.bak")).unwrap(), b"{}");
    fs::write(f.dst("met.bak"), &old).unwrap();
    fs::write(f.dest.join(MARKER), b"{}").unwrap();
    assert!(ws.repair("001").is_err());
    assert_eq!(fs::read(f.payload()).unwrap(), b"abcdefghEXTRA");
}

#[cfg(unix)]
#[test]
fn refuse_symlinks_and_never_write_through_hard_links() {
    use std::os::unix::fs::symlink;
    let f = Fixture::new();
    let mut ws = f.stage().unwrap();
    fs::remove_file(f.payload()).unwrap();
    symlink(f.source.join("001.part"), f.payload()).unwrap();
    assert!(ws.repair("001").is_err());
    fs::remove_file(f.payload()).unwrap();
    fs::write(f.source.join("001.part"), b"abcdefghEXCESS").unwrap();
    fs::hard_link(f.source.join("001.part"), f.payload()).unwrap();
    let old = f.snapshot();
    assert!(ws.repair("001").unwrap().complete_and_verified());
    assert_eq!(fs::read(f.payload()).unwrap(), b"abcdefgh");
    assert_eq!(old, f.snapshot());
    fs::remove_file(f.dst("met.bak")).unwrap();
    symlink(f.src("met"), f.dst("met.bak")).unwrap();
    assert!(ws.repair("001").is_err());
    assert_eq!(old, f.snapshot());
}

#[test]
fn interrupted_hashset_recovery_keeps_the_only_hashset_on_disk() {
    let f = Fixture::new();
    let part = crate::download::hash::PART_SIZE as u64;
    let hashes = vec![[7; 16], md4::digest(&[])];
    let id = md4::digest(hashes.as_flattened());
    let mut record = Record::new(
        1,
        id,
        "file",
        part,
        &[ByteRange {
            start: 0,
            end: part - 1,
        }],
    )
    .unwrap();
    fs::write(f.src("met"), encode_part(&record).unwrap()).unwrap();
    let mut ws = f.stage().unwrap();
    record.part_hashes = hashes;
    let only_hashset = encode_part(&record).unwrap();
    fs::write(f.dst("met.bak"), &only_hashset).unwrap();
    assert!(
        ws.repair_with("001", || Err(io::Error::other("interrupted")))
            .is_err()
    );
    assert_eq!(fs::read(f.dst("met.bak")).unwrap(), only_hashset);
    assert_eq!(
        ws.repair("001").unwrap().other_copy,
        OtherCopy::SuppliedHashset
    );
    assert_eq!(
        decode_part(&fs::read(f.dst("met")).unwrap())
            .unwrap()
            .part_hashes,
        record.part_hashes
    );
}

#[test]
fn final_verification_rejects_a_changed_source_or_existing_destination() {
    let f = Fixture::new();
    let ws = f.stage().unwrap();
    let target = f.root.join("output.bin");
    fs::write(f.payload(), b"abcdefgx").unwrap();
    assert!(ws.publish_download("001", &target, false).is_err());
    assert!(!target.exists());
    fs::write(f.payload(), b"abcdefgh").unwrap();
    fs::write(&target, b"existing").unwrap();
    assert!(ws.publish_download("001", &target, true).is_err());
    assert!(ws.publish_download("001", &target, false).is_err());
    assert_eq!(fs::read(&target).unwrap(), b"existing");
    assert!(!f.dest.join("known.met").exists());
}

#[test]
fn closing_a_bad_multipart_range_preserves_other_gaps_and_known_hashes() {
    use crate::download::hash::PART_SIZE;
    let f = Fixture::new();
    let part = PART_SIZE as u64;
    let hashes = vec![md4::digest(&vec![0; PART_SIZE]), md4::digest(b"x")];
    let gaps = [ByteRange {
        start: part - 1,
        end: part,
    }];
    let mut record = Record::new(
        1,
        md4::digest(hashes.as_flattened()),
        "multi.bin",
        part + 1,
        &gaps,
    )
    .unwrap();
    record.part_hashes = hashes.clone();
    fs::write(f.src("met"), encode_part(&record).unwrap()).unwrap();
    fs::File::create(f.source.join("001.part"))
        .unwrap()
        .set_len(part - 1)
        .unwrap();
    let ws = f.stage().unwrap();
    let first = ByteRange {
        start: part - 1,
        end: part - 1,
    };
    let reopened = ws.receive("001", &gaps, first, b"!").unwrap();
    assert_eq!(
        reopened,
        [ByteRange {
            start: 0,
            end: part
        }]
    );
    let tail = ws
        .receive(
            "001",
            &reopened,
            ByteRange {
                start: 0,
                end: part - 1,
            },
            &vec![0; PART_SIZE],
        )
        .unwrap();
    assert_eq!(
        tail,
        [ByteRange {
            start: part,
            end: part
        }]
    );
    assert!(ws.receive("001", &tail, tail[0], b"x").unwrap().is_empty());
    ws.publish_download("001", &f.root.join("multi.bin"), false)
        .unwrap();
    assert_eq!(ws.known().unwrap().records[0].part_hashes, hashes);
}

#[test]
fn newly_learned_hashes_reopen_a_previously_unchecked_part() {
    let f = Fixture::new();
    let first = crate::download::hash::PART_SIZE as u64;
    let parts = vec![[7; 16], md4::digest(b"x")];
    let hash = md4::digest(parts.as_flattened());
    let original = Record::new(
        1,
        hash,
        "damaged",
        first + 1,
        &[ByteRange {
            start: first,
            end: first,
        }],
    )
    .unwrap();
    fs::write(f.src("met"), encode_part(&original).unwrap()).unwrap();
    fs::File::create(f.source.join("001.part"))
        .unwrap()
        .set_len(first)
        .unwrap();
    let ws = f.stage().unwrap();
    let before = fs::read(f.dst("met")).unwrap();
    let gaps = ws.install_hashset("001", parts.clone()).unwrap();
    assert_eq!(
        gaps,
        [ByteRange {
            start: 0,
            end: first
        }]
    );
    assert_eq!(fs::read(f.dst("met.bak")).unwrap(), before);
    let saved = decode_part(&fs::read(f.dst("met")).unwrap()).unwrap();
    assert_eq!(saved.part_hashes, parts);
    assert_eq!(saved.missing_ranges(), gaps);
    assert!(ws.install_hashset("001", parts).is_err());
}
