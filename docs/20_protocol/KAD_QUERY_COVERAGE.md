# KAD discovery and source lookup investigation

**17 December 2026** · [Rust-Mule #81](https://github.com/DarkmodeTools/rust-mule/pull/81) · [mule-doctor #124](https://github.com/DarkmodeTools/mule-doctor/pull/124)

**Three scheduling failures reproduce on both [27a984b](https://github.com/DarkmodeTools/rust-mule/commit/27a984ba3689d9aa2a8ba70a8c223dc970d2d66f) and [715479f](https://github.com/DarkmodeTools/rust-mule/commit/715479fc3abdfee6af40f9480c7333d68a88b817).** They predate the peer-transfer changes in #81. A client can have responsive peers, accept a search and still send no keyword request. Another can repeatedly query the same empty peer while the source is available elsewhere.

Start by measuring progress per target under the existing send limits. Extending the harness deadline would leave the underlying scheduling decisions unchanged.

## Evidence and limits

The [external screen](https://github.com/DarkmodeTools/mule-doctor/pull/124) used Rust-Mule processes behind a closed SAM TCP relay. Of eleven reverse attempts following a verified first transfer, seven verified and four timed out with matching publication and dispatch IDs but zero hits. For all seven successes the index was closer to the keyword by XOR distance than the receiver. For all four misses the receiver was closer. One five-client source failure recorded 36 candidate opportunities, nine sends and 27 send failures. The index received both source publications but no source queries.

Those counters combine jobs. To isolate the decisions, the investigation used separate source snapshots, synthetic version 8 peers, paused Tokio time and real IPv4 loopback SAM UDP forwarding frames. All three scenarios reproduced in 20 of 20 runs per revision. Three separate assertions for the desired behavior failed on each revision. The unmodified #81 suite passed 324 tests.

The probes exercised the command handlers, packet encoding, inbound processing, storage, reply matching and sender pacing. They drove job turns directly, with no background crawl, live router or external clients. They establish sufficient conditions for each failure. They cannot attribute every previous timeout to one cause.

The harness also encountered HTTP 429 on short repeats by the same publisher. The [shared actions](https://github.com/DarkmodeTools/rust-mule/blob/715479fc3abdfee6af40f9480c7333d68a88b817/src/shared_ops.rs#L16-L17) impose 300-second source and 900-second keyword cooldowns. Those attempts ended before search. Keep them separate from KAD misses.

## Findings

### 1. A routing lookup can consume every keyword search opportunity

**MEDIUM** · concurrency/async · [keyword job](https://github.com/DarkmodeTools/rust-mule/blob/715479fc3abdfee6af40f9480c7333d68a88b817/src/kad/service.rs#L1050-L1144) · [send decision](https://github.com/DarkmodeTools/rust-mule/blob/715479fc3abdfee6af40f9480c7333d68a88b817/src/kad/service.rs#L2143-L2171)

The job runs a routing lookup before the keyword action. Both use the query send budget and recur every 45 seconds. A send that needs to wait returns without transmitting. The job schedules its next search 45 seconds later even after zero sends.

Start with equally healthy peers eligible for routing. Return a valid matched response to each routing request, with no new contacts. Drive the job at time zero and every 45 seconds.

| Peers | Routing minimum | Matched routing replies | First keyword request |
| --- | --- | --- | --- |
| 2 | 15 s, application default | 6 | None through 225 s |
| 2 | 300 s, previous loopback setting | 2 | 90 s |
| 4 | 300 s | 4 | 180 s |

Preparation is included in the harness's 180-second discovery window. The four-peer case can therefore miss the deadline despite full routing responses. The two-peer 300-second control makes this explanation insufficient by itself for every three-client miss.

**Verification target** — A search that has sent nothing should get a bounded opportunity after the pacing interval while routing continues. Test both routing intervals, competing keys, cancellation and busy peers. Preserve the send limits and request matching.

### 2. An acknowledged publication may be held only by the future receiver

**MEDIUM** · protocol · [publication completion](https://github.com/DarkmodeTools/rust-mule/blob/715479fc3abdfee6af40f9480c7333d68a88b817/src/kad/service.rs#L1036-L1046) · [publication loop](https://github.com/DarkmodeTools/rust-mule/blob/715479fc3abdfee6af40f9480c7333d68a88b817/src/kad/service.rs#L1146-L1204) · [reply store](https://github.com/DarkmodeTools/rust-mule/blob/715479fc3abdfee6af40f9480c7333d68a88b817/src/kad/service/inbound.rs#L949-L984)

With two eligible contacts, the first publication sent and the second was skipped by pacing. A matched acknowledgement cleared the publication on the next job turn. The receiver searched both other nodes. When the receiver itself held the only published record, neither remote node could serve it. The original publisher's local result cache is separate from the store used for incoming searches.

Hold the key, file identity and peer health constant. Mark routing lookups recent to isolate publication. Swap the receiver and index positions in XOR order. Deliver the publication, verify the stored row and match the acknowledgement. Search at one second and progress both jobs at 45-second intervals through 136 seconds.

| First remote holder | Bytes | Publications | Matched search replies | Exact network hit |
| --- | --- | --- | --- | --- |
| Index | 65,537 and 262,144 | 1 per case | 2 per case | Yes at both sizes |
| Receiver | 65,537 and 262,144 | 1 per case | 2 per case | No at either size |

**Verification target** — Distinguish the first acknowledgement from coverage across eligible peers. Exercise a second eligible holder under normal pacing, a one-peer network, duplicate replies and lost acknowledgements. Keep local results separate from network hits.

### 3. Source retries can repeatedly select the same empty peer

**MEDIUM** · concurrency/async · [source sender](https://github.com/DarkmodeTools/rust-mule/blob/715479fc3abdfee6af40f9480c7333d68a88b817/src/kad/service.rs#L741-L829) · [peer ordering](https://github.com/DarkmodeTools/rust-mule/blob/715479fc3abdfee6af40f9480c7333d68a88b817/src/kad/service.rs#L1372-L1394) · [pacing defaults](https://github.com/DarkmodeTools/rust-mule/blob/715479fc3abdfee6af40f9480c7333d68a88b817/src/kad/service/types.rs#L141-L147)

The source sender rebuilds the list by health and distance on each command. Its send-failure count includes candidates skipped by the shaper. The default global query spacing is 5 ms and the per-peer spacing is 20 ms. Within a burst the first send can consume the available slot.

Publish to a reachable index and verify its source row. Give the receiver four stable contacts, with an empty peer first and the index second. Issue nine searches 30 seconds apart and return a valid empty response each time. The first peer received all nine queries. The index received zero. The receiver counted 27 pacing delays and 27 send failures across 36 candidate opportunities.

For a control, repeat the empty exchange and then try the index directly from the same receiver. At 4 ms the shaper declined the send. At 5 ms it transmitted and the response supplied the expected source. No rate limit changed.

**Verification target** — After an empty reply, subsequent bounded work should reach another eligible contact. Distinguish pacing, a pending duplicate, cap exhaustion and transport failure. Do not count a skipped send as a contacted peer.

## Compatibility and next checks

Both reference clients retain per-search work across turns. In `src/kademlia/kademlia/Search.cpp`, iMule 2.3.1.5 processes data and contact work lists separately in `CSearch::JumpStart` (lines 298–311). Version 2.3.3.4 selects between the closest outstanding contact and data work and considers completed peers (lines 362–415). This supports investigating scheduling before any wire change. Neither reference establishes a mandatory replication count.

1. Capture actual send decisions per target in a private lab, with short-lived peer aliases. Distinguish skipped work, actual sends, matched replies, accepted rows and the first acknowledgement. Keep destinations, keys, query text and packet bodies out of reports.
2. Use the three failed outcomes above as regression criteria. Include load, cancellation, stale replies and duplicate protection before evaluating a scheduling change. Bound queued work per job and globally. Avoid sleeping inside the service loop.
3. Repeat all four direction and size cases with a 16-minute interval to clear publisher holds. Repeat the solo, serial and parallel source cases. Keep the exact network hit, publisher evidence and independent payload checks.
4. Verify on a private real SAM bridge with both iMule versions before overnight qualification. This investigation changed no runtime behavior, wire format, configuration or user data.
