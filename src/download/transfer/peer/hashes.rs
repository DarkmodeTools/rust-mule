//! iMule writes a file ID and u64 count before the ordered part hashes.
//! Size the response from the selected file, never the peer's count.
use super::*;
use crate::download::hash::{part_count, valid_parts};

pub(super) fn encode(id: Ed2kFileHash, hashes: &[Ed2kFileHash]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(24 + 16 * hashes.len());
    bytes.extend(id);
    bytes.extend((hashes.len() as u64).to_le_bytes());
    bytes.extend_from_slice(hashes.as_flattened());
    bytes
}

pub(crate) async fn request_hashset<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    id: Ed2kFileHash,
    size: u64,
) -> Result<Vec<Ed2kFileHash>> {
    let count = part_count(size)
        .filter(|n| *n > 0)
        .ok_or_else(|| invalid("file has no representable hashset"))?;
    let len = 24 + 16 * count;
    send(stream, HASHSET_REQUEST, id.to_vec()).await?;
    let answer = read_limited(stream, len).await?;
    if answer.protocol != PROTOCOL_EDONKEY || answer.opcode != HASHSET_ANSWER {
        return Err(invalid("expected iMule hashset answer"));
    }
    let bytes = answer.payload;
    if bytes.len() != len || bytes[..16] != id || bytes[16..24] != (count as u64).to_le_bytes() {
        return Err(invalid("unexpected hashset identity, count or length"));
    }
    let parts = bytes[24..].as_chunks::<16>().0.to_vec();
    if !valid_parts(id, size, &parts) {
        return Err(invalid("invalid eD2k part hashset"));
    }
    Ok(parts)
}
