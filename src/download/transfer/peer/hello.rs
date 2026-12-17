//! iMule 2.3.x BaseClient greetings omit the clearnet ID, port and server.
//! The user hash is a stable public identifier, never authentication.
use super::{HELLO, HELLO_ANSWER, Result, invalid};
use crate::kad::{md4, wire::I2P_DEST_LEN};

const NAME: u8 = 16;
const VERSION: u8 = 17;
const COMPAT: u8 = 19;
const OPTIONS: u8 = 20;
const CLIENT: u8 = 21;
const OPTIONS2: u8 = 23;
const UDP_DEST: u8 = 25;
const EDONKEY_VERSION: u8 = 0x3c;
const REQUIRES_CRYPT: u32 = 1 << 9;
const LARGE_FILES: u32 = 1 << 4;

#[derive(Clone, Copy)]
pub(crate) struct Identity {
    user: [u8; 16],
    pub(crate) source_exchange: bool,
    udp: [u8; I2P_DEST_LEN],
}

impl Identity {
    pub(crate) fn new(stream: &[u8; I2P_DEST_LEN], udp: [u8; I2P_DEST_LEN]) -> Self {
        Self {
            user: md4::digest(stream),
            source_exchange: false,
            udp,
        }
    }

    pub(crate) fn is_local(&self, dest: &[u8; I2P_DEST_LEN]) -> bool {
        dest == &self.udp || md4::digest(dest) == self.user
    }

    pub(super) fn encode(&self, opcode: u8) -> Result<Vec<u8>> {
        if self.udp[384..] != [0; 3] {
            return Err(invalid("iMule requires a null destination certificate"));
        }
        let mut out = Vec::with_capacity(460);
        if opcode == HELLO {
            out.push(16);
        }
        out.extend(self.user);
        out.extend(7u32.to_le_bytes());
        out.extend([0x99, NAME]);
        out.extend(b"rust-mule");
        out.extend([0x89, VERSION, EDONKEY_VERSION, 0xa7, UDP_DEST]);
        out.extend(self.udp);
        // SO_UNKNOWN, Unicode, receive compressed data, no share browsing.
        // No secure ident, multipacket, extended requests or crypt layer.
        let sx = if self.source_exchange { 3 << 12 } else { 0 };
        for (id, value) in [
            (CLIENT, 0x3600_0000_u32),
            (OPTIONS, (1 << 28) | (1 << 20) | (1 << 2) | sx),
            (OPTIONS2, LARGE_FILES | 8),
            (COMPAT, 0),
        ] {
            out.extend([0x83, id]);
            out.extend(value.to_le_bytes());
        }
        Ok(out)
    }
}

fn take<'a>(bytes: &mut &'a [u8], len: usize) -> Result<&'a [u8]> {
    bytes
        .split_off(..len)
        .ok_or_else(|| invalid("truncated peer greeting"))
}

fn int(bytes: &mut &[u8], len: usize) -> Result<u32> {
    let mut value = [0; 4];
    value[..len].copy_from_slice(take(bytes, len)?);
    Ok(u32::from_le_bytes(value))
}

pub(super) struct Capabilities {
    pub sx1_v3: bool,
}

pub(super) fn validate(opcode: u8, mut input: &[u8]) -> Result<Capabilities> {
    let mut sx1_v3 = false;
    match opcode {
        HELLO if take(&mut input, 1)? == [16] => (),
        HELLO_ANSWER => (),
        _ => return Err(invalid("invalid greeting or user hash length")),
    }
    if take(&mut input, 16)? == [0; 16] {
        return Err(invalid("empty peer user hash"));
    }
    let count = int(&mut input, 4)?;
    if count > 32 {
        return Err(invalid("too many greeting tags"));
    }
    let mut seen = [false; 256];
    for _ in 0..count {
        let kind = take(&mut input, 1)?[0];
        if kind & 0x80 == 0 && int(&mut input, 2)? != 1 {
            return Err(invalid("unsupported greeting tag name"));
        }
        let id = take(&mut input, 1)?[0];
        if std::mem::replace(&mut seen[id as usize], true) {
            return Err(invalid("duplicate greeting tag"));
        }
        let number = match kind & 0x7f {
            3 => Some(int(&mut input, 4)?),
            8 => Some(int(&mut input, 2)?),
            9 => Some(int(&mut input, 1)?),
            2 => {
                let n = int(&mut input, 2)?;
                take(&mut input, n as usize)?;
                None
            }
            tag @ 0x11..=0x20 => {
                take(&mut input, (tag - 0x10) as usize)?;
                None
            }
            0x27 if id == UDP_DEST => {
                let dest = take(&mut input, I2P_DEST_LEN)?;
                if dest[384..] != [0; 3] {
                    return Err(invalid("invalid greeting destination"));
                }
                None
            }
            _ => return Err(invalid("unsupported greeting tag type")),
        };
        match id {
            UDP_DEST if kind & 0x7f != 0x27 => return Err(invalid("invalid UDP destination tag")),
            NAME if number.is_some() => return Err(invalid("invalid peer name")),
            VERSION if number != Some(EDONKEY_VERSION.into()) => {
                return Err(invalid("unsupported peer version"));
            }
            OPTIONS2 if number.is_some_and(|n| n & REQUIRES_CRYPT != 0) => {
                return Err(invalid("peer requires unsupported crypt layer"));
            }
            OPTIONS2 if number.is_none_or(|n| n & LARGE_FILES == 0) => {
                return Err(invalid("peer lacks 64-bit part support"));
            }
            CLIENT | COMPAT | OPTIONS if number.is_none() => {
                return Err(invalid("invalid peer capability"));
            }
            OPTIONS => sx1_v3 = number.is_some_and(|n| n >> 12 & 15 == 3),
            _ => (),
        }
    }
    if !input.is_empty()
        || [VERSION, CLIENT, OPTIONS2, UDP_DEST]
            .iter()
            .any(|&id| !seen[id as usize])
    {
        return Err(invalid("incomplete or trailing peer greeting"));
    }
    Ok(Capabilities { sx1_v3 })
}
