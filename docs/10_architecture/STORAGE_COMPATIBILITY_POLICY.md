Status: ACTIVE
Last Reviewed: 2026-12-16

# Storage compatibility policy

## Decision

Rust-Mule should let a user stop either client, move a download to the other client and resume it without losing verified bytes. The design has two modes. Each data directory has one authoritative store and one writer at a time. Stop the current client before a handoff.

| Mode | Authoritative metadata | Implementation status |
| --- | --- | --- |
| Native (default) | Rust-Mule records in a dedicated directory | JSON today. SQLite is the proposed replacement. |
| iMule compatibility | Binary iMule metadata beside staged payloads | Opt-in download service for disposable copies. Live handoff remains unverified. |

Both modes use the same byte offsets in the raw `.part` payload. A fully allocated file can still be missing every byte. The download engine must use gaps and verification results to decide what is available. A second writable metadata copy could silently lose progress after an interruption.

## What works today

The native service still reads existing JSON. Before recovery, replacement or removal it checks part metadata, backups and temporary files. Foreign metadata keeps that slot out of the native queue. A legacy `known.met` stays in place. In that case the native service uses `known.met.json` for its own records. Startup alone creates no index. Native JSON corruption recovery remains separate.

The binary codecs in `download::legacy` operate on byte slices. The read-only recovery API checks a numbered metadata pair and its payload. Only the separate `LegacyWorkspace` writer persists repairs to a staged copy. Neither tool contacts the network.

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

## Stage and repair disposable copies

Stop both clients first. Choose a **new directory outside every input directory**, under a private parent that already exists. Use a local filesystem with working file locks and atomic rename. Allow space for the copied bytes and temporary files. Sparse payloads can occupy more space after copying.

```sh
cargo run --locked --bin imule_part_recover -- stage /work/trial /source/001.part.met /source/002.part.met.bak
cargo run --locked --bin imule_part_inspect -- /work/trial/001.part.met
cargo run --locked --bin imule_part_recover -- repair /work/trial
```

- `stage` accepts one or more numbered primary or backup paths with distinct slots. It always evaluates the primary first. The tool creates independent copies of payloads and optional `.part.met.seeds` files. It copies only the declared payload length when there is excess data, leaves short payloads short and creates an empty payload if missing. It verifies the copied bytes, updates the modification time field and initializes both metadata files from the corrected record.
- Source files stay in place. The tool never uses tag values as paths. It rejects unsafe filename tags, unsupported layouts and symlinks at input file paths. Transient saves, unrelated sidecars and known-file databases stay in the source directory. Seeds are copied as opaque bytes. Use trusted paths and keep the workspace private.
- A successful stage prints the slot list. The final rename publishes `.rust-mule-recovery.json` with each slot's eD2k ID and size. An interrupted stage can leave an incomplete directory. Keep it separate and retry with a fresh destination. Never create or edit a marker manually.
- `repair` accepts only a staged directory. It rechecks all listed slots, reports each result as JSON Lines and stops on the first failure. Each slot commits independently. A failed later slot does not undo earlier commits. Recheck the directory with the inspector before retrying. A successful command can still report missing data. Repair never fills existing gaps from file length alone.
- Rust callers use `LegacyWorkspace::stage`, `LegacyWorkspace::open` and `repair`. Hold the workspace for the entire write session. These operations perform blocking disk I/O and hashing. They do not enroll a download in the native service or publish completed files.

### Ownership and interrupted saves

The writer holds an exclusive OS lock on `rust-mule.lock` until the workspace drops or its process exits. The native app shares the lock and refuses marked recovery directories. Keep the lock file in place. The lock is advisory and cannot keep a separate iMule process or other tools from modifying the directory. Do not change files or paths while a writer is active.

Each new metadata image must encode and decode successfully. The writer creates a unique temporary sibling, writes and syncs it, then renames it over the destination. Unix builds also sync the parent directory after rename. Windows builds sync the file and use rename without a separate directory flush. Leftover temporary files are never selected as input.

For a changed primary, the previous validated primary is saved to `.bak` before the new primary is installed. The primary remains readable throughout. Recovery from a damaged or missing primary preserves the good backup. The same protection applies when the backup holds the only validated hashset. An unchanged primary keeps a valid backup and regenerates a missing or corrupt one. The two renames are separate commit points. If interrupted between them, reopen and run repair again.

## Resume staged downloads

The default is `download_storage = "native"`. To test the iMule mode, stop both clients. Use a private data directory and stage a **new** `imule` subdirectory. Keep the original files elsewhere. For example, with an existing `/work/trial` data directory, run the following command.

```sh
cargo run --locked --bin imule_part_recover -- stage /work/trial/imule /source/001.part.met
```

Set these keys in the existing section of the application configuration and restart Rust-Mule.

```toml
[general]
data_dir = "/work/trial"
download_storage = "imule"
```

The service holds the workspace lock until shutdown, even with an empty queue. It rechecks each manifest slot and rejects ambiguous numeric slot names such as `1` and `001` together. Slot numbers must be 1 through 65535. A missing, busy or invalid workspace fails startup. There is no automatic fallback. The service leaves the native queue and its known-file index alone. Switch back to `native` with the application stopped.

- Only previously staged slots can run. Pause and resume persist the status tag. Create, cancel and delete are unavailable in this mode. Keep both clients from writing the same files at once.
- For staged files of at least one full part, the transfer session asks for missing part hashes before requesting blocks. The service verifies the count and root, rechecks completed parts, then commits the validated hashes and repaired gap map together. A malformed answer stops the session. An existing validated hashset survives restart.
- A reservation remains a gap on disk. Only a matching live peer lease with actual payload bytes can advance the download. The writer syncs the payload, checks newly completed parts when hashes are available, updates the gaps and transferred byte count, then rotates the metadata. A failed check reopens damaged ranges. After a crash, a block without committed metadata can be requested again.
- Completion checks the length and eD2k ID of the staged file and an independent copy before publishing it under `data_dir/incoming`. A conflicting file gets to keep its name. Publication requires hard link support in the incoming directory. The temporary copy disappears after publication. Keep enough free space for the staged payload and the output. On non-Unix systems allow space for an additional temporary payload copy during startup.
- The service retains the staged files and records completed IDs and sizes in the workspace's binary `known.met`. If interrupted after publishing, it can verify the existing output and finish recording it on restart. A verified slot already recorded there stays out of the queue even if its output was subsequently moved. An invalid index stops startup. Keep the workspace index separate from any original known-file database.

## Remaining interoperability checks

Test handoff and recovery in both directions with iMule 2.3.1.5 and 2.3.3.4. The storage tests include a multipart exchange between two Rust-Mule peers over an in-memory stream. Live iMule transfer tests, split and hybrid records, seed interpretation and AICH recovery remain open.

See the [compatibility review](../20_protocol/IMULE_COMPATIBILITY_REVIEW.md) for reference layouts and outstanding tests.
