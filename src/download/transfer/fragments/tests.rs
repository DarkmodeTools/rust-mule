use super::*;
const HASH: [u8; 16] = [0x55; 16];

fn plain(start: u64, bytes: &[u8]) -> Vec<u8> {
    let mut body = HASH.to_vec();
    body.extend(start.to_le_bytes());
    body.extend((start + bytes.len() as u64).to_le_bytes());
    body.extend(bytes);
    TransferPacket::new(2, 0x2a, body)
        .unwrap()
        .encode()
        .unwrap()
}

fn packed(total: u32, bytes: &[u8]) -> Vec<u8> {
    let mut body = HASH.to_vec();
    body.extend(0u64.to_le_bytes());
    body.extend(total.to_le_bytes());
    body.extend(bytes);
    TransferPacket::new(4, 0x46, body)
        .unwrap()
        .encode()
        .unwrap()
}

#[tokio::test]
async fn reassembles_reference_split_above_four_gib_and_leaves_next_frame() {
    let start = 1u64 << 33;
    let expected = (0..=u16::MAX).map(|v| v as u8).collect::<Vec<_>>();
    let mut wire = Vec::new();
    let mut offset = 0;
    for n in [10922, 10922, 10922, 10922, 10922, 10926] {
        wire.extend(plain(start + offset as u64, &expected[offset..offset + n]));
        offset += n;
    }
    let next = plain(start + 65536, b"x");
    wire.extend_from_slice(&next);
    let mut stream = wire.as_slice();
    let packet = receive(
        &mut stream,
        HASH,
        BlockRange {
            start,
            end: start + 65535,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        protocol::decode_sendingpart_payload(&packet.payload)
            .unwrap()
            .data,
        expected
    );
    assert_eq!(stream, next);
}

#[tokio::test]
async fn counts_agreeing_duplicate_ranges_once_and_never_commits_a_hole() {
    let block = BlockRange { start: 8, end: 12 };
    let wire = [plain(10, b"llo"), plain(10, b"llo"), plain(8, b"hel")].concat();
    let packet = receive(&mut wire.as_slice(), HASH, block).await.unwrap();
    assert_eq!(&packet.payload[32..], b"hello");
    let mut wrong_hash = plain(8, b"hello");
    wrong_hash[6] ^= 1;
    for invalid in [
        vec![plain(8, b"he"), plain(11, b"lo")],
        vec![plain(8, b"hex"), plain(10, b"llo")],
        vec![plain(7, b"hello")],
        vec![plain(8, b"hello!")],
        vec![wrong_hash],
        vec![plain(8, b"he"); 40],
    ] {
        assert!(
            receive(&mut invalid.concat().as_slice(), HASH, block)
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn compressed_length_is_repeated_and_output_is_lease_bounded() {
    let zlib = [120, 156, 139, 138, 26, 5, 35, 25, 0, 0, 102, 140, 180, 1];
    let wire = [packed(14, &zlib[..6]), packed(14, &zlib[6..])].concat();
    let block = BlockRange { start: 0, end: 511 };
    let packet = receive(&mut wire.as_slice(), HASH, block).await.unwrap();
    let part = protocol::decode_compressedpart_payload(&packet.payload).unwrap();
    assert_eq!(part.compressed_total(), 14);
    assert_eq!(
        crate::kad::packed::inflate_transfer(&part.compressed_data, 512).unwrap(),
        vec![90; 512]
    );
    assert!(crate::kad::packed::inflate_transfer(&zlib, 511).is_err());
    let mut trailing = zlib.to_vec();
    trailing.push(0);
    assert!(crate::kad::packed::inflate_transfer(&trailing, 512).is_err());
    for invalid in [
        vec![packed(14, &zlib[..5])],
        vec![packed(14, &zlib[..5]), packed(15, &zlib[5..])],
        vec![packed(13, &zlib)],
        vec![packed(0, &[])],
        vec![packed(u32::MAX, &zlib)],
        vec![plain(0, b"x"), packed(14, &zlib)],
        vec![packed(14, &zlib[..5]), plain(0, b"x")],
    ] {
        assert!(
            receive(&mut invalid.concat().as_slice(), HASH, block)
                .await
                .is_err()
        );
    }
}

#[tokio::test(start_paused = true)]
async fn timed_out_fragment_is_discarded_and_retry_starts_fresh() {
    use tokio::time::{Duration, timeout};
    let (mut client, mut remote) = tokio::io::duplex(1024);
    let block = BlockRange { start: 0, end: 4 };
    remote.write_all(&plain(0, b"bad")).await.unwrap();
    assert!(
        timeout(Duration::from_secs(2), receive(&mut client, HASH, block))
            .await
            .is_err()
    );
    drop(client);
    let mut retry = plain(3, b"lo");
    retry.extend(plain(0, b"hel"));
    let complete = receive(&mut retry.as_slice(), HASH, block).await.unwrap();
    assert_eq!(&complete.payload[32..], b"hello");
}

#[tokio::test]
async fn upload_and_download_agree_on_six_reference_fragments() {
    let bytes = vec![42; 65536];
    let mut wire = Vec::new();
    let block = BlockRange {
        start: 23,
        end: 65558,
    };
    peer::send_block(&mut wire, HASH, block, &bytes)
        .await
        .unwrap();
    let mut view = wire.as_slice();
    for len in [10922, 10922, 10922, 10922, 10922, 10926] {
        let packet = read_packet(&mut view).await.unwrap();
        assert_eq!(
            (packet.protocol, packet.opcode, packet.payload.len()),
            (2, 0x2a, len + 32)
        );
    }
    assert!(view.is_empty());
    let packet = receive(&mut wire.as_slice(), HASH, block).await.unwrap();
    assert_eq!(
        protocol::decode_sendingpart_payload(&packet.payload)
            .unwrap()
            .data,
        bytes
    );
}
