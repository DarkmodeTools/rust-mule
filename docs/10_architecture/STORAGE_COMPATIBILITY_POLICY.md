Status: ACTIVE
Last Reviewed: 2026-12-16

# Storage compatibility policy

## Decision

Rust-Mule should let a user stop either client, move a download to the other client and resume it without losing verified bytes. The design has two modes. Each data directory has one authoritative store and one writer at a time. Stop the current client before a handoff.

| Mode | Authoritative metadata | Implementation status |
| --- | --- | --- |
| Native (default) | Rust-Mule records in a dedicated directory | JSON today. SQLite is the proposed replacement. |
| iMule compatibility | Binary iMule metadata next to the original payloads | Read-only recovery and in-memory encoding are available. The download service cannot select this mode yet. |

Both modes use the same byte offsets in the raw `.part` payload. A fully allocated file can still be missing every byte. The download engine must use gaps and verification results to decide what is available. A second writable metadata copy could silently lose progress after an interruption.

## What works today

The native service still reads existing JSON. Before recovery, replacement or removal it checks part metadata, backups and temporary files. Foreign metadata keeps that slot out of the native queue. A legacy `known.met` stays in place. In that case the native service uses `known.met.json` for its own records. Startup alone creates no index. Native JSON corruption recovery remains separate.

The binary codecs in `download::legacy` operate on byte slices. The separate recovery API reads a numbered metadata pair and its payload. Neither writes files or contacts the network.

- `decode_part` and `encode_part` support normal 0xE0 and large 0xE2 records. The large-file threshold is strictly above 4,290,048,000 bytes.
- `KnownMet::decode` and `KnownMet::encode` handle 0x0E and 0x0F lists. Duplicate records retain their order.
- `Record::set_missing_ranges` takes inclusive Rust byte ranges. It preserves non-gap tag bytes and writes exclusive end offsets. An edit that cannot fit the tag count fails without changing the record.
- Readers check tag lengths, counts, gaps and supplied eD2k part hashsets. A partial download may lack a hashset. A matching hashset alone does not verify payload bytes.
- Limits are 64 MiB per metadata input or output and 100,000 known records. Unknown tag IDs with supported encodings survive round trips. Unsupported layouts or types, invalid names and inconsistent records return an error. Decoded filenames are untrusted.

## Inspect a stopped download

Use disposable copies of the numbered files from a stopped client. Keep their original names together. Run the inspector from the repository root.

```sh
cargo run --locked --bin imule_part_inspect -- /path/to/copy/001.part.met
```

Pass one or more numbered `.part.met` or `.part.met.bak` paths. Each output line is a JSON object. A nonzero exit means an inspection failed. A successful inspection can still find missing or damaged data. Check `complete_and_verified` for the result.

1. `download::legacy::recover_part` checks both copies. A valid primary owns the gap map regardless of timestamps. A missing or corrupt primary can fall back to a valid `.bak`. An unsupported split or hybrid layout, an unsupported tag encoding or a native JSON primary blocks fallback. A backup may supply missing part hashes only when the file ID and size match and the hashset validates. The inspector refuses symbolic links and special files at the three input paths.
2. The payload path comes from the numbered slot. Missing payloads have zero available bytes. A short payload adds a missing tail to the existing inclusive ranges. A longer payload reports `excess_bytes` and cannot be marked complete. Trim only a working copy before rechecking. Preallocation never clears a gap.
3. Only whole data parts outside gaps are checked. The last part may be shorter than 9,728,000 bytes. An exact multiple has an extra empty digest in the hashset, with no corresponding payload range. A digest mismatch reopens that part. A read error stops inspection.
4. `available_bytes` counts bytes outside the corrected gaps. `verification.verified_bytes` counts bytes whose digests matched. Part indices are zero-based. For incomplete multipart files without hashes, complete parts are listed in `unchecked_parts`. For a gapless file without hashes, a whole-file eD2k mismatch reopens the entire file because the damaged part cannot be identified.

The returned record contains the reconciled gaps in memory. If those gaps exceed the tag limit, inspection fails without dropping any gap from the original. The inspector never rewrites metadata, truncates payloads, changes seeds or imports a download into the native queue. Keep both clients stopped during inspection. This API uses blocking I/O and hashing, so asynchronous callers should run it on a blocking worker.

## Before enabling compatibility mode

1. Stage recovery in a separate directory, retain the last good backup and verify the final eD2k ID again before publication.
2. Add explicit mode selection, exclusive directory ownership and recoverable writes. Keep native and compatibility data in separate directories. Require an explicit transfer between them.
3. Test interrupted saves, corrupt parts, split and hybrid metadata, seed files and AICH recovery. Demonstrate handoff in both directions with iMule 2.3.1.5 and 2.3.3.4 and compare final hashes and bytes.

See the [compatibility review](../20_protocol/IMULE_COMPATIBILITY_REVIEW.md) for reference layouts and outstanding tests.
