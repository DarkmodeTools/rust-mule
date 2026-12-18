//! One bounded iMule session per SAM stream, with one selected file.
//! The caller supplies an absolute timeout for each negotiation.
mod hashes;
mod hello;
mod sources;
use super::*;
use crate::download::hash::PART_SIZE;
use crate::upload::UploadService;
pub(crate) use hello::Identity;
pub(crate) use sources::Destination;

const HELLO: u8 = 0x29;
const HELLO_ANSWER: u8 = 0x30;
const NOT_FOUND: u8 = 0x2c;
const REQUEST_NAME: u8 = 0x3b;
const NAME_ANSWER: u8 = 0x3c;
const SET_FILE: u8 = 0x33;
const FILE_STATUS: u8 = 0x34;
const HASHSET_REQUEST: u8 = 0x35;
const HASHSET_ANSWER: u8 = 0x36;
const START_UPLOAD: u8 = 0x37;
const ACCEPT_UPLOAD: u8 = 0x38;
const CANCEL: u8 = 0x39;
const QUEUE_RANKING: u8 = 0x47;
const MAX_CONTROL: usize = 8192;

async fn send<S: AsyncWrite + Unpin>(stream: &mut S, opcode: u8, payload: Vec<u8>) -> Result<()> {
    let packet = TransferPacket::new(PROTOCOL_EDONKEY, opcode, payload)?;
    write_packet(stream, &packet).await
}

async fn expect<S: AsyncRead + Unpin>(stream: &mut S, opcode: u8) -> Result<Vec<u8>> {
    let packet = read_limited(stream, MAX_CONTROL).await?;
    if packet.protocol != PROTOCOL_EDONKEY {
        return Err(TransferError::UnsupportedProtocol(packet.protocol));
    }
    if packet.opcode != opcode {
        return Err(TransferError::UnexpectedOpcode(packet.opcode));
    }
    Ok(packet.payload)
}

#[derive(Default)]
pub(crate) struct Availability {
    bitmap: Vec<u8>,
    pub(crate) source_exchange: bool,
}

impl Availability {
    pub(crate) fn covers(&self, block: BlockRange) -> bool {
        if self.bitmap.is_empty() {
            return true;
        }
        let mut parts = block.start / PART_SIZE as u64..=block.end / PART_SIZE as u64;
        parts.all(|part| {
            self.bitmap
                .get((part / 8) as usize)
                .is_some_and(|b| b & (1 << (part % 8)) != 0)
        })
    }
}

fn status(body: &[u8], hash: Ed2kFileHash, size: u64) -> Result<Availability> {
    if body.len() < 24 || body[..16] != hash {
        return Err(invalid("invalid file status"));
    }
    let mut field = [0; 8];
    field.copy_from_slice(&body[16..24]);
    let count = u64::from_le_bytes(field);
    if (count != 0 && count != size / PART_SIZE as u64 + 1)
        || count.div_ceil(8) != (body.len() - 24) as u64
    {
        return Err(invalid("file status bitmap length mismatch"));
    }
    Ok(Availability {
        bitmap: body[24..].to_vec(),
        ..Default::default()
    })
}

pub(crate) async fn select_file<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    local: &Identity,
    hash: Ed2kFileHash,
    size: u64,
) -> Result<Availability> {
    send(stream, HELLO, local.encode(HELLO)?).await?;
    let caps = hello::validate(HELLO_ANSWER, &expect(stream, HELLO_ANSWER).await?)?;
    send(stream, REQUEST_NAME, hash.to_vec()).await?;
    let name = expect(stream, NAME_ANSWER).await?;
    if name.len() <= 18
        || name[..16] != hash
        || usize::from(u16::from_le_bytes([name[16], name[17]])) != name.len() - 18
    {
        return Err(invalid("invalid filename reply"));
    }
    // Never use a remote filename as a path.
    let mut available = if size > PART_SIZE as u64 {
        send(stream, SET_FILE, hash.to_vec()).await?;
        status(&expect(stream, FILE_STATUS).await?, hash, size)?
    } else {
        Availability::default()
    };
    available.source_exchange = local.source_exchange && caps.sx1_v3;
    Ok(available)
}

pub(crate) use hashes::request_hashset;

/// Ranking changes never extend the absolute wait limit. No block is
/// reserved while the remote client owns the queue position.
pub(crate) async fn await_upload<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    hash: Ed2kFileHash,
    mut ask_sources: bool,
) -> Result<Vec<Destination>> {
    if ask_sources {
        write_packet(
            stream,
            &TransferPacket::new(PROTOCOL_EMULE, sources::REQUEST, hash.to_vec())?,
        )
        .await?;
    }
    send(stream, START_UPLOAD, hash.to_vec()).await?;
    let mut hints = Vec::new();
    let mut ranks = 0;
    loop {
        let packet = read_limited(stream, if ask_sources { sources::MAX_BODY } else { 12 }).await?;
        match (packet.protocol, packet.opcode, packet.payload.as_slice()) {
            (PROTOCOL_EDONKEY, ACCEPT_UPLOAD, []) => return Ok(hints),
            (PROTOCOL_EMULE, QUEUE_RANKING, [lo, hi, rest @ ..])
                if rest.len() == 10 && (*lo != 0 || *hi != 0) && ranks < 128 =>
            {
                ranks += 1;
            }
            (PROTOCOL_EMULE | PROTOCOL_PACKED, sources::ANSWER, _) if ask_sources => {
                hints = sources::decode(packet, hash)?;
                ask_sources = false;
            }
            _ => return Err(TransferError::UnexpectedOpcode(packet.opcode)),
        }
    }
}

pub(crate) async fn cancel<S: AsyncWrite + Unpin>(stream: &mut S) -> Result<()> {
    send(stream, CANCEL, Vec::new()).await
}

pub(crate) async fn begin_upload<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    local: &Identity,
    uploads: &UploadService,
) -> Result<Ed2kFileHash> {
    let caps = hello::validate(HELLO, &expect(stream, HELLO).await?)?;
    send(stream, HELLO_ANSWER, local.encode(HELLO_ANSWER)?).await?;
    let hash: Ed2kFileHash = expect(stream, REQUEST_NAME)
        .await?
        .try_into()
        .map_err(|_| invalid("invalid filename request"))?;
    let Some(name) = uploads.shared_name(&hash).await else {
        send(stream, NOT_FOUND, hash.to_vec()).await?;
        return Err(invalid("file is not shared"));
    };
    if name.is_empty() || name.len() > MAX_CONTROL - 18 {
        return Err(invalid("unsupported shared filename"));
    }
    let mut reply = hash.to_vec();
    reply.extend((name.len() as u16).to_le_bytes());
    reply.extend(name.as_bytes());
    send(stream, NAME_ANSWER, reply).await?;
    let mut start = read_limited(stream, 16).await?;
    if start.protocol == PROTOCOL_EDONKEY && start.opcode == SET_FILE && start.payload == hash {
        let mut body = hash.to_vec();
        body.extend(0_u64.to_le_bytes()); // Only complete, indexed files are shared.
        send(stream, FILE_STATUS, body).await?;
        start = read_limited(stream, 16).await?;
    }
    let mut allow_hashes = true;
    let mut allow_sources = local.source_exchange && caps.sx1_v3;
    while start.payload == hash {
        match (start.protocol, start.opcode) {
            (PROTOCOL_EDONKEY, HASHSET_REQUEST) if allow_hashes => {
                allow_hashes = false;
                let parts = uploads
                    .part_hashes(&hash)
                    .await
                    .ok_or_else(|| invalid("no indexed hashset"))?;
                send(stream, HASHSET_ANSWER, hashes::encode(hash, &parts)).await?;
            }
            (PROTOCOL_EMULE, sources::REQUEST) if allow_sources => {
                // No redistributable sources. Like iMule with an empty list,
                // continue without sending a peer list or exposing callers.
                allow_sources = false;
            }
            _ => break,
        }
        start = read_limited(stream, 16).await?;
    }
    if start.protocol != PROTOCOL_EDONKEY || start.opcode != START_UPLOAD || start.payload != hash {
        return Err(invalid("expected upload start for selected file"));
    }
    Ok(hash)
}

pub(crate) async fn grant_upload<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    uploads: &UploadService,
    peer: Option<&str>,
    hash: Ed2kFileHash,
) -> Result<crate::upload::queue::Ticket> {
    let mut ticket = uploads
        .enqueue(peer, hash)
        .ok_or_else(|| invalid("duplicate or full upload queue"))?;
    loop {
        let rank = ticket.rank();
        if rank == 0 {
            send(stream, ACCEPT_UPLOAD, Vec::new()).await?;
            return Ok(ticket);
        }
        let mut body = vec![0; 12];
        body[..2].copy_from_slice(&rank.to_le_bytes());
        if let Err(err) = write_packet(
            stream,
            &TransferPacket::new(PROTOCOL_EMULE, QUEUE_RANKING, body)?,
        )
        .await
        {
            ticket.disconnected();
            return Err(err);
        }
        // Until acceptance the peer may disconnect or cancel, but it
        // cannot send blocks. Dropping the ticket removes it from the FIFO.
        tokio::select! {
            biased;
            result = stream.read_u8() => {
                if let Err(err)=result {
                    ticket.disconnected();
                    return Err(err.into());
                }
                return Err(invalid("peer cancelled or sent early data"));
            },
            _ = ticket.changed() => {}
        }
    }
}

pub(crate) async fn next_request<S: AsyncRead + Unpin>(
    stream: &mut S,
    hash: Ed2kFileHash,
) -> Result<Option<protocol::RequestPartsPayload>> {
    let packet = read_limited(stream, 64).await?;
    if packet.protocol != PROTOCOL_EDONKEY {
        return Err(TransferError::UnsupportedProtocol(packet.protocol));
    }
    if packet.opcode == CANCEL && packet.payload.is_empty() {
        return Ok(None);
    }
    if packet.opcode != protocol::OP_REQUESTPARTS {
        return Err(TransferError::UnexpectedOpcode(packet.opcode));
    }
    let request = protocol::decode_requestparts_payload(&packet.payload)?;
    if request.file_hash != hash || request.blocks.is_empty() {
        return Err(invalid("invalid request for selected file"));
    }
    Ok(Some(request))
}

pub(crate) async fn send_block<S: AsyncWrite + Unpin>(
    stream: &mut S,
    hash: Ed2kFileHash,
    block: BlockRange,
    data: &[u8],
) -> Result<()> {
    let (_, len) = protocol::checked_block_range(block.start, block.end)?;
    if data.len() != len {
        return Err(invalid("shared block length mismatch"));
    }
    // Match iMule's roughly 10 KiB chunks, folding the remainder into
    // the last fragment so it never becomes a tiny extra packet.
    let chunks = (len / 10240).max(1);
    let step = len / chunks;
    for index in 0..chunks {
        let offset = index * step;
        let end = if index + 1 == chunks {
            len
        } else {
            offset + step
        };
        let payload = protocol::encode_sendingpart_payload(
            hash,
            block.start + offset as u64,
            block.start + end as u64,
            &data[offset..end],
        )?;
        send(stream, protocol::OP_SENDINGPART, payload).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
