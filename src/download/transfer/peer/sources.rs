//! SX1 version 3 uses one 387-byte stream destination and one user
//! hash per record. Never treat the latter as a KAD ID or proof of identity.
use super::*;
use crate::kad::wire::I2P_DEST_LEN;

pub(crate) type Destination = [u8; I2P_DEST_LEN];
pub(super) const REQUEST: u8 = 0x4d;
pub(super) const ANSWER: u8 = 0x4e;
pub(super) const MAX_BODY: usize = 50_000;
const RECORD: usize = I2P_DEST_LEN + 16;
const MAX_HINTS: usize = 16;

pub(super) fn decode(packet: TransferPacket, id: Ed2kFileHash) -> Result<Vec<Destination>> {
    // CPacket::UnPackPacket restores OP_EMULEPROT, never OP_EDONKEYPROT.
    // Only this explicitly requested extension accepts the outer zlib format.
    let bytes = match (packet.protocol, packet.opcode) {
        (PROTOCOL_EMULE, ANSWER) => packet.payload,
        (PROTOCOL_PACKED, ANSWER) => {
            let cap = (packet.payload.len() * 10 + 300).min(MAX_BODY);
            crate::kad::packed::inflate_transfer(&packet.payload, cap)
                .map_err(|_| invalid("invalid packed source answer"))?
        }
        _ => return Err(invalid("unexpected source answer")),
    };
    if bytes.len() < 18 || bytes.len() > MAX_BODY || bytes[..16] != id {
        return Err(invalid("source reply does not match selected file"));
    }
    let count = u16::from_le_bytes([bytes[16], bytes[17]]) as usize;
    if bytes.len() != 18 + count * RECORD {
        return Err(invalid("invalid SX1 source count"));
    }
    let mut hints = Vec::new();
    for entry in bytes[18..].chunks_exact(RECORD) {
        let mut dest = [0; I2P_DEST_LEN];
        dest.copy_from_slice(&entry[..I2P_DEST_LEN]);
        if dest[384..] != [0; 3]
            || dest[..384].iter().all(|b| *b == 0)
            || entry[I2P_DEST_LEN..] == [0; 16]
        {
            continue;
        }
        if !hints.contains(&dest) {
            hints.push(dest);
        }
        if hints.len() == MAX_HINTS {
            break;
        }
    }
    Ok(hints)
}

#[cfg(test)]
mod tests;
