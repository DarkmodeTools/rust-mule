use super::*;
use crate::download::legacy::encode_part;
use std::io::Write;
use std::path::PathBuf;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let mut nonce = [0; 8];
        getrandom::getrandom(&mut nonce).unwrap();
        let path =
            std::env::temp_dir().join(format!("imule-recovery-{:x}", u64::from_le_bytes(nonce)));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn primary(&self) -> PathBuf {
        self.0.join("001.part.met")
    }
    fn backup(&self) -> PathBuf {
        self.0.join("001.part.met.bak")
    }
    fn payload(&self) -> PathBuf {
        self.0.join("001.part")
    }
    fn install(&self, record: &Record) {
        fs::write(self.primary(), encode_part(record).unwrap()).unwrap();
        File::create(self.payload())
            .unwrap()
            .set_len(record.file_size())
            .unwrap();
    }
    fn corrupt(&self, offset: u64) {
        let mut f = File::options().write(true).open(self.payload()).unwrap();
        f.seek(SeekFrom::Start(offset)).unwrap();
        f.write_all(&[0xff]).unwrap();
    }
    fn recover(&self) -> RecoveredPart {
        recover_part(&self.primary()).unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn range(start: u64, end: u64) -> ByteRange {
    ByteRange { start, end }
}

// OpenSSL MD4 vectors for zero bytes. Exact multiples include the empty digest.
fn zeros(size: u64, gaps: &[ByteRange]) -> Record {
    let digest = |hex| crate::kad::KadId::from_hex(hex).unwrap().0;
    let mut hashes = vec![digest("d7def262a127cd79096a108e7a9fc138"); (size / PART) as usize];
    let last = match size % PART {
        0 => digest("31d6cfe0d16ae931b73c59d7e0c089c0"),
        1 => digest("47c61a0fa8738ba77308a8a600f88e4b"),
        3 => digest("eeb121f19b8a3677ef8e05e83bed43f3"),
        n if n == PART - 1 => digest("ac44b93fc9aff773ab0005c911f8396f"),
        _ => panic!("missing independent vector"),
    };
    let id = if hashes.is_empty() {
        last
    } else {
        hashes.push(last);
        md4::digest(hashes.as_flattened())
    };
    let mut record = Record::new(42, id, "file.bin", size, gaps).unwrap();
    record.part_hashes = hashes;
    record
}

#[test]
fn primary_owns_gaps_even_when_backup_is_newer_or_unrelated() {
    let f = Fixture::new();
    let primary = zeros(3, &[range(1, 1)]);
    f.install(&primary);
    let mut backup = zeros(3, &[]);
    backup.modified = 99;
    fs::write(f.backup(), encode_part(&backup).unwrap()).unwrap();
    let result = recover_part(&f.backup()).unwrap();
    assert_eq!(result.source, LoadedMetSource::Primary);
    assert_eq!(result.other_copy, OtherCopy::SameFile);
    assert_eq!(result.record, primary);
    assert_eq!(result.verification.verified_bytes, 0);
    assert_eq!(result.available_bytes(), 2);
    backup.file_hash = [9; 16];
    fs::write(f.backup(), encode_part(&backup).unwrap()).unwrap();
    assert_eq!(f.recover().other_copy, OtherCopy::DifferentFile);
    fs::write(f.backup(), [0xe0]).unwrap();
    assert!(matches!(f.recover().other_copy, OtherCopy::Invalid(_)));
}

#[test]
fn a_valid_backup_survives_a_torn_or_missing_primary_without_writes() {
    let f = Fixture::new();
    let good = encode_part(&zeros(3, &[])).unwrap();
    fs::write(f.backup(), &good).unwrap();
    fs::write(f.payload(), [0; 3]).unwrap();
    fs::write(f.0.join("001.part.met.seeds"), [81; 387]).unwrap();
    fs::write(f.0.join("001.part.met.backup"), [88; 8]).unwrap();
    let result = f.recover();
    assert_eq!(result.source, LoadedMetSource::Backup);
    assert_eq!(result.other_copy, OtherCopy::Missing);
    assert!(result.complete_and_verified());
    assert!(!f.primary().exists());
    for torn in [&good[..0], &good[..25], &good[..good.len() - 1]] {
        fs::write(f.primary(), torn).unwrap();
        let result = f.recover();
        assert_eq!(result.source, LoadedMetSource::Backup);
        assert!(matches!(result.other_copy, OtherCopy::Invalid(_)));
        assert_eq!(fs::read(f.primary()).unwrap(), torn);
    }
    assert_eq!(fs::read(f.backup()).unwrap(), good);
    assert_eq!(fs::read(f.payload()).unwrap(), [0; 3]);
    assert_eq!(fs::read(f.0.join("001.part.met.seeds")).unwrap(), [81; 387]);
    assert_eq!(fs::read(f.0.join("001.part.met.backup")).unwrap(), [88; 8]);
    fs::write(f.backup(), [0xe0]).unwrap();
    assert!(recover_part(&f.primary()).is_err());
}

#[test]
fn stale_backup_cannot_claim_a_json_split_or_hybrid_slot() {
    let f = Fixture::new();
    fs::write(f.backup(), encode_part(&zeros(3, &[])).unwrap()).unwrap();
    let mut hybrid = vec![0xe0; 28];
    hybrid[24..].copy_from_slice(&[0, 0, 2, 1]);
    for bytes in [b"  {}".as_slice(), &[0xe1], &hybrid] {
        fs::write(f.primary(), bytes).unwrap();
        assert!(recover_part(&f.backup()).is_err());
    }
    assert!(recover_part(&f.0.join("not-numbered.part.met")).is_err());
}

#[test]
fn short_missing_and_preallocated_payloads_preserve_gap_semantics() {
    let f = Fixture::new();
    let original = Record::new(
        0,
        [2; 16],
        "../ignored",
        100,
        &[range(5, 9), range(49, 60), range(80, 95)],
    )
    .unwrap();
    f.install(&original);
    assert_eq!(f.recover().record, original);
    File::options()
        .write(true)
        .open(f.payload())
        .unwrap()
        .set_len(50)
        .unwrap();
    let short = f.recover();
    assert_eq!(short.record.missing_ranges(), [range(5, 9), range(49, 99)]);
    assert_eq!(short.available_bytes(), 44);
    assert_eq!(short.verification.verified_bytes, 0);
    assert_eq!(fs::metadata(f.payload()).unwrap().len(), 50);
    fs::remove_file(f.payload()).unwrap();
    let missing = f.recover();
    assert_eq!(missing.payload_len, None);
    assert_eq!(missing.record.missing_ranges(), [range(0, 99)]);
    assert_eq!(missing.available_bytes(), 0);
    assert!(!f.payload().exists());
    assert_eq!(
        fs::read(f.primary()).unwrap(),
        encode_part(&original).unwrap()
    );
}

#[test]
fn excess_is_reported_and_never_hashed_or_truncated() {
    let f = Fixture::new();
    f.install(&zeros(3, &[]));
    fs::write(f.payload(), [0, 0, 0, 45, 46]).unwrap();
    let r = f.recover();
    assert_eq!(r.excess_bytes(), 2);
    assert_eq!(r.verification.verified_bytes, 3);
    assert!(!r.complete_and_verified());
    assert_eq!(fs::read(f.payload()).unwrap(), [0, 0, 0, 45, 46]);
    f.corrupt(0);
    assert_eq!(f.recover().record.missing_ranges(), [range(0, 2)]);
}

#[test]
fn exact_multiples_and_short_final_parts_verify_without_phantom_parts() {
    let f = Fixture::new();
    for size in [PART - 1, PART, PART + 1, 2 * PART] {
        f.install(&zeros(size, &[]));
        let r = f.recover();
        assert!(r.complete_and_verified(), "{size}");
        assert_eq!(r.verification.verified_bytes, size);
        assert_eq!(r.excess_bytes(), 0);
    }
}

#[test]
fn reopen_only_a_corrupt_middle_part_and_preserve_the_last_partial_part() {
    let f = Fixture::new();
    let record = zeros(2 * PART + 3, &[]);
    f.install(&record);
    f.corrupt(PART + 17);
    let r = f.recover();
    assert_eq!(r.verification.corrupt_parts, [1]);
    assert_eq!(r.verification.verified_bytes, PART + 3);
    assert_eq!(r.record.missing_ranges(), [range(PART, 2 * PART - 1)]);
    assert_eq!(
        decode_part(&encode_part(&r.record).unwrap()).unwrap(),
        r.record
    );
    assert_eq!(
        fs::read(f.primary()).unwrap(),
        encode_part(&record).unwrap()
    );
}

#[test]
fn matching_backup_supplies_hashes_but_never_overrides_gaps() {
    let f = Fixture::new();
    let mut primary = zeros(PART + 3, &[range(0, PART - 2)]);
    primary.part_hashes.clear();
    f.install(&primary);
    f.corrupt(1);
    f.corrupt(PART + 1);
    let result = f.recover();
    assert_eq!(result.verification.unchecked_parts, [1]);
    assert_eq!(result.verification.verified_bytes, 0);
    let mut backup = zeros(PART + 3, &[]);
    backup.part_hashes[0][0] ^= 1;
    backup.file_hash = md4::digest(backup.part_hashes.as_flattened());
    fs::write(f.backup(), encode_part(&backup).unwrap()).unwrap();
    let different = f.recover();
    assert_eq!(different.other_copy, OtherCopy::DifferentFile);
    assert_eq!(different.verification.unchecked_parts, [1]);
    fs::write(f.backup(), encode_part(&zeros(PART + 3, &[])).unwrap()).unwrap();
    let r = f.recover();
    assert_eq!(r.other_copy, OtherCopy::SuppliedHashset);
    assert_eq!(r.verification.corrupt_parts, [1]);
    assert_eq!(
        r.record.missing_ranges(),
        [range(0, PART - 2), range(PART, PART + 2)]
    );
    assert_eq!(r.available_bytes(), 1);
}

#[test]
fn whole_file_check_without_hashset_can_only_reopen_the_entire_file() {
    let f = Fixture::new();
    let mut record = zeros(PART, &[]);
    record.part_hashes.clear();
    f.install(&record);
    assert!(f.recover().complete_and_verified());
    f.corrupt(PART - 1);
    let bad = f.recover();
    assert!(bad.verification.whole_file_mismatch);
    assert_eq!(bad.record.missing_ranges(), [range(0, PART - 1)]);
    assert!(!bad.complete_and_verified());
}

#[test]
fn short_read_is_an_io_error_not_evidence_of_corruption() {
    let mut data = io::Cursor::new([0; 2]);
    let err = verify(
        &mut data,
        &zeros(3, &[]),
        &mut Vec::new(),
        &mut Verification::default(),
        None,
    )
    .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::UnexpectedEof);
}

#[cfg(unix)]
#[test]
fn refuse_symlinked_payload_or_metadata() {
    use std::os::unix::fs::symlink;
    let f = Fixture::new();
    f.install(&zeros(3, &[]));
    symlink(f.primary(), f.backup()).unwrap();
    assert!(recover_part(&f.primary()).is_err());
    fs::remove_file(f.backup()).unwrap();
    fs::remove_file(f.payload()).unwrap();
    symlink(f.primary(), f.payload()).unwrap();
    assert!(recover_part(&f.primary()).is_err());
}

#[test]
fn damaged_primary_hashset_falls_back_before_checking_payload() {
    let f = Fixture::new();
    let good = encode_part(&zeros(PART + 3, &[range(0, PART - 1)])).unwrap();
    let mut damaged = good.clone();
    damaged[29] ^= 0x80;
    fs::write(f.primary(), &damaged).unwrap();
    fs::write(f.backup(), &good).unwrap();
    File::create(f.payload())
        .unwrap()
        .set_len(PART + 3)
        .unwrap();
    f.corrupt(PART);
    let r = f.recover();
    assert_eq!(r.source, LoadedMetSource::Backup);
    assert_eq!(r.verification.corrupt_parts, [1]);
    assert_eq!(r.record.missing_ranges(), [range(0, PART + 2)]);
    assert_eq!(fs::read(f.backup()).unwrap(), good);
    assert_eq!(fs::read(f.primary()).unwrap(), damaged);
}

#[test]
fn truncated_last_part_does_not_invalidate_a_verified_prefix() {
    let f = Fixture::new();
    f.install(&zeros(PART + 3, &[]));
    File::options()
        .write(true)
        .open(f.payload())
        .unwrap()
        .set_len(PART + 1)
        .unwrap();
    let r = f.recover();
    assert_eq!(r.available_bytes(), PART + 1);
    assert_eq!(r.verification.verified_bytes, PART);
    assert!(r.verification.corrupt_parts.is_empty());
    assert_eq!(r.record.missing_ranges(), [range(PART + 1, PART + 2)]);
    assert!(!r.complete_and_verified());
}

#[test]
fn an_unencodable_tail_gap_cannot_silently_disappear() {
    let f = Fixture::new();
    let gaps: Vec<_> = (0..126).map(|n| range(2 * n, 2 * n)).collect();
    let rec = Record::new(0, [1; 16], "many", 1024, &gaps).unwrap();
    let original = encode_part(&rec).unwrap();
    fs::write(f.primary(), &original).unwrap();
    File::create(f.payload()).unwrap().set_len(500).unwrap();
    assert!(recover_part(&f.primary()).is_err());
    assert_eq!(fs::read(f.primary()).unwrap(), original);
}
