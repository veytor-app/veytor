---
status: proposed
---

# Interviews: transcript search, recordings, the cited draft, and the AI interviewer

The spec `docs/specs/interviews-ai-interviewer-and-copilot.md` (§11.2) leaves eight architecture decisions to an ADR: A1 to A8. This ADR answers them. The spec owns product behaviour and follows this ADR on these contracts. ADR 0003 (`TenantTx`, stored secrets, editions), ADR 0004 (consent guard, erasure, AI audit), ADR 0007 §1 (guarded writes), ADR 0008 (transactional enqueue, lock order, source tests) and ADR 0018 A5 (transcription) apply unchanged.

## Decision

### A1. Transcript search

- **One word split, in Rust.** `ats_core::interviews::search::words(text)` normalizes to NFD, drops the combining marks (general category `Mn`), lowercases, and returns the maximal runs of letters and digits. The PostgreSQL text parser is never used. It treats hyphens, URLs and numbers in its own way, so it could never be held equal to spec §7.3.
- **`search_vector` is written, not generated.** The transaction that writes a segment stores `array_to_tsvector($words)` over the distinct words. A role change rewrites it with the segment.
- **Long words are left out.** A query word has at most 64 characters, and NFD makes at most four from one, so a word of more than 256 characters after folding can never match. It is not stored, which also keeps every lexeme below PostgreSQL's limit.
- **The query** is an `&` of the folded words. Each is a quoted lexeme in a text that is bound as a parameter and cast to `tsquery`. `to_tsquery` and `plainto_tsquery` are not used. A source test checks it.
- **No GIN index.** Every search names one interview, whose rows the primary key finds, at most 5,000 of them. An index would only slow the writes. Spec §5.2 loses its index with S1.
- **The linear reference** scans the characters itself and shares only the folding of one character with `words`. Otherwise the differential test would compare a function with itself.

### A2. Recordings and media objects

- **Kinds.** `ContentKind` gains `Mp4` (`ftyp` at byte 4) and `Webm` (an EBML header with DocType `webm`; media type `video/webm`, or `audio/webm` when the file has no video track). Neither is in the set that other upload routes accept.
- **`ObjectStore::put_stream(key, kind, limit, stream)`** returns the size and the SHA-256.
  - The first 4 KiB decide the kind before anything is written. The limit is checked on every chunk.
  - S3: a multipart upload with parts of 8 MiB, one part in memory at a time, each signed with its own hash. Any error, and a dropped request, aborts the upload. A new key is a fresh UUID, so no conditional write is needed.
  - Local: a temporary file in the target directory, `fsync`, then a rename that refuses an existing target.
  - A crash can leave parts of an upload. `docs/deployment` tells the operator to set the bucket rule that removes incomplete uploads after one day.
- **The row holds the hash.** S3 takes metadata when an upload starts, before the hash is known. So `recording_sha256` and the size are columns, and the object carries no hash. `get` and `head` keep their check for every other object.
- **`ObjectStore::get_range(key, first, last)`** returns at most 8 MiB.
- **The upload is recorded before it starts.** The key is first committed as a pending upload of the interview (or of the attempt, S3) in a short guarded transaction. After the upload, a second one checks consent, candidate and state again, then attaches the key, or writes its `object_deletions` row. The daily sweep deletes the object of an upload that is still pending after 24 hours, twice, one hour apart, as ADR 0018 A3 does for audio.
- **The playback route** reads a single `Range`. It answers `206` with at most 8 MiB, also when the browser asked for more, and an unsatisfiable range gets `416`. Without `Range` it answers `200` and reads one block after the other. Every request checks authority, consent state and erasure again in one transaction before it reads. Bytes already sent are outside that guarantee. At most 16 playback requests run at once in one API process, 4 for one organization; the next gets `503` with `Retry-After`. The candidate's export link uses the same function and limits.
- **The track reader** is in the repository: a bounded reader of the EBML header, `Segment` and `Tracks`. It looks at the first 1 MiB, reads at most 64 elements at a depth of 4, and allocates nothing by a length the file states. A file it cannot read is `422 media.unreadable`. The room refuses any track that is not audio.

### A3. Who sees an interview

- **`interviews::access`** is the only module that decides it. `visible_for(principal, interview, panel)` returns `Full`, `SynthesisLocked` or `None`. Every read of content takes its result as an argument, so a query without the decision does not compile.
- **The panel is read in the same transaction** as the content, from the scorecard rows of that application and stage, through the public function of `pipeline::scorecards`.
- **`StaffPrincipal`** on every route that returns content. A key gets `403` before any lookup.
- **`404` or `403`:** a person who may see no interview of that application gets `404`. A panelist who was removed after an upload gets `403`, because they know that the interview exists.
- **Source tests** follow ADR 0008 §4: a reviewed list of files that may name the interview tables, and a list of names that no interview module may use (the move functions, `stage_automation_runs`, writes to `scorecard_submissions`, `application_fit_evaluations`). Each forbidden name has a fixture that fails.

### A4. The cited draft

- **One row per interview, replaced.** A request locks the interview, deletes a finished draft and inserts a `pending` one with a new ID. The job carries that ID. Its last transaction writes only while the row with that ID is still `pending`, so a role change, a purge or a newer request makes it write nothing.
- **The consent guard** runs as ADR 0004 §2 says, for `interview_recording`. The call is outside any transaction.
- **A paid call is not repeated blindly.** The claim is committed before the call, as ADR 0016 does for scores. A job that finds an unfinished claim older than its deadline ends the draft as `failed`. A person can ask again.
- **Input size.** A transcript of up to 5,000 segments can exceed a model's context. When it exceeds the configured input budget, segments of the candidate are kept before others, each whole, in transcript order, and the draft says that it read only a part (`truncated`, shown with the disclaimer).
- **The AI audit payload** holds segment IDs, offsets, polarities and ratings. It holds no statement, no quote and no text.
- **The fake** answers through `respond_for_marker` under `interviews.copilot_scorecard`.
- **The source test of spec §6.7** allows `complete_for_candidate` in `interviews`, and `transcribe_for_candidate` in the room only. Only the playback route, the export link, the upload and the deletion may name a recording's key.

### A5. The Enterprise boundary

- **Community:** the tables, the routes, the request and response types, the token check, the `AiInterviewer` trait in `ats_core::extensions::interviewer`, and its Community implementation, which answers `403 enterprise-feature`.
- **Enterprise:** `ats_ee::interviewer` holds the invitations, attempts, timers, planner and turn loop. It also asks the license of the organization, as other Enterprise features do. An organization without one gets the Community answer.
- **Jobs** are registered by the Enterprise build only. The Community build never enqueues one.
- **When a license ends,** staff can still read, export and delete finished interviews. New invitations and new attempts are refused. An attempt in progress may finish.
- **E2E:** the room's spec runs against the Enterprise server that the existing `editions.ts` support starts, with a test license.

### A6. The room

- **Token.** `base64url(interview ID ‖ link_version ‖ MAC)` with `HMAC-SHA256(INTERVIEW_LINK_KEY, "veytor.interview-room.v1\0" ‖ organization ID ‖ interview ID ‖ link_version)`. The organization comes from the row, which a `SystemTx` reads by ID and which returns nothing but the scope and the version. The comparison takes constant time. An unknown ID also computes a MAC.
- **The key** is 32 bytes and optional. Without it the Enterprise server starts with a warning, and an invitation answers `503`. A changed key ends every open link; staff resend them.
- **Every room transaction** locks candidate `FOR SHARE`, application, interview, attempt, in this order, then checks the link version, the state and the consent. A resend, a cancel, an opt-out, a contact correction, a withdrawal and an erasure lock the candidate `FOR UPDATE` first. They never wait for a provider call, because no lock is held during one.
- **Counters** change in the transaction that inserts the attempt, under the interview lock. The partial unique index of one `in_progress` attempt is the second guard.
- **Time** is `clock_timestamp()`, read once after the last lock. An answer's receipt time is read when its body is complete, and that time decides.
- **A turn** is claimed before the provider is called: the row `answer` with its `client_turn_id` and a claim that ends after `INTERVIEW_TURN_TIMEOUT_SECONDS`. The same key while the claim is alive gets `409` with `Retry-After`. After a failure it may be claimed again, at most three times, so one answer costs at most three transcriptions.
- **Load.** A turn holds a request for up to 60 seconds. One API process admits 16 at once and 4 for one organization, without a queue; the next gets `503` with `Retry-After`. The room keeps the clip and sends it again. The time lost counts for the candidate, so the room shows it, and a second official attempt exists for this case.
- **The deadline job** is enqueued in the start's transaction. `interviews.sweep` runs every 15 minutes and does what a lost job did not: deadlines, expiry and final states.
- **Consent source.** `privacy_consents.source` gains `interview_room`. The migration repeats every value that the constraint has on `main`.
- **The follow-up is fixed text.** After an official answer the model returns only the missing STAR element, or none. The candidate gets the pack's question for that element, in the room's language. The model never writes a follow-up, as in ATS-008 (P3), so an instruction hidden in an answer cannot reach the candidate as a question.

### A7. Speech

- `AudioInput` accepts `audio/webm` beside `audio/ogg`. The OpenAI-compatible adapter names the file by its type. The duration comes from the offsets that the room reports, capped at the three minutes that a clip may have, and is used for the budget only.
- The ticket of ADR 0018 A5 names the thing it transcribes. It becomes an enum: a screening message or an interview turn.
- **The fake.** A clip that a browser recorded holds no text. With the marker `[[interview-script:<name>]]` in the job title, the fake returns the next answer of that committed script, chosen by the attempt and the number of the turn, so a retry gets the same answer. Without a marker it fails with its fixture error. The marker has an effect in the fake only.

### A8. A recording that can be searched

- `MediaRecorder` writes no duration and no index, so a player cannot jump. The room rewrites the file before it uploads it, with a module in the repository and no new dependency: `frontend/src/lib/webm-index.ts` finds the clusters and writes `Duration` and `Cues` in front of them. The media bytes stay as they are.
- If it cannot read the file, the room uploads the original. The player then jumps only inside what it has loaded, and the page says so.
- The Chromium flags for fake media belong to the Playwright project of the room's spec only.

## Consequences

- The spec changes with the slices: §5.2 loses the index and names how the vector is written (S1); §6.2 and §7.2 name the pending upload, `416` and `503` (S1); §7.4 gains `truncated` (S2).
- `ObjectStore` gets two methods. Every implementation, the test ones included, must provide them.
- An upload of 500 MiB occupies an API connection for as long as the user's network needs. A proxy in front must allow that body size on this one route; the deployment page says so.
- The AI interviewer needs an Enterprise license and an OpenAI-compatible provider that can transcribe. Other providers answer that they cannot, and the invitation is refused with that reason.
