//! One outstanding request per stream. Partial buffers are dropped with the
//! request on EOF, timeout or cancellation. Only a complete block reaches disk.
use super::*;

pub(super) async fn receive<R: AsyncRead + Unpin>(
    stream: &mut R,
    hash: Ed2kFileHash,
    block: BlockRange,
) -> Result<InboundPacket> {
    let (end, len) = protocol::checked_block_range(block.start, block.end)?;
    // Include space for a zlib stream with a small amount of expansion.
    let wire_limit = (len + len / 100 + 64).min(protocol::MAX_COMPRESSED_PAYLOAD);
    let mut budget = wire_limit * 2;
    let mut data = Vec::new();
    let mut covered = Vec::new();
    let mut received = 0;
    let mut compressed = None;
    // iMule normally uses ~10 KiB fragments. Bound even tiny duplicates.
    for _ in 0..(32 + len.div_ceil(4096)) {
        let packet = read_limited(stream, budget.min(wire_limit) + 32).await?;
        match (packet.protocol, packet.opcode) {
            (PROTOCOL_EDONKEY, protocol::OP_SENDINGPART) if compressed.is_none() => {
                let part = protocol::decode_sendingpart_payload(&packet.payload)?;
                if part.file_hash != hash
                    || part.start < block.start
                    || part.end_exclusive > end
                    || part.data.len() > budget
                {
                    return Err(invalid("fragment outside requested file or range"));
                }
                budget -= part.data.len();
                if data.is_empty() {
                    data.resize(len, 0);
                    covered.resize(len, false);
                }
                let offset = (part.start - block.start) as usize;
                for (i, byte) in part.data.into_iter().enumerate() {
                    let at = offset + i;
                    if covered[at] {
                        if data[at] != byte {
                            return Err(invalid("conflicting overlapping fragments"));
                        }
                    } else {
                        data[at] = byte;
                        covered[at] = true;
                        received += 1;
                    }
                }
                if received == len {
                    return Ok(InboundPacket {
                        opcode: packet.opcode,
                        payload: protocol::encode_sendingpart_payload(
                            hash,
                            block.start,
                            end,
                            &data,
                        )?,
                    });
                }
            }
            (PROTOCOL_EMULE, protocol::OP_COMPRESSEDPART) if covered.is_empty() => {
                let part = protocol::decode_compressedpart_payload(&packet.payload)?;
                let total = part.compressed_total();
                if part.file_hash != hash
                    || part.start != block.start
                    || total > wire_limit
                    || part.compressed_data.is_empty()
                    || *compressed.get_or_insert(total) != total
                    || received + part.compressed_data.len() > total
                {
                    return Err(invalid("invalid compressed fragment sequence"));
                }
                if data.is_empty() {
                    data.extend_from_slice(&packet.payload[..28]);
                }
                received += part.compressed_data.len();
                data.extend_from_slice(&part.compressed_data);
                if received == total {
                    // The actor verifies the live lease again before inflating.
                    return Ok(InboundPacket {
                        opcode: packet.opcode,
                        payload: data,
                    });
                }
            }
            (_, other) => return Err(TransferError::UnexpectedOpcode(other)),
        }
    }
    Err(invalid("too many fragments for one block"))
}

#[cfg(test)]
mod tests;
