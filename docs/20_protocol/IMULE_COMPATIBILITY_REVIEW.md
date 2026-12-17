# Rust-Mule and iMule compatibility review

**Review date** — 16 December 2026

**Recommendation at review time** — Keep [PR #77](https://github.com/DarkmodeTools/rust-mule/pull/77) open for the KAD corrections below.

At the reviewed commit, Rust-Mule handled a SAM 3.0 stream accept and a datagram exchange on loopback. It then sent a block request on a new stream. Both iMule versions require a peer greeting first. KAD also advertised inconsistent capabilities and lost valid search results. Neither client could read the other’s incomplete download metadata.

**Keep existing iMule directories separate.** At the reviewed revision, Rust-Mule skipped binary part metadata and could rename a valid binary `known.met` to `known.met.corrupt.<timestamp>`. Both behaviors were reproduced with disposable files. The rename preserves bytes but removes the file from the path iMule expects. No personal data files were used.

**Implementation update** — PR #77 merged after CI passed. The loopback 12+1 search recovered all 13 sources with one match and zero unmatched replies. The previous result was 12 sources with one unmatched reply. The [storage policy](../10_architecture/STORAGE_COMPATIBILITY_POLICY.md) describes native file protection and opt-in resume of staged binary downloads. Cross-client resume still needs verification.

## Work checklist

The numbers refer to the findings below. The first group concerns the KAD changes in PR #77. The remaining groups cover the broader compatibility goal.

### KAD changes in PR #77

- [x] Limit each complete KAD datagram to 10,240 bytes or the smaller local limit. Test 12 and 13 source records with and without obfuscation (1).
- [x] Accept and emit multiple result packets for one query. Recover all 13 distinct sources in the 12+1 example and reject duplicates, unrelated replies and expired responses (2).
- [x] Advertise the stream destination in bootstrap replies. Check HELLO version, ACK identity and receiver key together. Exclude unverified contacts from ordinary referrals (3–4).
- [ ] Repeat the loopback baseline comparison on live I2P with `scripts/test/kad_phase0_baseline.sh`. Record overdue, matched, unmatched and expired request counts and explain any drift.

### Protect and resume existing downloads

- [x] Check for foreign metadata before native writes or quarantine. Verify that startup leaves binary originals byte-identical (9).
- [x] Round-trip normal binary part and known records in memory. Preserve supported tags when editing gaps (9).
- [x] Recover a primary or backup on copies, reconcile the payload length and preserve original metadata, payloads and seeds (9).
- [x] Validate supplied hashsets and reopen damaged completed parts during [read-only inspection](../10_architecture/STORAGE_COMPATIBILITY_POLICY.md#inspect-a-stopped-download) (10).
- [x] [Stage writable recovery on disposable copies](../10_architecture/STORAGE_COMPATIBILITY_POLICY.md#stage-and-repair-disposable-copies) with exclusive writer ownership, atomic metadata replacement, backup rotation and opaque seed preservation (9).
- [x] Connect [staged legacy storage](../10_architecture/STORAGE_COMPATIBILITY_POLICY.md#resume-staged-downloads) to the download engine. Verify the final eD2k ID before publishing resumed downloads (9–10).
- [ ] Test handoff in both directions with stopped copies from each reference client (9–10).
- [ ] Read versioned nodes files and bootstrap variants from both clients. Retain v2 round-trip coverage (11).

### Complete peer transfers and mixed-client testing

- [x] Exchange peer greetings, file selection, multipart status and upload acceptance on one bounded stream (7).
- [x] Split outbound data and assemble plain and compressed blocks within the active reservation. Exercise interrupted transfers and retry on a fresh stream (8).
- [x] Request and verify missing part hashes for staged downloads. Serve indexed hashsets and exercise queue ranking, promotion and reconnects (7–8).
- [x] Negotiate opt-in SX1 v3 discovery and validate plain and packed source answers with byte fixtures (7).
- [ ] Verify both transfer directions and longer queue waits with each reference client on live I2P (7–8).
- [ ] Check search restrictions, size filtering, notes and publication metadata in both directions (5).
- [ ] Test both SAM reliability settings and recovery after an extended bridge outage with each iMule version (6).

## Scope and confidence

| Source | Snapshot | Evidence |
|---|---|---|
| iMule A | `source_ref/iMule-2.3.1.5-src/src/` | C++ readers, writers, session and routing logic |
| iMule B | `source_ref/imule-2.3.3.4/src/` | Same paths checked independently |
| Rust-Mule [main](https://github.com/DarkmodeTools/rust-mule/tree/d440208fc7c38958536959967c25745d14679777) | `d440208` | Source review and comparison with the PR |
| Rust-Mule [PR #77](https://github.com/DarkmodeTools/rust-mule/pull/77) | [97998c4](https://github.com/DarkmodeTools/rust-mule/tree/97998c44b26fc93ed2558a950bb1db7bf6b92b18) | Source review, offline build, loopback and synthetic fixtures in a separate snapshot |

This review assumes that full compatibility includes two-way peer interoperability and the ability to suspend a download in either client and resume it in the other, one client at a time. The reviewed [storage policy](https://github.com/DarkmodeTools/rust-mule/blob/97998c44b26fc93ed2558a950bb1db7bf6b92b18/docs/10_architecture/STORAGE_COMPATIBILITY_POLICY.md) permits Rust-native metadata. Cross-client resume makes the binary formats a specific requirement. Keep internal Rust types and add a tested format boundary.

**Measured on the PR** — 27 existing SAM tests and the eD2k boundary test passed. Of 19 additional targeted checks, five controls passed and 14 expectations failed on two runs. The checks deliberately target likely gaps. Several cover variants of the same problem. These counts do not measure a compatibility percentage. The targeted checks used a separate test harness. The examples below describe the inputs and observed results.

**Limits** — Neither C++ client was built or run. The fixtures follow source layouts and use synthetic identities. No live router, public network, real download or captured client directory was used. A simulated bridge cannot establish real tunnel behavior, restart reliability or full client compatibility. Source locations below use A/B line numbers in that order. Rust locations refer to the PR unless marked main. `Listener` means `kademlia/net/KademliaUDPListener.cpp`, and `Indexed` means `kademlia/kademlia/Indexed.cpp`.

## What changed between main and the PR

| Area | Main | PR #77 | Remaining work |
|---|---|---|---|
| SAM accept and cancellation | Looks for the peer in the status line. Partial datagram reads can be lost on cancellation. | Waits for the separate peer line, keeps buffered payload bytes and partial frames. | Test real SAM versions and restarts. |
| File integrity | Whole-file MD4 for shares. Completion can rename or copy before validating the final ID. | Streaming eD2k ID, size and hash verification, refusal of stale or unsolicited writes. | Keep these safeguards while accepting legitimate fragments and checking per-part hashes. |
| KAD | One request consumed per reply. Up to 64 rows selected without a final peer byte budget. | Better correlation by peer, family and target. Limits by bytes, preserves route ownership and bounds outstanding lookups. | Respect the receiver's limit and complete multi-packet searches. |
| Peer handshake and disk state | Direct block exchange and JSON metadata. | Same fundamental formats and sequence. | Separate transfer-session and storage changes. |

Main evidence — `src/i2p/sam/client.rs:374–399`, `datagram_tcp.rs:161–249`, `src/share.rs:423–428`, `src/download/service.rs:1688–1723`, `src/kad/service.rs:1674–1718`, `service/inbound.rs:980–1087`.

## SAM and KAD

### 1. KAD replies can exceed the iMule receive buffer

**HIGH · protocol · reproduced · address in PR #77**

Both iMule versions set `SAM_DGRAM_PAYLOAD_MAX` to 10 × 1024 bytes. The larger 31 KiB definition is commented out. Both use that smaller buffer for reception. The PR has a 31,744-byte SAM guard and KAD reply budgets of 11,000 bytes via TCP and 8,192 via UDP forwarding. Thirteen source records produced **10,410 bytes plain and 10,426 obfuscated**, exceeding the iMule buffer by 170 and 186 bytes respectively. This is a receiver compatibility issue even when the local bridge accepts the send.

- **Evidence** — A/B `libs/i2p/CSamDefines.h:21–22`, `CSamSession.cpp:568/581`, `MuleUDPSocket.cpp:202–227/212–237`, `libs/i2p/wxI2PDatagramSocket.cpp:240–243/247–249`. Rust `src/i2p/sam/kad_socket.rs:18–25`, `datagram.rs:9`, `src/kad/wire.rs:922–980,1622–1644`.
- **Change and verify** — Limit the complete peer datagram to 10,240 bytes or the smaller local limit. Count protocol and obfuscation overhead. Split before an entry would overflow. Check all send paths, including publish batches. Test 12 and 13 sources, long filenames, contact lists, plain and obfuscated modes. Keep the smaller UDP forwarding budget. The current 13-row test encodes the wrong peer limit.

### 2. The second datagram of a search is discarded

**MEDIUM · protocol · reproduced · address in PR #77**

Both versions of `CIndexed::SendResults` can send multiple `SEARCH_RES` datagrams for a single query. Each repeats the sender ID, key and a per-packet row count. Rust removes the matching request after one packet. The loopback test sent 12 distinct sources followed by one more from the same peer for the same key. Rust retained **12 of 13**, recording one unmatched reply.

The reverse path also stops early. The PR sends one page per request. The normal Rust query callers send offset zero. The encoder test explicitly advances an offset in a loop, which the service does not do. A peer waiting for the next datagram can miss every later row.

- **Evidence** — A/B `Indexed:982–1045/1020–1082`. Rust `src/kad/service.rs:756,1102,1672–1704,2517,2577`, `src/kad/service/inbound.rs:901–1058`, `src/kad/wire.rs:938–964,1622–1644`.
- **Change and verify** — Keep one bounded response window per peer, request family and full key. Deduplicate rows, limit packets and total bytes, expire the window and count the logical lookup once. Keep one-shot matching for ordinary node replies. Send additional whole-record packets for an iMule query within the traffic limits. Exercise 12+1 rows, duplicates, empty results, wrong peers, reversed packets and expiry. Identical delayed retries remain ambiguous without a wire nonce.

### 3. HELLO and bootstrap advertise inconsistent identity information

**MEDIUM · protocol · reproduced · correct before peer trials**

Both clients populate their local contact with KAD version 8 and serialize that version in KAD2 HELLO. Rust sends **1** in HELLO requests and **8** in replies. The comment in `encode_kad2_hello_req` conflicts with both source trees. The version affects which search, publish, obfuscation and verification paths peers use. Rust also writes its datagram destination into the bootstrap response field where iMule expects the stream destination. The probe compared two deliberately distinct addresses. The normal Rust source publisher already uses the correct pair.

- **Evidence** — A/B `include/protocol/kad2/Constants.h:29`, `kademlia/routing/Contact.cpp:88–92,175–180/91–96,187–192`, `Listener:150,595,645/150,594,646`. Rust `src/kad/bootstrap.rs:173`, `src/kad/service.rs:845–851,1420,2362,2458`, `src/kad/service/inbound.rs:210,297–307`, `src/app.rs:238–255,524–525`.
- **Change and verify** — Use the stream destination in bootstrap responses. Check both HELLO directions and align the advertised version with completed version-8 handling. Verify the challenge and ACK sequence before relying on the higher version. Keep the two destination identities distinct throughout.

### 4. Contact selection and verification differ

**MEDIUM · protocol · referral reproduced, ACK behavior reviewed in source**

iMule selects eligible contacts by contact type and verified status for ordinary node replies. Rust `closest_to` filters version and requester hash and sorts by XOR distance. A synthetic unverified contact appeared in a KAD2 node reply. Both references also require a valid receiver key and verify the echoed node ID against the destination before accepting a HELLO ACK. Rust checks minimum length and pending destination, then refreshes the sender. The key still controls the verified flag. The ACK handler does not compare the echoed ID.

- **Evidence** — A/B `kademlia/routing/RoutingBin.cpp:183–199/185–200`, `Listener:758–770,896/759–771,889`. Rust `src/kad/routing.rs:292–332`, `src/kad/service/inbound.rs:66–71,290–306,390–399,433–440`.
- **Change and verify** — Separate candidates for probing from contacts eligible for referral. Validate the identity and receiver key before consuming ACK state. Test verified, unverified, moved and stale contacts and the explicit bootstrap exception. Preserve PR #77's atomic routing updates.
- **Behavior to measure** — Both references use K=10, alpha=3 and split routing zones. Rust also defaults to alpha=3, uses a global table and 128 distance buckets for activity, and bounds runtime entries. Compare reachable contacts, lookup latency and expiry under identical seeds. Matching internal data structures is unnecessary. See A/B `kademlia/kademlia/Defines.h:47–62`, `kademlia/routing/RoutingZone.cpp:419–427/423–431`, Rust `src/config.rs:123–140`, `src/kad/routing.rs:646–707`.

### 5. Search filters, metadata and notes are incomplete

**MEDIUM · protocol · source review**

Both iMule clients parse restrictive keyword expressions and apply file-size matching when both sizes are known. Rust reads the restrictive bit but does not evaluate the expression. The source handler logs the requested size and returns records that lack stored size information. iMule also publishes completion flags and connection options. The Rust minimum source tags omit these. The Rust wire constants for KAD2 notes exist without corresponding service handlers. Several older KAD1 request families are deliberately dropped.

- **Evidence** — A/B `Listener:1269–1299/1249–1279`, both `Listener:315–345`, `Indexed:906–925/909–932`, `kademlia/kademlia/Search.cpp:594–600/706–712`. Rust `src/kad/wire.rs:520–530,1033–1069`, `src/kad/service/inbound.rs:797–842,901–990,1268–1286`, `src/kad/service/types.rs:345–349`.
- **Change and verify** — Store known sizes and supported flags. Apply expression and size filters before returning hits. Do not claim connection features that are unavailable. Verify a restricted search, a conflicting size, unknown size, and notes publication and retrieval in both directions. Include Unicode, repeated keywords and punctuation. iMule checks UTF-8 length before lowercasing and allows duplicate handling by caller. Rust lowercases first, splits extra whitespace and always deduplicates.

### 6. SAM framing is close, while bridge behavior needs a live test

**MEDIUM · concurrency/async · two transcript controls passed, restart unverified**

Both references request exactly SAM 3.0 and use TCP-framed datagrams. They read a 516-character peer destination and a line feed after accept. Rust offers 3.0–3.3, defaults to TCP datagrams and supports optional UDP forwarding. PR #77 consumed a synthetic SAM 3.0 status, peer line and coalesced binary prefix without losing bytes. A separate datagram test preserved NUL, newline and non-UTF-8 bytes. Its configured local destinations must be 387 bytes. Both iMule readers additionally check the legacy null certificate. Preserve strict legacy validation at the iMule wire boundary.

**The reference versions differ.** A requests `i2cp.messageReliability=BestEffort` for both sessions. B uses `None` and comments on a router incompatibility. Rust currently follows A. This SAM option is local to the router. Its value alone does not demonstrate a peer failure.

Both iMule connection managers schedule a delayed restart after losing a server. Rust has recovery paths, but the KAD reconnect path can still propagate a failed fresh socket creation out of the service loop. UDP forwarding also relies on the control connection. A prolonged bridge outage needs a separate test.

- **Evidence** — A/B `libs/i2p/CSamSession.cpp:62,428–444,568–578/52,439–457,581–591`, `wxI2PSocketServer.cpp:345–351/343–349`, `CI2PAddress.h:24–29,207/24–29,215`, `I2PConnectionManager.cpp:388–417/384–412`. Rust `src/app.rs:604–629,865–958,1128–1144,1367–1383,1479–1485`, `src/i2p/sam/client.rs:182–187,384–434`, `datagram_tcp.rs:137–250`.
- **Verify** — Run both reference clients against a controlled bridge, with separate keys and private test data. Exercise both reliability options, SAM 3.0 and a later negotiated version, cancellation during a frame, delayed peer lines, bridge outage longer than the first retry, and recovery of both listener and search without manual intervention.

## File transfers over SAM streams

### Implementation update for findings 7 and 8

Rust-Mule now opens one file per SAM stream. The first message is HELLO (0x29), with a hash length of 16. HELLOANSWER (0x30) starts directly with the hash. Both use a 32-bit tag count. The user hash is a stable checksum of the public transfer destination. It provides no proof of identity. The peer advertises Unicode, compressed data reception, large files and KAD version 8. A required crypt layer, malformed greeting, unnegotiated packed header or bare block request stops the session. Older Rust-Mule builds that skip the greeting will need updating.

The client checks the filename reply against the selected file hash and never uses that name as a local path. For multipart files it checks the 64-bit part count and availability bitmap. Only upload acceptance starts the block phase. The server shares indexed complete files and binds subsequent requests to the selected hash.

**Hashset exchange.** A staged file of at least 9,728,000 bytes with no part hashes requests them using 0x35 before upload admission. The 0x36 answer carries the selected 16-byte ID, a little-endian 64-bit count and the ordered 16-byte hashes. The expected count comes from the file size. Reject counts that either reference client would truncate to 16 bits, mismatched roots and invalid empty trailing hashes at exact multiples. The service rechecks previously unchecked parts before atomically saving the hashes and corrected gaps. Native downloads continue to verify the final file ID. Serving a hashset uses the shared-file index. An old multipart cache entry without hashes or with inconsistent hashes is rebuilt on indexing.

**Optional source discovery.** Set `sam.peer_source_exchange = true` to advertise SX1 version 3 and allow outbound SAM connections to destinations learned from peers. It defaults to false. When KAD has one to three sources and the selected peer advertises version 3, Rust-Mule may request more sources for that file (0x4D) before requesting upload. An answer is optional. The client accepts a single matching 0x4E before admission, plain (0x04) or zlib-packed (0x03). The body is limited to 50,000 bytes. Packed output also cannot exceed ten times the compressed length plus 300 bytes.

After upload acceptance, keep up to 16 distinct hints per file in memory. Skip the answering destination, our own destinations and current KAD sources. Alternate with KAD and try each hint once. Hints expire after 30 minutes, cannot trigger another exchange and never enter the routing table. Track up to 128 files and wait 90 minutes between requests for a given file or destination while tracked. Removing the download or restarting clears its history. On upload, accept a negotiated request for the selected file without redistributing any destinations.

Both versions use `KnownFile.cpp` and `PartFile.cpp` to write a stream destination and user hash per v3 record. `Packet.cpp` keeps the opcode outside the compressed body. SX2 stays disabled because `DownloadClient.cpp` writes a 19-byte standalone request while `ClientTCPSocket.cpp` requires 16 bytes in that handler.

**Queue handling.** The client allows 15 seconds for connection and file negotiation, then a separate 120 seconds and at most 128 rank updates for admission. Up to four independent download sessions can make progress. The server sends a 12-byte 0x47 ranking packet with a one-based 16-bit rank and sends 0x38 when admitted. The first-in, first-out queue defaults to four active uploads, configurable with `sam.max_active_uploads`. The existing SAM stream limit covers active and waiting streams together. The queue allows at most 128 waiters.

When a waiting stream loses its transport, the same SAM destination can reclaim its relative place for the same file for 60 seconds. No slot is held offline. Active transfers keep their slots. Explicit cancellation, wait timeout and process restart discard the position. The service remembers at most 128 disconnected waiters in memory. These limits and ordering are Rust-Mule choices. The reference clients also use credit, priority and callback rules.

**Reference paths.** Both versions use `KnownFile.cpp` for part counts and hashset serialization, `DownloadClient.cpp` for requesting and checking answers, `UploadClient.cpp` for hashsets and ranks, and `UploadQueue.cpp` for admission and rejoining.

The client requests one block at a time, up to four per session. A response has a single deadline inside the lease. Plain fragments can arrive out of order. Matching overlaps count once and conflicting overlaps fail. Compressed packets keep the original start and repeat the total compressed byte count. Only a complete zlib stream matching a live lease and producing exactly the requested bytes can advance progress. The sender uses plain fragments of roughly 10 KiB.

These checks use Rust stream tests and byte fixtures based on both source versions. Exact queue scoring, callbacks, SX2, other packed envelopes, ED2Kv2 and live transfers remain open. The original findings below describe the reviewed snapshot.

### 7. The peer session starts at the wrong step

**MEDIUM · protocol · reproduced · blocks ordinary transfers**

The first application packet on a fresh outgoing Rust stream was `OP_REQUESTPARTS` (0x2B). Both C++ dispatchers reject a first packet other than `OP_HELLO` (0x29). Conversely, the Rust upload handler expects a request immediately and rejects an iMule greeting. Listening on SAM and successfully reading the peer destination only establish transport.

- **Evidence** — A/B `include/protocol/ed2k/Client2Client/TCP.h:31–33,64`, `ClientTCPSocket.cpp:313–345,599–720/299–330,584–709`. Rust `src/app.rs:792–826,978–1021`, `src/download/transfer.rs:87–90,176–201`.
- **Change and verify** — Implement the client greeting and answer with compatible capability tags, file and status requests, hashset exchange where needed, upload queue and acceptance, data, cancel and completion. Test each role against A and B. The existing Rust-to-Rust transfer tests exercise the same shortcut on both sides. Keep the standard three 64-bit starts followed by three exclusive ends, which passed the layout control. Exercise packed and optional ED2Kv2 forms only when supported and negotiated. Rust currently accepts header 0x03 without unpacking it in the transfer path, and excludes 0xF4/0xF5.

### 8. A block can span packets and the compressed length means something different

**MEDIUM · protocol · reproduced · blocks ordinary transfers**

A and B split a requested range across multiple packets. For a 65,536-byte request the first payload fragment is 10,922 bytes. The PR reads one response per request and requires the returned interval to equal the complete reservation. It rejected that fragment with “block is not leased by this peer”. On main the persistence call precedes that lease check. Keep the PR's check-before-write protection.

For compressed transfers, iMule writes the original block start and the total **compressed** byte count on each fragment. Rust interprets that count as the expected decompressed length. The 14-byte zlib fixture expanded correctly to 512 bytes in isolation, then failed through the transfer handler because it capped the output at 14.

- **Evidence** — A/B `UploadClient.cpp:289–325,335–372,832–862/292–328,335–376,836–862`, `DownloadClient.cpp:758–788,822–875/758–788,816–869`. Rust `src/download/protocol.rs:126–147,210–276`, `transfer.rs:176–194`, `service.rs:1242–1276,1406–1485`. Main `service.rs:1489`.
- **Change and verify** — Track accepted subranges within each active file, peer and lease. Require complete coverage and handle duplicates without double counting. Bound compressed input and cap decoded output by the authorized range. Complete the lease only when its data is complete. Test interleaving, retries, overlap, final short blocks and disconnects midway.
- **Timing concern** — Rust reserves up to four blocks with a common 15-second deadline before connecting. The connect and each read can independently wait 15 seconds. It ingests only after the batch returns. A valid slow batch can expire before its first write. Exercise slow peers and tie progress to receipt and validation. See `src/app.rs:646–650,716–760,801–826` and `src/download/service.rs:15,1201–1217,1260–1267`.

## Incomplete downloads and persistent files

### 9. Matching filenames conceal incompatible metadata

**HIGH · config/ops · reproduced · address before sharing any directories**

The raw `NNN.part` payload uses file offsets in both implementations. A preallocated file can have its final length while still missing every byte. The map of missing data and integrity state is essential. Rust serializes JSON even though its in-memory version is 0xE0. Its new file started with **0x7B** (an opening brace). Rust recovered zero jobs from a synthetic binary primary and matching backup. Its startup routine renamed a valid empty binary `known.met` containing `0E 00 00 00 00`.

| Item | iMule A and B | Rust-Mule behavior and consequence |
|---|---|---|
| `NNN.part` | Offset-based content, optional sparse allocation. A short file adds a missing tail. | Preallocated to the requested length. Preserve the bytes and reconcile against gaps, file length and part hashes. |
| `NNN.part.met` | Binary 0xE0 or 0xE2, with separate split and hybrid import paths. | JSON object. Both serialization and scanning need format detection. |
| `.part.met.bak` | Backup of a successfully saved metadata file. Primary load failure triggers fallback. A transient `.backup` is also used during save. | Copies the previous primary to `.bak`, writes JSON to `.tmp` and renames it. Both clients normally discover primaries first. Preserve the last validated copy on recovery. |
| `.part.met.seeds` | Stores candidate stream destinations, and for the newer layout, user hash and connection flags. | No matching reader or writer found. Preserve sidecars and validate before reuse. |
| `known.met` | Header 0x0E or 0x0F, a 32-bit record count, then dated hashsets and tags. | JSON array. A valid legacy file can be moved aside on startup before any download completes. |
| `known2_64.met` | AICH recovery data handled separately. | No corresponding AICH persistence path found. Leave the file intact and avoid claiming AICH recovery. |

**Evidence** — A/B `include/common/DataFileVersion.h:34–45`, `DownloadQueue.cpp:119–154/121–156`, `PartFile.cpp:249–284,327–365,498–521,626–631,713–840,847–948/252–284,328–368,501–521,632–637,719–818,825–957`, `KnownFileList.cpp:91–161`, `SHAHashSet.cpp:637/638`. Rust `src/download/store.rs:7–57,72–203,213–255,284–307`, `service.rs:30–35,591–617,1039–1094,1958–1990`.

#### Binary layout needed for cross-client resume

1. For normal files, read a version byte, a 32-bit modification time, the raw 16-byte eD2k hash, a **64-bit little-endian** part-hash count, the raw 16-byte hashes, and a tag list. Both C++ loaders narrow the count into a 16-bit variable. Validate against the file size and available bytes before allocation. Do not copy the narrowing behavior.
2. The large-file marker switches when size **exceeds 4,290,048,000 bytes**. Test the exact threshold and the next byte. Both versions recognize 0xE1 for split imports and a legacy 0xE0 hybrid using a marker at offset 24. Those paths have different layouts.
3. The tag list has a one-byte count. Compact names use the high type bit and a numeric ID. Integer widths vary. Gap tags 43 and 44 use type 0x28 with **two nested integer tags**, one for the gap index and one for the offset. The saved end is exclusive. A missing range `[8,16)` becomes inclusive Rust bytes `8…15`. Include outstanding reservations in missing data when exporting. Validate every pair and reject incomplete or overflowing conversions.
4. Preserve status, priority, category, filename, statistics, corruption information, unknown supported tags and original backups. Check that a fragmented download fits the tag-count limit before writing. Keep unsupported input untouched. Recover into a separate directory with validated filenames and rollback on interruption.

**Sources** — A/B `KnownFile.h:118/116`, `include/protocol/ed2k/Constants.h:77–84`, `KnownFile.cpp:490–516,554–617/489–515,553–604`, `Tag.cpp:220–223,423–428,472–475,538–562/218–221,417–422,466–469,534–558`, `include/tags/TagTypes.h:77–79`, `include/tags/FileTags.h:80–89`. Rust `src/download/service.rs:595–603,1085–1089`.

**Change and verify** — Detect the format before any rename. Put native JSON under distinct names or directories. Start with read-only inspection and an importer that works on copies, then implement export. Stop A mid-download, import and continue in Rust, then resume in B. Repeat in reverse. Compare actual bytes, eD2k ID, missing intervals, surviving settings and backup recovery. Include a corrupt primary, a truncated payload, sparse storage, a Unicode name and a file larger than 4 GiB. Keep concurrent writers out of the same directory.

### 10. File identity improved, but corruption recovery is incomplete

**MEDIUM · protocol · source review plus passing Rust boundary vectors**

Both references use 9,728,000-byte parts. Below one full part the file ID is its MD4. Otherwise it is MD4 over the concatenated part hashes, including an empty final part at exact multiples. PR #77 matches the four tested boundary vectors and verifies completed files. Rust currently stores one final ID and no equivalent part hashset in the download metadata. A failed final verification preserves an errored partial file. It cannot localize a bad part and resume that part using the iMule hashset.

- **Evidence** — A/B `ThreadTasks.cpp:180,243/175,249`, `KnownFile.cpp:384–414/383–413`, `PartFile.cpp:1050/1030`. Rust `src/download/hash.rs:7–62`, `src/share.rs:430`, `src/download/service.rs:1619–1660,1713–1730,1915`.
- **Change and verify** — Validate a supplied part hashset against its root, rehash completed parts and reopen only bad ranges. Retain the final verification. Test lengths 9,727,999, 9,728,000, 9,728,001 and 19,456,000, then corrupt a single middle part. Recheck older whole-file MD4 identifiers before importing downloads created on main.

### 11. KAD persistence works for the common version, with unsupported variants

**MEDIUM · config/ops · reproduced**

The 19-byte `preferencesKad.dat` and one version 2 `nodes.dat` record round-tripped byte for byte. The KAD ID is four little-endian 32-bit words in original word order. A raw eD2k hash uses its original bytes. The verification-key calculation matched an independently computed little-endian vector.

Both reference readers support version 1, 2 and 3 records, with a separate v3 bootstrap edition. Rust rejected all three non-v2 fixtures. Its bare-count parser assumes a 404-byte KAD2 record. The normal unversioned iMule reader uses the older ID, UDP destination, TCP destination and type layout. The v3 bootstrap probe follows the active reader. The sample writer in B is disabled with a preprocessor guard.

- **Evidence** — A/B `kademlia/routing/RoutingZone.cpp:163–190,345–348/163–190,234–251,348–355,375–421`, `kademlia/routing/Contact.cpp:136–164/147–176`, `kademlia/kademlia/Prefs.cpp:122–141,236–240/126–146,244–248`, `SafeFile.cpp:188,313,322/186,312,321`. Rust `src/kad.rs:129–170,220–237`, `src/nodes/imule.rs:137–176,190–214,260–294`, `src/kad/udp_crypto.rs:295–317`.
- **Change and verify** — Dispatch on the full header and edition. Check record counts, sizes and destination layout before use. Preserve the original file until the import is verified. Add a real export from each client to the synthetic tests and retain v2 as the default output.

## Recommended order and acceptance criteria

1. **Before merging PR #77**, fix the 10 KiB receiver budget, continued search responses and wrong bootstrap destination. Review HELLO version and ACK behavior together. Keep its transfer validation, cancellation and routing consistency fixes. Repeat the examples above and run the existing CI checks. Include the planned before/after KAD baseline with overdue, matched, unmatched and expired counters.
2. **Protect existing files** in a focused storage change. Detect legacy files before mutation and separate JSON storage. Add binary import, backup handling and round-trip export with copied fixtures from A and B.
3. **Complete the peer protocol** in both directions. Cover queueing, fragment assembly, compressed lengths, per-part integrity and delayed transfers.
4. **Verify the remaining differences** with controlled peers. Cover referral eligibility, restrictive searches, notes, file-size filtering, supported KAD versions and bridge restart. Distinguish protocol requirements from internal implementation choices.

Only claim full compatibility once A ↔ Rust and B ↔ Rust can each discover, publish, upload, download, interrupt, resume in the other client and complete byte-identical files. Record each router build, negotiated SAM version, fixture provenance and any unsupported variant. Keep production data and private keys outside fixtures and logs.
