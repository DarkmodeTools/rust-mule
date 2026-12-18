//! eD2k file IDs used for source discovery and download verification.
//! MD4 is a legacy interoperability checksum, never a proof of authorship.

use crate::kad::md4::Md4;
use std::io::{self, Read};

pub(crate) const PART_SIZE: usize = 9_728_000;

/// Both iMule readers consume a u64 count but store it in a u16.
/// A complete multiple includes the trailing empty digest.
pub(crate) fn part_count(size: u64) -> Option<usize> {
    let full = size / PART_SIZE as u64;
    if full == 0 {
        return Some(0);
    }
    u16::try_from(full + 1).ok().map(usize::from)
}

pub(crate) fn valid_parts(id: [u8; 16], size: u64, parts: &[[u8; 16]]) -> bool {
    use crate::kad::md4::digest;
    part_count(size) == Some(parts.len())
        && (parts.is_empty()
            || ((!size.is_multiple_of(PART_SIZE as u64) || parts.last() == Some(&digest(&[])))
                && digest(parts.as_flattened()) == id))
}

/// Hash a stream with bounded memory, including the trailing empty part for
/// exact multiples of PART_SIZE. A shorter single part uses its own digest.
pub fn file_id(input: impl Read) -> io::Result<[u8; 16]> {
    file_id_with_parts(input, |_| {})
}

pub(crate) fn file_id_with_parts(
    mut input: impl Read,
    mut on_part: impl FnMut([u8; 16]),
) -> io::Result<[u8; 16]> {
    let mut buf = [0u8; 8192];
    let mut root = Md4::new();
    let mut part = Md4::new();
    let mut remaining = PART_SIZE;
    let mut multipart = false;
    loop {
        let limit = remaining.min(buf.len());
        match input.read(&mut buf[..limit]) {
            Ok(0) => {
                let last = part.finalize();
                if !multipart {
                    return Ok(last);
                }
                on_part(last);
                root.update(&last);
                return Ok(root.finalize());
            }
            Ok(n) => {
                part.update(&buf[..n]);
                remaining -= n;
                if remaining == 0 {
                    let digest = part.finalize();
                    on_part(digest);
                    root.update(&digest);
                    multipart = true;
                    remaining = PART_SIZE;
                    part = Md4::new();
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kad::KadId;

    #[test]
    fn file_id_matches_independent_part_vectors() {
        // Repeated ASCII A, part and root digests computed with OpenSSL.
        for (len, expected) in [
            (PART_SIZE - 1, "035b48ecd8ac74c483c1c9d884325d37"),
            (PART_SIZE, "553448e7dfe70d532ed2bc16228b3b6a"),
            (PART_SIZE + 1, "4dbdab83bdfecd062ca074ecf9d32e5f"),
            (2 * PART_SIZE, "a7eb864bf78a5d187deee60c5cfb0fe9"),
        ] {
            let id = file_id(io::repeat(b'A').take(len as u64)).unwrap();
            assert_eq!(KadId(id).to_hex_lower(), expected, "length {len}");
        }
    }
}
