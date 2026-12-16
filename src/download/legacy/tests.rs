use super::*;

// Independent byte fixture for a 16-byte payload missing [8,16).
fn part() -> Vec<u8> {
    let mut b = vec![0xe0, 0x00, 0xf1, 0x53, 0x65];
    b.extend([0x31; 16]);
    b.extend([0; 8]);
    b.extend([4, 0x95, 35]);
    b.extend(b"a.bin");
    b.extend([
        0x89, 36, 16, 0xa8, 43, 0x89, 43, 0, 0x89, 43, 8, 0xa8, 44, 0x89, 44, 0, 0x89, 44, 16,
    ]);
    b
}

#[test]
fn independent_part_bytes_and_exclusive_gap_end() {
    let gaps = [ByteRange { start: 8, end: 15 }];
    let record = Record::new(1_700_000_000, [0x31; 16], "a.bin", 16, &gaps).unwrap();
    assert_eq!(encode_part(&record).unwrap(), part());
    let read = decode_part(&part()).unwrap();
    assert_eq!(read, record);
    assert_eq!(read.missing_ranges(), gaps);
    assert_eq!(read.file_name(), "a.bin");
    assert_eq!(read.file_size(), 16);
}

#[test]
fn older_duplicate_tags_and_opaque_fields_survive_gap_edits() {
    let mut bytes = part();
    bytes[29] += 4;
    let extras = [
        0x91, 35, b'b', 0x88, 36, 16, 0, 0x87, 240, 3, 0, 0, 0, 1, 2, 3, 9, 1, 0, 52, 1,
    ];
    bytes.extend(extras);
    let mut rec = decode_part(&bytes).unwrap();
    assert_eq!(encode_part(&rec).unwrap(), bytes);
    rec.set_missing_ranges(&[ByteRange { start: 1, end: 1 }])
        .unwrap();
    let changed = encode_part(&rec).unwrap();
    assert!(changed.windows(extras.len()).any(|w| w == extras));
    assert_eq!(decode_part(&changed).unwrap(), rec);
    let mut bad = bytes;
    bad[part().len() + 5] = 17;
    assert!(decode_part(&bad).is_err());
}

#[test]
fn known_headers_counts_and_duplicate_record_order_roundtrip() {
    for version in [0x0e, 0x0f] {
        let mut bytes = vec![version, 2, 0, 0, 0];
        for n in [1, 2] {
            bytes.extend([n, 0, 0, 0]);
            bytes.extend([42; 16]);
            bytes.extend([0; 8]);
            bytes.extend([2, 0x91, 35, b'x', 0x89, 36, 7]);
        }
        for end in 0..bytes.len() {
            assert!(KnownMet::decode(&bytes[..end]).is_err());
        }
        let known = KnownMet::decode(&bytes).unwrap();
        assert_eq!(known.records.len(), 2);
        assert_eq!(known.records[1].modified, 2);
        assert_eq!(known.encode().unwrap(), bytes);
        bytes.push(0);
        assert!(KnownMet::decode(&bytes).is_err());
    }
    assert!(KnownMet::decode(&[14, 255, 255, 255, 255]).is_err());
}

#[test]
fn large_file_marker_and_wide_offsets() {
    for (size, version) in [(SMALL_MAX, 0xe0), (SMALL_MAX + 1, 0xe2), (1 << 33, 0xe2)] {
        let record = Record::new(
            99,
            [4; 16],
            "å".repeat(10).as_str(),
            size,
            &[ByteRange {
                start: 1,
                end: size - 1,
            }],
        )
        .unwrap();
        let encoded = encode_part(&record).unwrap();
        assert_eq!(encoded[0], version);
        assert_eq!(decode_part(&encoded).unwrap(), record);
    }
}

#[test]
fn reject_malformed_or_unsupported_parts_without_partial_results() {
    let b = part();
    for end in 0..b.len() {
        assert!(decode_part(&b[..end]).is_err());
    }
    for (index, value) in [
        (0, 0xe1),
        (0, 0xe2),
        (28, 1),
        (29, 5),
        (30, 0xfe),
        (40, 44),
        (42, 43),
        (46, 16),
        (54, 0),
        (55, 17),
        (55, 0),
        (47, 16),
        (52, 1),
    ] {
        let mut bad = b.clone();
        bad[index] = value;
        assert!(decode_part(&bad).is_err(), "index {index}");
    }
    let mut hybrid = b.clone();
    hybrid[24..28].copy_from_slice(&[0, 0, 2, 1]);
    assert!(decode_part(&hybrid).is_err());
    let mut extra = b;
    extra.push(0);
    assert!(decode_part(&extra).is_err());
}

#[test]
fn hashset_root_and_exact_part_sentinel() {
    let mut record = Record::new(1, [1; 16], "file", PART_SIZE as u64, &[]).unwrap();
    record.part_hashes = vec![[7; 16], md4::digest(&[])];
    record.file_hash = md4::digest(record.part_hashes.as_flattened());
    let mut bytes = encode_part(&record).unwrap();
    assert_eq!(decode_part(&bytes).unwrap(), record);
    bytes[29] ^= 1;
    assert!(decode_part(&bytes).is_err());
    record.part_hashes[1] = [0; 16];
    record.file_hash = md4::digest(record.part_hashes.as_flattened());
    assert!(encode_part(&record).is_err());
    record.part_hashes.clear();
    assert!(
        KnownMet {
            large_files: true,
            records: vec![record]
        }
        .encode()
        .is_err()
    );
}

#[test]
fn unrepresentable_gap_edits_leave_the_previous_record_intact() {
    let mut record = Record::new(0, [5; 16], "name", 1024, &[]).unwrap();
    let gaps: Vec<_> = (0..127)
        .map(|i| ByteRange {
            start: i * 2,
            end: i * 2,
        })
        .collect();
    record.set_missing_ranges(&gaps[..126]).unwrap();
    let original = record.clone();
    assert!(record.set_missing_ranges(&gaps).is_err());
    assert!(record.set_missing_ranges(&[gaps[1], gaps[1]]).is_err());
    assert_eq!(record, original);
    assert_eq!(
        decode_part(&encode_part(&record).unwrap()).unwrap(),
        original
    );
}
