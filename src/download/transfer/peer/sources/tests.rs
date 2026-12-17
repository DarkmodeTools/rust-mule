use super::*;

const HASH: [u8; 16] = [7; 16];

// Independent zlib level-9 fixture: hash, count 1, a legacy destination,
// then a 16-byte peer hash. The opcode stays outside the zlib stream.
const PACKED: &[u8] = &[
    120, 218, 99, 103, 71, 5, 140, 12, 12, 140, 76, 204, 44, 172, 108, 236, 28, 156, 92, 220, 60,
    188, 124, 252, 2, 130, 66, 194, 34, 162, 98, 226, 18, 146, 82, 210, 50, 178, 114, 242, 10, 138,
    74, 202, 42, 170, 106, 234, 26, 154, 90, 218, 58, 186, 122, 250, 6, 134, 70, 198, 38, 166, 102,
    230, 22, 150, 86, 214, 54, 182, 118, 246, 14, 142, 78, 206, 46, 174, 110, 238, 30, 158, 94,
    222, 62, 190, 126, 254, 1, 129, 65, 193, 33, 161, 97, 225, 17, 145, 81, 209, 49, 177, 113, 241,
    9, 137, 73, 201, 41, 169, 105, 233, 25, 153, 89, 217, 57, 185, 121, 249, 5, 133, 69, 197, 37,
    165, 101, 229, 21, 149, 85, 213, 53, 181, 117, 245, 35, 222, 126, 6, 6, 14, 52, 0, 0, 114, 11,
    96, 50,
];

fn destination(seed: u8) -> Destination {
    let mut dest = [0; I2P_DEST_LEN];
    for (i, b) in dest[..384].iter_mut().enumerate() {
        *b = (i % 128) as u8 ^ seed;
    }
    dest
}

fn answer(protocol: u8, body: Vec<u8>) -> TransferPacket {
    TransferPacket::new(protocol, 0x4e, body).unwrap()
}

fn plain(dests: &[Destination]) -> Vec<u8> {
    let mut out = HASH.to_vec();
    out.extend((dests.len() as u16).to_le_bytes());
    for d in dests {
        out.extend_from_slice(d);
        out.extend([8; 16]);
    }
    out
}

#[test]
fn packed_and_plain_lists_have_the_same_file_and_destination_checks() {
    let dest = destination(0);
    let wire = plain(&[dest]);
    assert_eq!(decode(answer(4, wire.clone()), HASH).unwrap(), [dest]);
    assert_eq!(decode(answer(3, PACKED.to_vec()), HASH).unwrap(), [dest]);
    for packet in [answer(4, wire.clone()), answer(3, PACKED.to_vec())] {
        assert!(decode(packet, [0; 16]).is_err());
    }
    let mut forged = wire.clone();
    forged[17] = 255;
    assert!(decode(answer(4, forged), HASH).is_err());
    assert!(decode(answer(4, wire[..wire.len() - 1].to_vec()), HASH).is_err());
    assert!(decode(answer(2, wire), HASH).is_err());
    let mut trailing = PACKED.to_vec();
    trailing.push(0);
    assert!(decode(answer(3, trailing), HASH).is_err());
    let mut corrupt = PACKED.to_vec();
    corrupt[40] ^= 1;
    assert!(decode(answer(3, corrupt), HASH).is_err());
}

#[test]
fn source_records_are_bounded_and_bad_destinations_are_skipped() {
    let mut cert = destination(1);
    cert[384] = 5;
    let d = destination(2);
    let list = plain(&[cert, [0; I2P_DEST_LEN], d, d]);
    assert_eq!(decode(answer(4, list), HASH).unwrap(), [d]);
    let many = (0..64).map(destination).collect::<Vec<_>>();
    assert_eq!(decode(answer(4, plain(&many)), HASH).unwrap().len(), 16);
    let mut bad = plain(&[d]);
    bad[18 + I2P_DEST_LEN..].fill(0);
    assert!(decode(answer(4, bad), HASH).unwrap().is_empty());
    // A syntactically valid, very repetitive list exceeds the reference
    // expansion allowance, even though it is below the absolute limit.
    let repeated = [
        120, 218, 237, 209, 177, 1, 0, 32, 8, 196, 192, 167, 130, 253, 39, 166, 214, 5, 44, 188,
        27, 33, 233, 62, 77, 138, 167, 146, 204, 69, 20, 75, 176, 196, 18, 44, 177, 4, 75, 190, 91,
        178, 50, 170, 16, 121,
    ];
    assert!(decode(answer(3, repeated.to_vec()), HASH).is_err());
}

#[tokio::test]
async fn solicited_packed_reply_can_precede_admission_but_cannot_replace_it() {
    let (mut client, mut remote) = tokio::io::duplex(256);
    let other = tokio::spawn(async move {
        let request = read_packet(&mut remote).await.unwrap();
        assert_eq!(
            (request.protocol, request.opcode, request.payload),
            (4, 0x4d, HASH.to_vec())
        );
        assert_eq!(expect(&mut remote, 0x37).await.unwrap(), HASH);
        write_packet(&mut remote, &answer(3, PACKED.to_vec()))
            .await
            .unwrap();
        send(&mut remote, 0x38, vec![]).await.unwrap();
    });
    assert_eq!(
        await_upload(&mut client, HASH, true).await.unwrap(),
        [destination(0)]
    );
    other.await.unwrap();
}

#[tokio::test]
async fn unsolicited_repeated_and_wrong_file_lists_stop_the_session() {
    for (ask, hash, replies) in [(false, HASH, 1), (true, [0; 16], 1), (true, HASH, 2)] {
        let (mut client, mut remote) = tokio::io::duplex(512);
        for _ in 0..replies {
            write_packet(&mut remote, &answer(3, PACKED.to_vec()))
                .await
                .unwrap();
        }
        send(&mut remote, 0x38, vec![]).await.unwrap();
        assert!(await_upload(&mut client, hash, ask).await.is_err());
    }
}
