Status: ACTIVE
Last Reviewed: 2026-12-16

# Storage compatibility policy

## Decision

Rust-Mule should let a user stop either client, move a download to the other client and resume it without losing verified bytes. The design has two modes. Each data directory has one authoritative store and one writer at a time. Stop the current client before a handoff.

| Mode | Authoritative metadata | Implementation status |
| --- | --- | --- |
| Native (default) | Rust-Mule records in a dedicated directory | JSON today. SQLite is the proposed replacement. |
| iMule compatibility | Binary iMule metadata next to the original payloads | Normal metadata readers and writers exist in memory. The download service cannot select this mode yet. |

Both modes use the same byte offsets in the raw `.part` payload. A fully allocated file can still be missing every byte. The download engine must use gaps and verification results to decide what is available. A second writable metadata copy could silently lose progress after an interruption.

## What works today

The native service still reads existing JSON. Before recovery, replacement or removal it checks part metadata, backups and temporary files. Foreign metadata keeps that slot out of the native queue. A legacy `known.met` stays in place. In that case the native service uses `known.met.json` for its own records. Startup alone creates no index. Native JSON corruption recovery remains separate.

The Rust module `download::legacy` accepts byte slices and produces bytes. It performs no path selection, file replacement, migration or network access.

- `decode_part` and `encode_part` support normal 0xE0 and large 0xE2 records. The large-file threshold is strictly above 4,290,048,000 bytes.
- `KnownMet::decode` and `KnownMet::encode` handle 0x0E and 0x0F lists. Duplicate records retain their order.
- `Record::set_missing_ranges` takes inclusive Rust byte ranges. It preserves non-gap tag bytes and writes exclusive end offsets. An edit that cannot fit the tag count fails without changing the record.
- Readers check tag lengths, counts, gaps and supplied eD2k part hashsets. A partial download may lack a hashset. A matching hashset alone does not verify payload bytes.
- Limits are 64 MiB per metadata input or output and 100,000 known records. Unknown tag IDs with supported encodings survive round trips. Unsupported layouts or types, invalid names and inconsistent records return an error. Decoded filenames are untrusted.

## Before enabling compatibility mode

Keep existing iMule directories separate. Test on disposable copies first.

1. Read the primary and backup independently. Select a validated copy, check the real payload length and rehash completed parts. Preserve sidecars, unsupported data and the last good backup. Never convert originals in place.
2. Add explicit mode selection, exclusive directory ownership and recoverable writes. Keep native and compatibility data in separate directories. Require an explicit transfer between them.
3. Test interrupted saves, corrupt parts, split and hybrid metadata, seed files and AICH recovery. Demonstrate handoff in both directions with iMule 2.3.1.5 and 2.3.3.4 and compare final hashes and bytes.

See the [compatibility review](../20_protocol/IMULE_COMPATIBILITY_REVIEW.md) for reference layouts and outstanding tests.
