use super::*;
use tokio::io::duplex;

const HASH: Ed2kFileHash = [7; 16];

fn identity() -> Identity {
    let mut udp = [0; 387];
    udp[..384].fill(1);
    Identity::new(&[3; 387], udp)
}

// Independent 2.3.x layout from BaseClient::SendHelloTypePacket and
// CTag::WriteTo. HELLOANSWER omits the user-hash size prefix.
fn greeting(options2: u16) -> Vec<u8> {
    let mut bytes = vec![0x55; 16];
    bytes.extend([
        7, 0, 0, 0, 0x95, 16, b'p', b'e', b'e', b'r', b'1', 0x89, 17, 60, 0xa7, 25,
    ]);
    bytes.extend([1; 384]);
    bytes.extend([0; 3]);
    bytes.extend([
        0x83, 21, 1, 2, 3, 7, 0x83, 20, 0x16, 0x32, 0x10, 0x34, 0x88, 23,
    ]);
    bytes.extend(options2.to_le_bytes());
    bytes.extend([0x89, 19, 1]);
    bytes
}

#[test]
fn hello_layout_capabilities_and_bounded_parsing() {
    let answer = greeting(0xc38);
    assert!(hello::validate(0x30, &answer).unwrap().sx1_v3);
    let mut local = identity();
    assert!(
        !hello::validate(0x30, &local.encode(0x30).unwrap())
            .unwrap()
            .sx1_v3
    );
    local.source_exchange = true;
    assert!(
        hello::validate(0x30, &local.encode(0x30).unwrap())
            .unwrap()
            .sx1_v3
    );
    let mut request = vec![16];
    request.extend_from_slice(&answer);
    hello::validate(0x29, &request).unwrap();
    for end in 0..request.len() {
        assert!(hello::validate(0x29, &request[..end]).is_err());
    }
    request[0] = 15;
    assert!(hello::validate(0x29, &request).is_err());
    for flags in [0x08, 0x218, 0x398] {
        assert!(hello::validate(0x30, &greeting(flags)).is_err());
    }
    let mut bad = answer.clone();
    bad[16] = 33;
    assert!(hello::validate(0x30, &bad).is_err());
    let mut bad = answer.clone();
    bad[16] = 8;
    bad.extend([0x89, 23, 24]);
    assert!(hello::validate(0x30, &bad).is_err());
    let mut bad = answer;
    bad.push(0);
    assert!(hello::validate(0x30, &bad).is_err());
    let sent = identity().encode(0x29).unwrap();
    assert_eq!(sent[0], 16);
    assert_eq!(&sent[17..23], &[7, 0, 0, 0, 0x99, 16]);
    assert_eq!(&sent[23..32], b"rust-mule");
    assert_eq!(&sent[32..37], &[0x89, 17, 60, 0xa7, 25]);
    assert_eq!(
        &sent[424..],
        &[
            0x83, 21, 0, 0, 0, 0x36, 0x83, 20, 4, 0, 0x10, 0x10, 0x83, 23, 24, 0, 0, 0, 0x83, 19,
            0, 0, 0, 0
        ]
    );
    assert_eq!(identity().encode(0x30).unwrap(), &sent[1..]);
}

#[tokio::test]
async fn file_selection_status_and_rank_precede_acceptance() {
    let (mut client, mut server) = duplex(64);
    let remote = tokio::spawn(async move {
        let hello = read_packet(&mut server).await.unwrap();
        assert_eq!(
            (hello.protocol, hello.opcode, hello.payload[0]),
            (2, 0x29, 16)
        );
        send(&mut server, 0x30, greeting(0x18)).await.unwrap();
        assert_eq!(expect(&mut server, 0x3b).await.unwrap(), HASH);
        let mut name = HASH.to_vec();
        name.extend([1, 0, b'x']);
        send(&mut server, 0x3c, name).await.unwrap();
        assert_eq!(expect(&mut server, 0x33).await.unwrap(), HASH);
        let mut body = HASH.to_vec();
        body.extend([2, 0, 0, 0, 0, 0, 0, 0, 1]);
        send(&mut server, 0x34, body).await.unwrap();
        assert_eq!(expect(&mut server, 0x37).await.unwrap(), HASH);
        write_packet(
            &mut server,
            &TransferPacket::new(4, 0x47, vec![1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]).unwrap(),
        )
        .await
        .unwrap();
        send(&mut server, 0x38, vec![]).await.unwrap();
        assert!(expect(&mut server, 0x39).await.unwrap().is_empty());
    });
    let size = PART_SIZE as u64 + 1;
    let availability = select_file(&mut client, &identity(), HASH, size)
        .await
        .unwrap();
    assert!(availability.covers(BlockRange {
        start: 0,
        end: size - 2
    }));
    assert!(!availability.covers(BlockRange {
        start: size - 2,
        end: size - 1
    }));
    await_upload(&mut client, HASH, false).await.unwrap();
    cancel(&mut client).await.unwrap();
    remote.await.unwrap();
}

#[tokio::test]
async fn packed_wrong_file_and_early_requests_are_rejected() {
    let mut packed = TransferPacket::new(3, 0x30, greeting(24))
        .unwrap()
        .encode()
        .unwrap();
    assert!(expect(&mut packed.as_slice(), 0x30).await.is_err());
    packed[0] = 2;
    packed[1..5].copy_from_slice(&10000u32.to_le_bytes());
    assert!(matches!(
        expect(&mut packed.as_slice(), 0x30).await,
        Err(TransferError::PacketTooLarge { .. })
    ));
    let other = TransferPacket::requestparts([1; 16], &[BlockRange { start: 0, end: 9 }])
        .unwrap()
        .encode()
        .unwrap();
    assert!(next_request(&mut other.as_slice(), HASH).await.is_err());
    assert!(status(&[0; 24], HASH, 1).is_err());
    let mut invalid_status = HASH.to_vec();
    invalid_status.extend(u64::MAX.to_le_bytes());
    assert!(status(&invalid_status, HASH, 100).is_err());
}

async fn query_hashset(id: Ed2kFileHash, size: u64, body: Vec<u8>) -> Result<Vec<Ed2kFileHash>> {
    let (mut client, mut server) = duplex(256);
    let task = tokio::spawn(async move {
        let req = read_packet(&mut server).await.unwrap();
        assert_eq!(
            (req.protocol, req.opcode, req.payload),
            (2, 0x35, id.to_vec())
        );
        send(&mut server, 0x36, body).await.unwrap();
    });
    let answer = request_hashset(&mut client, id, size).await;
    task.await.unwrap();
    answer
}

#[tokio::test]
async fn hashset_validates_wire_count_file_id_root_and_exact_multiple_sentinel() {
    use crate::kad::md4::digest;
    let size = PART_SIZE as u64;
    let parts = [[7; 16], digest(&[])];
    let id = digest(parts.as_flattened());
    let mut body = id.to_vec();
    body.extend([2, 0, 0, 0, 0, 0, 0, 0]);
    body.extend_from_slice(parts.as_flattened());
    assert_eq!(query_hashset(id, size, body.clone()).await.unwrap(), parts);
    assert_eq!(hashes::encode(id, &parts), body);
    for offset in [0, 16, 19, 23, 24, 55] {
        let mut bad = body.clone();
        bad[offset] ^= 1;
        assert!(query_hashset(id, size, bad).await.is_err());
    }
    let mut extra = body.clone();
    extra.push(0);
    assert!(query_hashset(id, size, extra).await.is_err());
    body.pop();
    assert!(query_hashset(id, size, body).await.is_err());
    let parts = [[7; 16], [8; 16]];
    let id = digest(parts.as_flattened());
    assert!(
        query_hashset(id, size, hashes::encode(id, &parts))
            .await
            .is_err()
    );
    assert_eq!(crate::download::hash::part_count(size - 1), Some(0));
    assert_eq!(crate::download::hash::part_count(size * 65535), None);
}

#[tokio::test]
async fn upload_waiter_receives_correct_fifo_rank_and_departure_releases_place() {
    let uploads = std::sync::Arc::new(UploadService::with_limit(
        Default::default(),
        std::num::NonZeroU16::MIN,
    ));
    let slot = uploads.enqueue(None, HASH).unwrap();
    let (mut first, mut server) = duplex(256);
    let a = uploads.clone();
    let waiting = tokio::spawn(async move { grant_upload(&mut server, &a, None, HASH).await });
    let rank = read_packet(&mut first).await.unwrap();
    assert_eq!(
        (rank.protocol, rank.opcode, rank.payload.len()),
        (4, 0x47, 12)
    );
    assert_eq!(&rank.payload[..2], &[1, 0]);
    let (mut second, mut server) = duplex(256);
    let b = uploads.clone();
    let next = tokio::spawn(async move { grant_upload(&mut server, &b, None, HASH).await });
    assert_eq!(
        &read_packet(&mut second).await.unwrap().payload[..2],
        &[2, 0]
    );
    drop(first);
    assert!(waiting.await.unwrap().is_err());
    assert_eq!(
        &read_packet(&mut second).await.unwrap().payload[..2],
        &[1, 0]
    );
    drop(slot);
    assert_eq!(expect(&mut second, 0x38).await.unwrap(), Vec::<u8>::new());
    let mut granted = next.await.unwrap().unwrap();
    assert_eq!(granted.rank(), 0);
    assert_eq!(uploads.enqueue(None, HASH).unwrap().rank(), 1);
    drop(granted);
    assert_eq!(uploads.enqueue(None, HASH).unwrap().rank(), 0);
}

#[tokio::test(start_paused = true)]
async fn slow_queue_outlives_a_block_lease_and_cancelled_waits_release_capacity() {
    use tokio::time::{Duration, sleep, timeout};
    let uploads = UploadService::with_limit(Default::default(), std::num::NonZeroU16::MIN);
    let slot = uploads.enqueue(None, HASH).unwrap();
    let (mut client, mut server) = duplex(256);
    let remote = async {
        expect(&mut server, 0x37).await.unwrap();
        grant_upload(&mut server, &uploads, None, HASH)
            .await
            .unwrap()
    };
    let local = async {
        let wait = await_upload(&mut client, HASH, false);
        tokio::pin!(wait);
        assert!(timeout(Duration::from_secs(35), &mut wait).await.is_err());
        drop(slot);
        wait.await.unwrap()
    };
    let (active, hints) = tokio::join!(remote, local);
    assert!(hints.is_empty());
    let (_client, mut server) = duplex(256);
    assert!(
        timeout(
            Duration::from_secs(120),
            grant_upload(&mut server, &uploads, None, HASH)
        )
        .await
        .is_err()
    );
    drop(active);
    sleep(Duration::from_secs(1)).await;
    assert_eq!(uploads.enqueue(None, HASH).unwrap().rank(), 0);
}

#[test]
fn upload_fifo_is_bounded_and_promotes_only_the_next_waiter() {
    let uploads =
        UploadService::with_limit(Default::default(), std::num::NonZeroU16::new(2).unwrap());
    let mut tickets: Vec<_> = (0..130)
        .map(|_| uploads.enqueue(None, HASH).unwrap())
        .collect();
    assert!(uploads.enqueue(None, HASH).is_none());
    assert_eq!(tickets[129].rank(), 128);
    drop(tickets.remove(1));
    assert_eq!(tickets[1].rank(), 0);
    assert_eq!(tickets[2].rank(), 1);
    assert_eq!(uploads.enqueue(None, HASH).unwrap().rank(), 128);
}
