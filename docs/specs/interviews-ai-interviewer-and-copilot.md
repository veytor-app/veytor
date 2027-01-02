# Interview Transcripts, the Human Interview Copilot, and the Autonomous AI Interviewer (Content-Only)

- **Status:** Draft (revision 1). Slices S1 to S5 are ready to file once this spec is merged. S1 builds on ATS-004 S1 (`applications`) and ATS-004 S3 (stages with scorecard templates and panels), which are not on `main` yet; S2 also builds on ATS-004 S3's template attributes; S3 builds on ATS-008 S3 (transcription through the gateway) and ATS-006 S1 (the parsed profile); S4 and S5 build on the ATS-004 drawers (§11.4). The slices build on the architecture decisions A1 to A8 (§11.2), which the CTO answers in an ADR before S1's own code starts; S1 needs A1 to A3.
- **Edition:** the Human Interview Copilot (transcript upload, speaker roles, keyword search, the recording player, and the cited scorecard synthesis) is Community Edition (`AGPL-3.0-only`: `ats-core`, `ats-api`, `ats-workers`, `frontend/`). The autonomous AI interview room with Practice Mode is Enterprise (`crates/ats-ee`), behind an extension of `Extensions` (§8). Every slice builds and passes tests in both editions, and both editions serve one OpenAPI contract.
- **Epic:** ATS-010. Depends on:
  - ATS-000 (`docs/specs/shared-core-infrastructure.md`): the LLM gateway and its fake provider, object storage, workers, email;
  - ATS-002 + ATS-017 (`docs/specs/consent-privacy-and-ai-audit.md`, ADR 0004): the `interview_recording` consent purpose and its notices, the consent guard, the hash-chained AI audit log, the candidate data registry, erasure and the `object_deletions` outbox;
  - ATS-004 (`docs/specs/pipeline-and-scorecards.md`, ADR 0008): applications, stages, scorecard templates, panels, the blind rule, the application and scorecard drawers;
  - ATS-006 + ATS-018 + ATS-019 (`docs/specs/resume-parsing-matching-and-explainability.md`, merged): the parsed profile that anchors the AI interviewer's questions;
  - ATS-008 (`docs/specs/async-messaging-screening.md`, merged): speech to text through the gateway (`transcribe_for_candidate`);
  - ATS-001 (`docs/specs/multi-tenant-workspaces.md`, ADR 0003): tenancy, roles, Country Packs, the Enterprise extension boundary.

## 1. Why

A structured interview is the most predictive step of most hiring processes, and the hardest to scale. Interviewers forget what was said, notes are uneven, and a scorecard filled from memory rewards the candidate who was remembered, not the one who answered well. AI interview products answer this by watching the candidate: facial expressions, eye contact, tone, accent. That is unreliable, it is discriminatory, and under the EU AI Act emotion recognition in the workplace is prohibited.

Veytor evaluates **what the candidate said, and nothing else**. This epic delivers two tools on one transcript model:

- **The Human Interview Copilot (CE).** After a human interview, the interviewer uploads its transcript (the WebVTT file that Zoom, Teams, and Meet export) and, optionally, the recording. They mark which speaker is the candidate. Veytor indexes the transcript for keyword search and drafts a **cited scorecard**: for each attribute of the stage's scorecard, the evidence it found, each point backed by a citation of the candidate's own words. A citation that points to a segment the candidate did not say is rejected, so the AI can never put an interviewer's words in the candidate's mouth. Clicking a citation jumps the recording to that moment. The interviewer still fills and submits their own scorecard; the draft never submits anything.
- **The autonomous AI interviewer (EE).** A public interview room where the candidate answers structured STAR questions by voice, anchored on their own resume and the job's criteria. Only audio is captured; no camera is ever requested. A **2-minute Practice Mode** lets the candidate test the room as often as allowed without touching their **official attempts** (at most 2). A **"I prefer a human interview"** button is visible on every screen. The finished transcript goes through the same Copilot synthesis, and a person decides.

Nothing in this epic moves, rejects, ranks, or scores an application on its own. The candidate's `interview_recording` consent comes first; withdrawing it deletes the transcripts, recordings, and drafts.

## 2. Scope

The epic's acceptance criteria (the epics pack) and nothing more. Anything beyond them is in §12, Phase 2.

1. **Tables (CE).** `interviews` with the kinds `ai_autonomous_voice` and `human_with_ai_copilot`, `practice_attempts_used`, `official_attempts_used`, and `transcript_segments_json` (§5.1), with the tables that index, run, and evaluate them (§5.2 to §5.5).
2. **Practice Mode (EE).** A 2-minute practice attempt, counted separately from the official attempts (`max_official_attempts = 2`), and a visible opt-out to a human interview (§6.4, §6.5, S3).
3. **Resume-anchored STAR questioning (EE).** A question plan built from the job's criteria and the candidate's parsed resume, with at most one STAR follow-up per question (§6.6, S3).
4. **Copilot scorecard synthesizer (CE).** A cited draft per scorecard attribute, in which every citation's `segment_id` exists in the interview's transcript and belongs to `speaker == "candidate"` (§6.3, S2).
5. **Frontend.** The public interview room (EE, S5), transcript keyword search (CE, S4), and clickable scorecard citations that set the player's `videoElement.currentTime` to the cited segment's `start_ms` (CE, S4; on a room recording, S5).
6. **Content-only evaluation.** No facial, video, tone, or accent inference anywhere (§6.7).
7. **Verification gate.** `proptest` rejecting every invalid or non-candidate `segment_id` (S2); a differential test of the PostgreSQL `tsvector` search against a linear transcript search (S1); Playwright E2E with Chromium fake media streams verifying the practice and official counters and the timestamp jump (S5) (§10).

## 3. Out of scope

- **Any automated decision.** No interview, attempt, opt-out, expiry, or synthesis moves, rejects, ranks, scores, or hides an application, and none feeds the match score (ATS-006), stage-entry automations (ATS-004), or Autopilot (ATS-013) (§6.8).
- **Any inference from video, faces, voice, tone, pace, or accent** (§6.7). This is a product rule, not a phase.
- **Transcribing an uploaded recording.** The Copilot takes a transcript with speaker labels. Transcribing a recording needs speaker separation (diarization), which the gateway's transcription does not give (§12).
- **Real-time streaming media** (a peer connection to a media server with full-duplex, interruptible voice). The room is turn-based over HTTPS with the browser's media capture (§6.5, §12).
- **Spoken questions from a server voice.** The room reads each question aloud with the browser's own speech synthesis and always shows it as text (§6.5, §12).
- **Statements extracted from transcripts for integrity signals** (ATS-021 §12), **sending an AI interview from a stage-entry automation**, and **a consent request email from staff** (§12).

## 4. Conventions for every slice

Everything in §4 of the shared core, multi-tenant, consent and privacy, pipeline, and resume parsing specs applies:

- typed configuration, no PII in logs, the injectable clock, no `sleep`;
- tenant-owned tables under forced row-level security with the schema test, `TenantTx` only through `AuthContext` (or a worker's system principal, as in ADR 0004), and the guarded `TenantTx` of ADR 0007 §1 for every write;
- the cross-tenant proptest extended in every slice that adds a tenant table or an operation;
- `404` for another organization's IDs, and `403` inside the caller's organization.

In addition:

- **Typed IDs.** `InterviewId`, `InterviewAttemptId`, `InterviewTurnId`, and `InterviewSynthesisId` are distinct newtypes over UUID. A `SegmentId` is a positive integer unique within one interview's transcript.
- **Business-unit-owned.** Every table of this epic belongs to one business unit and filters on `(organization_id, business_unit_id)` (REL-01). Staff routes live under `/v1/business-units/{business_unit_id}` (`…` below).
- **Interview content is candidate PII.** Transcript text, speaker labels, questions built from a resume, turns, synthesis statements and quotes, and recordings never appear in logs, metric labels, Problem Details, `audit_logs` details, job payloads, or object keys. Job payloads carry IDs only.
- **Candidate text is untrusted.** A transcript, an answer, or anything a provider returns reaches the LLM only through `complete_for_candidate` with the label `untrusted_candidate_data` (shared core §5.6).
- **Users only.** Every operation of this epic that returns interview content takes a `StaffPrincipal` (pipeline spec §7.6). An API-key principal gets `403` on each of them, whatever role the key holds.
- **Consent first.** Every write of interview content and every AI call of this epic needs the candidate's active `interview_recording` consent, through the consent guard and its three steps (consent and privacy spec §7.2). An API request without it gets `409 consent-required`.
- **Country rules and candidate-facing texts live in the packs** (REL-06): the AI interviewer disclosure, the practice question, and the room's emails live in `crates/ats-core/src/country_packs/<id>/interviews/`, in `en-US` and `pt-BR`.
- **JSON columns** (`transcript_segments_json`, `speaker_roles`, `plan`, `items`) are typed in Rust, with `#[serde(default)]` on every optional member (REL-02) and unknown members rejected on write.
- **Problem types added by this epic** (RFC 7807, as in shared core §5.3):

| Type slug | Status | When |
| :--- | :--- | :--- |
| `interview-state-conflict` | 409 | An operation the interview's `status` does not allow (§6.1). `detail` names the status. |
| `interview-already-open` | 409 | An AI interview invitation for an application that has one in `invited` or `in_progress`. The body names its ID. |
| `attempt-in-progress` | 409 | Starting an attempt while the interview has one in progress. The body names its ID. |
| `attempts-exhausted` | 409 | Starting an attempt of a mode whose limit is reached. The body names the mode and the limit. |
| `attempt-time-over` | 409 | An answer received after the attempt's deadline and its grace (§6.4). |
| `synthesis-unavailable` | 409 | A synthesis request for an interview whose stage has no scorecard template, or whose transcript has no candidate segment. `detail` names which. |

- **Existing types reused:** `validation-failed`, `forbidden`, `not-found`, `consent-required`, `candidate-anonymized`, `enterprise-feature`, `invalid-token`, `csrf-rejected`, `rate-limited`, `notice-changed`.

## 5. Data model

Column lists are the product contract. The ADR may add technical columns.

### 5.1 `interviews` (CE, S1; AI columns used from S3)

One row per interview of an application: one uploaded human interview, or one AI interview invitation with all its attempts.

| Column | Type | Rules |
| :--- | :--- | :--- |
| `id` | uuid | Primary key. |
| `organization_id`, `business_unit_id`, `job_id`, `application_id`, `candidate_id`, `stage_id` | uuid | Composite foreign keys to `applications` and `pipeline_stages` of the same job, never cascading. `stage_id` is the stage the interview belongs to; it decides the scorecard template of the synthesis. |
| `kind` | text | `ai_autonomous_voice` or `human_with_ai_copilot`. |
| `status` | text | §6.1. |
| `locale` | text | `en-US` or `pt-BR`. The room's and the questions' language. |
| `interviewer_user_id` | uuid, nullable | The person who conducted a `human_with_ai_copilot` interview. Null for `ai_autonomous_voice`. |
| `created_by` | uuid | The user who uploaded or invited. |
| `speaker_roles` | jsonb, nullable | Copilot: `[ { label, role } ]`, one entry per distinct speaker label of the uploaded transcript; `role` is `candidate`, `interviewer`, or `other`. |
| `transcript_segments_json` | jsonb, nullable | The transcript: `[ { segment_id, speaker, start_ms, end_ms, text } ]`, ordered by `start_ms`. `speaker` is `candidate`, `interviewer`, `interviewer_ai`, or `other`. Written once when the transcript is set, and rewritten only by a speaker role change (§6.2). |
| `transcript_source` | text, nullable | `webvtt` or `ai_room`. |
| `duration_ms` | integer, nullable | The last segment's `end_ms`. |
| `recording_object_key`, `recording_content_kind`, `recording_size_bytes`, `recording_uploaded_at` | | The optional recording (§6.2). Null without one. |
| `question_count` | smallint, nullable | AI: 3 to 8 planned questions. |
| `practice_attempts_used` | smallint | Default 0. At most `max_practice_attempts`. |
| `official_attempts_used` | smallint | Default 0. At most `max_official_attempts`. |
| `max_practice_attempts` | smallint | 3 (a `CHECK` on the value). |
| `max_official_attempts` | smallint | 2 (a `CHECK` on the value). |
| `link_version` | integer | AI: incremented by a resend, a cancel, an opt-out, an expiry, or a correction of the candidate's email address, each of which revokes earlier links (§6.4). |
| `expires_at` | timestamptz, nullable | AI: the invitation's end. |
| `opted_out_at` | timestamptz, nullable | AI: set with `status = opted_out`. |
| `creation_grant_at` | timestamptz, nullable | Required for human uploads. The recording grant’s ledger timestamp, used to exclude earlier interviews after withdrawal even when the application clock is held. An invitation can precede consent. |
| `created_at`, `completed_at`, `purged_at` | timestamptz | |

`CHECK`s: the counters never exceed their maximum; the AI columns are null for `human_with_ai_copilot`, and `interviewer_user_id`, `speaker_roles` are null for `ai_autonomous_voice`; a non-null `transcript_segments_json` has a non-null `transcript_source`.

### 5.2 `interview_transcript_segments` (CE, S1)

The search index of a transcript, written in the transaction that sets `transcript_segments_json`, from the same values, and deleted with it.

| Column | Type | Rules |
| :--- | :--- | :--- |
| `organization_id`, `business_unit_id`, `interview_id` | uuid | Composite foreign key to `interviews`. |
| `segment_id` | integer | Primary key with `interview_id`. |
| `speaker`, `start_ms`, `end_ms`, `text` | | As in the JSON. |
| `search_vector` | tsvector | Written from the distinct folded words of `text` with `array_to_tsvector` (ADR 0026 A1). The primary key bounds the search to one interview. |

### 5.3 `interview_attempts` (CE schema, written by the EE room, S3)

| Column | Type | Rules |
| :--- | :--- | :--- |
| `id` | uuid | Primary key. |
| `organization_id`, `business_unit_id`, `interview_id` | uuid | Composite foreign key to an `ai_autonomous_voice` interview. |
| `mode` | text | `practice` or `official`. |
| `number` | smallint | 1-based per mode. Unique per `(interview_id, mode, number)`. |
| `status` | text | `in_progress`, `completed`, `ended_by_candidate`, or `timed_out`. At most one `in_progress` per interview (a partial unique index). |
| `plan` | jsonb, nullable | Official: `[ { question_id, text, criterion_id, anchor } ]` (§6.6). Practice: null. |
| `started_at`, `deadline_at`, `ended_at` | timestamptz | `deadline_at` is set by the database clock at start (§6.4). |
| `recording_object_key`, `recording_size_bytes`, `recording_sha256` | | Official only: the room recording (§6.5), under a key unique to its upload (§6.2), with its SHA-256. All three are null without one. |

### 5.4 `interview_turns` (CE schema, written by the EE room, S3)

| Column | Type | Rules |
| :--- | :--- | :--- |
| `id` | uuid | Primary key. |
| `organization_id`, `business_unit_id`, `attempt_id` | uuid | Composite foreign key to `interview_attempts`. |
| `seq` | smallint | Order in the attempt. Unique per attempt. |
| `kind` | text | `question`, `follow_up`, or `answer`. |
| `question_id` | text | The plan question it belongs to. |
| `client_turn_id` | uuid, nullable | An answer's idempotency key from the room. Unique per attempt. |
| `text` | text | The question, or the answer's transcript. At most 20,000 characters. |
| `start_ms`, `end_ms` | integer | Offsets on the attempt's recording timeline (§6.5). |
| `created_at` | timestamptz | |

### 5.5 `interview_syntheses` (CE, S2)

At most one per interview: a new synthesis replaces the previous one.

| Column | Type | Rules |
| :--- | :--- | :--- |
| `id` | uuid | Primary key. |
| `organization_id`, `business_unit_id`, `interview_id` | uuid | Composite foreign key to `interviews`. Unique `interview_id`. |
| `status` | text | `pending`, `completed`, `failed`, `skipped_no_consent`, `discarded_consent_changed`. |
| `template_snapshot` | jsonb | The stage's scorecard template attributes at request (`[ { id, name, description, criterion_id } ]`). |
| `items` | jsonb, nullable | §6.3. |
| `dropped_items` | integer | Evidence items removed by validation (§6.3). |
| `ai_audit_entry_id` | uuid, nullable | The AI audit row of the call. |
| `prompt_version` | text | |
| `requested_by` | jsonb | The principal (a user, or the system after a transcript is set). |
| `created_at`, `completed_at` | timestamptz | |

## 6. Rules

### 6.1 Interview lifecycle (CE, S1; AI states S3)

- **`human_with_ai_copilot`:** `awaiting_speakers` (transcript uploaded, speaker roles not set) → `ready` (roles set; `transcript_segments_json` written). `purged` from either.
- **`ai_autonomous_voice`:** `invited` → `in_progress` (an official attempt started) → `completed` (an official attempt completed). From `invited` or `in_progress`: `incomplete` (no official attempt completed and none left), `opted_out`, `expired` (`expires_at` passed with no attempt in progress), `cancelled` (staff). `purged` from any. A cancel ends an attempt in progress (`timed_out`), deletes its turns, and queues its recording for deletion; the expiry sweep only sets `expired` while no attempt is in progress (§6.4). `cancelled`, `expired` and `opted_out` keep no attempt content: every attempt's turns and plan are deleted and its recording is queued for deletion. A resend keeps the status (`invited` or `in_progress`) and the attempt counters, revokes earlier links and ends an attempt in progress. It is refused with `409 interview-state-conflict`, with nothing changed, once no official attempt is left to start; staff can cancel and invite again. The invitation email is sent after the change commits: if the mail server fails during a resend, the old link has already ended, and staff must resend.
- `purged` means the content is gone (consent withdrawal or erasure, §7.8); the row stays for counts.
- **Final states write the transcript once.** `completed` copies the completed attempt's turns into `transcript_segments_json` (§6.5). `incomplete` copies the official attempt with the most answers, if it has at least one. Every other attempt's turns are deleted then.

### 6.2 Transcripts and recordings (CE, S1)

- **Upload format.** A WebVTT file (`text/vtt`, at most 5 MiB, UTF-8). Each cue becomes one segment, in order: `start_ms`, `end_ms` from its timing, `text` from its payload with tags removed. The speaker label comes from a `<v Name>` voice span or, without one, from a `Name: ` prefix on the cue's first line. Limits: at most 5,000 cues, each at most 4,000 characters, a duration of at most 4 hours. **Errors** (`422 validation-failed`): `transcript.not_webvtt`, `transcript.too_large`, `transcript.too_many_cues`, `transcript.cue_too_long`, `transcript.bad_timing` (end before start, or a cue that starts before the previous one), `transcript.no_speakers` (no cue has a label), `transcript.too_many_speakers` (more than 10 labels). A cue without a label gets the label of the previous cue. Store each label on its first cue only. Later cues refer to that cue by its zero-based position.
- **Speaker roles.** After upload the interview is `awaiting_speakers` and lists its labels. Staff set a role for every label; at least one label is `candidate` (`422 speakers.no_candidate`), and every label has a role (`422 speakers.incomplete`). Setting them writes `transcript_segments_json` with each segment's `speaker` from its label's role, and the search index, in one transaction; the interview becomes `ready`. **Roles can always change.** A change on a `ready` interview is one transaction that locks the interview row, deletes its synthesis whatever its status (a `pending` one is discarded: its job stores nothing when it finds its row gone, §6.3), rewrites `transcript_segments_json` and the search index, and enqueues a new synthesis. No synthesis of a transcript survives a role change, so a speaker label set by mistake is always correctable, and a citation is never checked against a role that changed after it was made.
- **The uploaded file is not kept.** Only its parsed segments and labels are.
- **Recording (optional).** One per interview. `video/mp4` (an `ftyp` box) or `video/webm` / `audio/webm` (an EBML header with the `webm` DocType), at most `INTERVIEW_RECORDING_MAX_BYTES` (default 500 MiB), stored through `ObjectStore` under a key unique to each upload, `ObjectKey::for_organization(org, "interviews/{interview_id}/recordings/{upload_id}")` (`upload_id` a fresh UUID), with the new content kinds of A2. A second upload while one is attached gets `409 interview-state-conflict`; deleting the recording frees the slot. Every deletion (a replacement, a delete, an erasure) names the exact key it deletes in `object_deletions`, so a deletion still pending can never erase a later upload. Before streaming, the server commits an `interview_pending_uploads` row keyed by the exact upload key, scoped to the organization and unit, with the interview and optional attempt IDs. It schedules deletion at 24 and 25 hours. After streaming, a second guarded transaction attaches the file and retires the pending row and both deletion intents together. An abandoned upload retains both deadlines. It is played through §7.2's recording route, which re-checks authority at each use: no signed storage URL leaves the server.
- **A recording is only played to people.** No code path sends a recording, or any frame or sample of it, to a provider (§6.7).

### 6.3 The Copilot scorecard synthesis (CE, S2)

- **When.** Automatically when a transcript is set (roles set on a Copilot interview, or an AI interview reaches `completed` or `incomplete` with a transcript), and on request. A request while one is `pending` returns it; a new one replaces a finished one.
- **Input.** The stage's scorecard template attributes (`synthesis-unavailable` without a template) and the transcript's segments with their `segment_id`, `speaker`, and text, as untrusted candidate data. Nothing else: no recording, no resume, no score, no other evaluation.
- **Model output** (strict JSON Schema): `{ attributes: [ { attribute_id, evidence: [ { statement (1–240 characters), polarity: "supporting" | "contradicting", citations: [ { segment_id, quote (1–300 characters) } ] (1 to 3) } ] (0 to 5), suggested_rating: "strong_no" | "no" | "yes" | "strong_yes" | null } ] }`. There is no member for tone, emotion, confidence, fluency, accent, appearance, or any delivery trait, and the schema rejects unknown members.
- **Validation (`ats_core::interviews::synthesis::validate`, pure).** For each evidence item, every citation must:
  1. name a `segment_id` that exists in the interview's `transcript_segments_json`;
  2. name a segment whose `speaker` is `candidate`;
  3. carry a `quote` found in that segment's text after whitespace normalization; the stored quote is the exact text of the segment at that place.
  An item with any citation that fails is dropped and counted in `dropped_items`. An attribute not in the template snapshot is dropped. An attribute whose evidence ends up empty gets `suggested_rating = null`. Each stored citation also carries the segment's `start_ms` and `end_ms`, copied from the transcript.
- **Stored `items`:** `[ { attribute_id, evidence: [ { statement, polarity, citations: [ { segment_id, start_ms, end_ms, quote } ] } ], suggested_rating } ]`, one entry per template attribute.
- **Consent and audit.** The job `interviews.synthesize` runs the three steps of the consent guard for `interview_recording`, calls `complete_for_candidate` (`feature = 'interviews.copilot_scorecard'`, `llm_purpose = 'interviews.copilot_scorecard'`), and writes the synthesis with its AI audit row, or `skipped_no_consent` / `discarded_consent_changed` with `ai.skipped_no_consent` / `ai.discarded_consent_changed`. The candidate sees the evaluation in the privacy portal's `ai_evaluations` and can ask for a human review (consent and privacy spec §7.5).
- **A draft, never a submission.** No code of this epic writes `scorecard_submissions`. The interviewer may copy the draft into their own scorecard form in the browser, change it, and submit it as themselves through the pipeline spec's operation.

### 6.4 Attempts, counters, and timers (EE, S3)

- **Counters.** Starting an attempt increments its mode's counter in the same transaction that inserts it, under the interview row lock, and refuses with `409 attempts-exhausted` at the limit (3 practice, 2 official) and `409 attempt-in-progress` while one is `in_progress`. An attempt counts the moment it starts, whatever happens next.
- **Practice is separate.** A practice attempt never changes `official_attempts_used`, never writes the transcript, and is never readable by staff: its turns are deleted when it ends. Its counter is shown to the candidate and to staff.
- **Official attempts.** A second official attempt is possible only while the interview has not `completed`, so a candidate gets a second try after a dropped connection or an early end, never a "best of two".
- **Server-side timers.** The database clock sets `deadline_at` at start: practice 2 minutes; official `question_count × 4 minutes + 2 minutes`. An answer received after `deadline_at + 30 seconds` gets `409 attempt-time-over`. The attempt ends `timed_out` at the first such request, or when the job `interviews.attempt_deadline`, enqueued at start for `deadline_at + 30 seconds`, finds it still `in_progress`; a 15-minute sweep finds any it missed. The room's countdown only displays the server's `deadline_at`.
- **Ends.** `completed`: every planned question has an answer (and its follow-up, if one was asked). `ended_by_candidate`: the candidate ended it. `timed_out`: as above. When an official attempt ends, and no official attempt remains or one completed, the interview reaches its final state (§6.1).
- **Expiry.** The invitation's `expires_at` is 1 to 14 days after sending (default 7). An expired invitation starts nothing (`409 interview-state-conflict`); an attempt in progress runs to its own deadline. `interviews.expire_sweep` sets `expired` and adds 1 to `link_version`.
- **Contact correction ends the link.** The invitation link is bound to the email address it was sent to through `link_version` (§7.6): the candidate update that changes the candidate's email address increments `link_version` by one under the candidate lock, in its own transaction, and ends an attempt in progress (`timed_out`, its turns deleted, its recording queued for deletion). Every token minted for an earlier version then fails `401 invalid-token`, including after a change back to the first address, because the version never decreases. The interview's own status does not change; staff resend it while an official attempt is left, or cancel it.

### 6.5 The room's turn loop (EE, S3)

- **Media.** The room asks the browser for audio only (`getUserMedia({ audio: true, video: false })`). It records the whole official attempt as one `audio/webm` (Opus) recording, and each answer as its own short clip. Each question is shown as text and read aloud by the browser's speech synthesis.
- **Timeline.** Each turn carries `start_ms` and `end_ms` on the attempt's recording timeline: the room reports the offsets of each answer clip; the server keeps them only when they are non-negative, increasing, and before `deadline_at` measured from `started_at`. The transcript segments of an AI interview are its turns: a `question` or `follow_up` is `speaker = interviewer_ai`, an `answer` is `speaker = candidate`.
- **An answer.** The clip is validated before any provider call: magic bytes (`audio/webm`), at most 8 MiB, at most 3 minutes, and no video track (A2's EBML reader). Invalid media gets `422 media.*` and makes no provider call. The request then claims its turn in a short transaction that locks the attempt row and inserts the `answer` turn with its `question_id` and `client_turn_id` (unique per attempt), before the provider call; the clip is transcribed through `transcribe_for_candidate` (ATS-008 §7.10, extended to `audio/webm` by A7) and never stored, and the commit writes the transcript and the next step only against that claim. The same `client_turn_id` sent again returns the stored result without a second transcription; two tabs with different keys are two turns, serialized by the attempt lock, and each sees the question the one before it committed.
- **The next step.** After each official answer, one `complete_for_candidate` call decides, with the plan question, its STAR elements, and the answer's text: a follow-up (at most one per plan question) asking for the missing element (situation, task, action, or result), or the next plan question, or the end. Practice runs one practice question from the pack, no follow-up, and shows the candidate what was heard.
- **The recording.** One upload window per attempt: it opens when the attempt ends and closes 15 minutes later (the answer cutoff of §6.4 does not apply to it). The room uploads the attempt recording (`audio/webm`, at most 64 MiB) in that window; a WebM with a video track is refused (`422 media.video_not_allowed`, A2). Each upload has its own key, `interviews/{interview_id}/attempts/{attempt_id}/recordings/{upload_id}` (§6.2's rule), and a retry is idempotent: an attempt with a recording already stored answers `204` without writing a second object, and a failed upload leaves none. The room makes the file seekable before upload (A8). On the interview's final state the chosen attempt's recording is attached to the interview idempotently (the attachment names the attempt's exact key; a retry attaches nothing twice), and every other attempt's recording is queued in `object_deletions` by its exact key. An upload for an attempt that was not chosen, after that state, gets `409 interview-state-conflict` and its object is deleted.
- **Synchronous turns.** Each answer request transcribes and decides within the request (the three steps of the consent guard, with the provider calls between two transactions), bounded by `INTERVIEW_TURN_TIMEOUT_SECONDS` (default 60). A provider failure answers `503` with `Retry-After`; the room retries with the same `client_turn_id`.
- **Revocation in flight.** Resend, cancel, opt-out, expiry, and a contact correction change no consent row, so the guard alone does not stop a late result. Every commit transaction of the room (an answer turn, the question plan, the attempt recording) locks the attempt row and re-checks, after the attempt lock: the interview's `link_version` is the one the request's token carried, the interview's state still allows the write, and the attempt is in the state the write needs (`in_progress` for a turn or the plan; ended and not superseded for its recording). A failed re-check writes nothing: the provider's result is discarded, and an uploaded recording object is queued for deletion. A barrier test holds each revocation kind between the claim and the commit.

### 6.6 Resume-anchored STAR questioning (EE, S3)

- **The plan.** At the start of an official attempt, one `complete_for_candidate` call (`feature = 'interviews.question_plan'`) builds `question_count` questions from the job's criteria and, when the candidate's `ai_scoring` consent is active and a scoring parse exists (ATS-006 §6.4), the parsed profile's positions and skills. Each question asks for a concrete past situation (STAR), names its `criterion_id`, and names its `anchor`: `{ kind: "position", index }`, `{ kind: "skill", name }`, or `{ kind: "criterion" }` (no resume anchor). Without `ai_scoring` the parsed profile is never read, and every anchor is `criterion`.
- **Validation.** An anchor that names a position index or a skill the parsed profile does not have becomes `criterion`. A plan with fewer valid questions than `question_count` is completed from a fixed, criterion-only question per remaining criterion; a job without criteria uses the pack's general STAR questions.
- **Content-only prompts.** The plan and the next-step prompts never ask about, or condition on, a protected characteristic, and the questions pass the job requisitions spec's legal guardrail phrase check of the candidate's Country Pack before use; a question that fails is replaced by the fixed one.
- **Consent for the plan.** When the plan reads the parsed profile, the consent guard runs for both `ai_scoring` and `interview_recording`: the read happens only after both are active, and the commit transaction of the plan re-runs both and compares the active grants with those the read used. A withdrawal or a re-grant of `ai_scoring` meanwhile discards the plan: the attempt stores none and uses the fixed criterion-only questions.
- **Audit.** Every call of §6.5 and §6.6 writes its AI audit row under `interview_recording`. The payload carries IDs, offsets, and counts only: never transcript text, an answer, a question, or a quote.

### 6.7 Content-only evaluation (CE and EE, every slice)

- **No video in.** The room requests no camera (S5 test). A room upload with a video track is refused (S3 test). A Copilot recording is stored and played only.
- **Text only to the evaluator.** The only provider calls of this epic are `transcribe_for_candidate` on a room answer clip and `complete_for_candidate` on text. A source test (A4) fails when code under `interviews` calls any other gateway method, or reads a recording object anywhere but §7.2's recording route, the export link, and erasure.
- **No delivery traits.** The synthesis and next-step schemas have no member for tone, emotion, sentiment, confidence, fluency, pace, accent, pronunciation, appearance, or gaze, and reject unknown members. Prompts are versioned and say the same.
- **The transcript is the evidence.** Every stored evidence item cites the candidate's own words (§6.3).

### 6.8 No automated decision (CE, S1, extended by S2 and S3)

A source test (A3) fails when any module of this epic names a pipeline move function, `stage_automation_runs`, `scorecard_submissions` writes, or `application_fit_evaluations`. A test runs every state change of §6.1 and §6.4 (opt-out, attempts exhausted, expiry, cancel, completion, synthesis, a contact correction, a role change) and asserts that each application's stage, stage transitions, scorecard rows, and fit evaluations are unchanged.

## 7. Contracts

### 7.1 Permissions (amends the multi-tenant spec §6.2)

| Permission | Scope | Granted to |
| :--- | :--- | :--- |
| `interviews.read` | unit | **new:** owner, admin, recruiter, hiring_manager; users only, never an API key. Reads interviews, transcripts, search, and recordings of the unit; syntheses under the blind rule below. |
| `interviews.manage` | unit | **new:** owner, admin, recruiter; users only, never an API key. Uploads Copilot interviews, sets speaker roles, attaches and deletes recordings, requests syntheses, sends, resends, and cancels AI interviews, and deletes interviews. |
| `interviews.feedback.write` | unit | Unchanged grants. **Adds:** a panelist (a scorecard row of the application at that stage, pipeline spec §5.6) may upload a Copilot interview for that application and stage with themselves as `interviewer_user_id`, set its roles, attach its recording, request its synthesis, and read it. |

- **Blind rule for syntheses** (pipeline spec §7.7): a reader whose own scorecard row for that application and stage is `requested` sees the synthesis of an interview they did not conduct as `{ locked: true }`, even with `interviews.read`. The interview's own `interviewer_user_id` always sees its synthesis. One function, `interviews::visible_for`, is the only path to synthesis content (A3).
- **A panelist's rights last as long as the panel row.** The rights §7.2 gives a panelist or an interviewer ("or a panelist", "or its interviewer") hold only while that person still has a panel row for that application and stage; after their removal they need `interviews.read` like anyone else (`403` without it).
- An API key gets `403` on every operation of §7.2 to §7.5 that returns interview content, and neither permission (property test over every key scope).

### 7.2 Interviews, transcripts, and recordings (CE, S1)

| Operation | Permission | Request | Response | Errors |
| :--- | :--- | :--- | :--- | :--- |
| `POST …/applications/{application_id}/recorded-interviews/copilot` | `interviews.manage`, or a panelist (§7.1) | multipart: `stage_id`, `interviewer_user_id` (a panelist: themselves), `transcript` (WebVTT) | `201 Interview` (`awaiting_speakers`, with `speaker_labels`) | `409 consent-required`, `410 candidate-anonymized`, `422` (§6.2) |
| `PUT …/recorded-interviews/{interview_id}/speakers` | as above, for this interview | `{ roles: [ { label, role } ] }` | `200 Interview` (`ready`) | `409 interview-state-conflict`, `422` |
| `PUT …/recorded-interviews/{interview_id}/recording` | as above | the file, streamed (A2) | `200 Interview` | `409 interview-state-conflict`, `413`, `415`, `422 media.*` |
| `DELETE …/recorded-interviews/{interview_id}/recording` | `interviews.manage` | | `204` | |
| `GET …/applications/{application_id}/recorded-interviews` | `interviews.read`, or a panelist (their own) | | `200 { items: [InterviewSummary] }` | |
| `GET …/recorded-interviews/{interview_id}` | `interviews.read`, or its interviewer | | `200 Interview` | |
| `GET …/recorded-interviews/{interview_id}/transcript` | as above | `?q` (§7.3) | `200 { segments: [Segment], matches: [segment_id] }` | `422 search.*` |
| `GET …/recorded-interviews/{interview_id}/recording` | as above | `Range` (A2) | `200` the bytes (`Content-Disposition: inline`, `Cache-Control: no-store`, `Referrer-Policy: no-referrer`), or `206` for a range | `404` without a recording, or when the candidate is anonymized or has a committed erasure |
| `DELETE …/recorded-interviews/{interview_id}` | `interviews.manage` | | `204`: the row, segments, synthesis, attempts, and turns are deleted, the recording queued for deletion by its exact key | |

- `Interview` = `{ id, application_id, stage_id, kind, status, locale, interviewer: { id, name } | null, speaker_labels: [ { label, role | null } ], duration_ms, has_transcript, recording: { content_type, size_bytes } | null, attempts: { practice_used, official_used, max_practice, max_official } | null, expires_at, opted_out_at, created_at, completed_at, synthesis: { id, status } | null }`. `Segment` = `{ segment_id, speaker, start_ms, end_ms, text }`.
- `audit_logs` actions: `interview.created`, `interview.speakers_set`, `interview.recording_added`, `interview.recording_deleted`, `interview.deleted`, `interview.purged`. Details are IDs, kinds, and statuses.
- **The recording route re-checks at each use.** No staff response and no export carries a storage URL of a recording, because a storage URL stays usable for its lifetime whatever happens after it is issued. In one transaction the route re-checks the caller's authority (§7.1), that the recording is set, that the candidate is not anonymized, and that no erasure has committed; only then does it read the requested range from `ObjectStore` and answer it. Every refusal is the same `404` body.

### 7.3 Transcript keyword search (CE, S1)

- **Semantics.** A query of 1 to 10 words, each 1 to 64 characters, at most 200 characters in total. A word is a maximal run of Unicode letters and digits, compared case-insensitively and without accents. A segment matches when it contains every query word as a whole word. `matches` lists the matching `segment_id`s in transcript order. Errors: `422 search.empty`, `search.too_long`, `search.too_many_words`.
- **Implementation.** `interview_transcript_segments.search_vector` and a `tsquery` built from the same words (A1). The linear reference, `ats_core::interviews::search::linear_matches(segments, query)`, implements the semantics directly; the differential proptest (§10) holds the two equal.

### 7.4 Syntheses (CE, S2)

| Operation | Permission | Request | Response | Errors |
| :--- | :--- | :--- | :--- | :--- |
| `POST …/recorded-interviews/{interview_id}/synthesis` | `interviews.manage`, or its interviewer | | `202 { id, status: "pending" }` | `409 synthesis-unavailable`, `409 consent-required`, `409 interview-state-conflict` (no transcript) |
| `GET …/recorded-interviews/{interview_id}/synthesis` | `interviews.read` or its interviewer, under the blind rule | | `200 InterviewSynthesis` or `200 { locked: true }` | `404` when none |

- `InterviewSynthesis` = `{ id, status, template: [ { id, name, description } ], items: [ { attribute_id, evidence: [ { statement, polarity, citations: [ { segment_id, start_ms, end_ms, quote } ] } ], suggested_rating } ] | null, dropped_items, model, prompt_version, created_at, completed_at, disclaimer }`. `disclaimer` is a fixed `en-US` key the UI translates: an AI draft from the candidate's words; a person decides.
- `audit_logs`: `interview.synthesis_requested`.

### 7.5 AI interview invitations (EE, S3)

| Operation | Permission | Request | Response | Errors |
| :--- | :--- | :--- | :--- | :--- |
| `POST …/applications/{application_id}/recorded-interviews/ai` | `interviews.manage` | `{ stage_id, question_count (3–8, default 5), expires_in_days (1–14, default 7), locale? }` | `201 Interview` (`invited`); the email is sent | `403 enterprise-feature` (CE), `409 interview-already-open`, `410 candidate-anonymized`, `422 candidate.no_email` |
| `POST …/recorded-interviews/{interview_id}/resend` | `interviews.manage` | | `200 Interview`; status kept, `link_version` + 1, new email | `409 interview-state-conflict` |
| `POST …/recorded-interviews/{interview_id}/cancel` | `interviews.manage` | | `200 Interview` (`cancelled`); `link_version` + 1, links revoked | `409 interview-state-conflict` |
| `GET …/recorded-interviews/{interview_id}/attempts` | `interviews.read` | | `200 { items: [ { id, mode, number, status, started_at, deadline_at, ended_at } ] }` (no content) | |

- An AI interview needs no consent to be sent: the candidate grants `interview_recording` in the room or opts out.
- Emails (pack templates, the candidate's locale): the invitation (organization, job title, the link, the expiry, that a human interview can be chosen instead), and to the user who sent it, a notice with a link to the application when the candidate opts out.
- `audit_logs`: `interview.invited`, `interview.resent`, `interview.cancelled`, `interview.opted_out`, `interview.attempt_started`, `interview.attempt_ended`, `interview.expired`, `interview.completed`.

### 7.6 The public room (EE, S3)

The link is `/interview-room/open#token=…`: `base64url(interview_id ‖ link_version ‖ HMAC-SHA256(INTERVIEW_LINK_KEY, …))`, never stored, read from the fragment and removed from the address bar, sent as `Authorization: Interview <token>`. Every token failure, including a stale `link_version`, an unknown ID, and another organization's interview, is the same `401 invalid-token`. Limits: 120 requests per IP per minute, 600 per interview per hour (`429 rate-limited`). Unsafe methods check `Origin` (`403 csrf-rejected`). The routes are on the public route allowlist and take no `AuthContext` (A6).

| Operation | Request | Response | Errors |
| :--- | :--- | :--- | :--- |
| `GET /v1/interview-room` | | `200 { organization_name, job_title, locale, status, notices: { privacy, interview_recording, ai_disclosure } (each `{ version, sha256, text }`), consent: "active" \| "none", attempts: { practice_used, official_used, max_practice, max_official }, current_attempt: Attempt \| null, expires_at }` | `401` |
| `POST /v1/interview-room/consent` | `{ notice_version, notice_sha256 }` | `200`: a `granted` ledger row for `interview_recording`, `source = 'interview_room'` | `409 notice-changed`, `409 interview-state-conflict` |
| `POST /v1/interview-room/opt-out` | | `200 { status: "opted_out" }`; `link_version` + 1; any attempt in progress ends `ended_by_candidate`; every attempt's turns and recordings are deleted | `409 interview-state-conflict` |
| `POST /v1/interview-room/attempts` | `{ mode: "practice" \| "official" }` | `201 Attempt` with the first question | `409 consent-required`, `attempts-exhausted`, `attempt-in-progress`, `interview-state-conflict` |
| `POST /v1/interview-room/attempts/{attempt_id}/answers` | multipart: `client_turn_id`, `question_id`, `start_ms`, `end_ms`, `audio` | `200 { heard: text, next: Question \| null, attempt: Attempt }` | `409 attempt-time-over`, `409 interview-state-conflict`, `413`, `415`, `422 media.*`, `503` |
| `POST /v1/interview-room/attempts/{attempt_id}/end` | | `200 Attempt` (`ended_by_candidate`) | `409 interview-state-conflict` |
| `PUT /v1/interview-room/attempts/{attempt_id}/recording` | the file | `204` | `409 interview-state-conflict` (outside the upload window), `413`, `415`, `422 media.video_not_allowed` |

- `Attempt` = `{ id, mode, number, status, started_at, deadline_at, server_now, question: Question | null, answered, total }`; `Question` = `{ question_id, kind: "question" | "follow_up", text }`. `heard` is the transcript of the answer just sent, shown to the candidate.
- Opting out is available in every state before a final one, and changes nothing about the application (§6.8).

### 7.7 Privacy notices (CE, S1; EE text S3)

Every pack's `interview_recording` notice gains a paragraph, in `en-US` and `pt-BR`, as a new notice version: interview transcripts and recordings, the cited AI draft for the interviewer, that only the candidate's words are evaluated (never their face, voice, or accent), that a person decides, and that withdrawing deletes them. S3 adds `interviews/ai_disclosure.{locale}.md` to every pack: the candidate is talking with an AI system (EU AI Act Art. 50), what it asks, Practice Mode, the attempts, the human interview option, and the right to human review.

### 7.8 Candidate data (CE, each slice for its tables)

- **Export** (consent and privacy spec §7.6): the candidate's interviews with kind, status, dates, transcripts (speaker roles, never the labels), syntheses, attempts without content, and each recording's content type, size, duration, and SHA-256. No signed storage URL ever appears in an export. The portal export adds, per recording, an export recording link of ours, `GET /v1/export-files/interview-recording/{token}`, valid for one hour after the export's completion; the staff export carries no link (staff play a recording through §7.2's route). The staff export lists a synthesis's items only when `interviews::visible_for` returns them for the requesting user (a `privacy.manage` user with a `requested` row, or without `interviews.read`, sees its status only); the candidate export is the candidate's own and lists them all. No staff identity.
- **The export recording link re-checks at each use.** The token is derived, never stored, from the completed export request and the interview. At each use, in one transaction, the route checks that the request is a completed `export` of that candidate's, that it completed less than one hour ago on the database clock, that the interview belongs to the candidate, and that the recording is still set with the candidate not anonymized and no committed erasure; then it reads the object from storage and answers it with `Cache-Control: no-store` and `Referrer-Policy: no-referrer`. Every refusal is the same `404` body.
- **Erasure:** the interviews' content columns become null, segments, attempts, turns, and syntheses are deleted, and every recording is queued in `object_deletions` by its exact key, in the erasure transaction; the rows stay `purged` for counts.
- **Withdrawal of `interview_recording`:** the job `interviews.purge_consent` does the same for that candidate's interviews and ends any attempt in progress. An AI call in flight is discarded by the guard's third step.
- A canary test per slice: a unique value in the transcript text, a speaker label, an official answer, and a practice answer finds none of them in logs, `audit_logs`, `ai_scoring_audit_logs`, job payloads, or Problem Details, and none after erasure.

## 8. Edition split

| Part | Edition |
| :--- | :--- |
| `interviews` and every table of §5, transcripts, recordings, search, syntheses, permissions, export and erasure | CE |
| Copilot pages: upload, speaker roles, transcript, search, player, cited synthesis | CE |
| AI interview invitations, the room's routes and turn loop, attempts and counters, the question planner, the room page | EE, behind the `AiInterviewer` extension (A5) |

Every route is in `ats-api` and in the one OpenAPI document. The Community build's `AiInterviewer` answers every operation of §7.5 and §7.6 with `403 enterprise-feature`, and the frontend hides the "Send AI interview" action when `Me.edition` is `community`. No Community crate names `ats_ee`. The edition parity transcript gains a Copilot upload, roles, search, and a synthesis (S1, S2), and an AI invitation (`403 enterprise-feature` in CE, S3).

## 9. Slices and acceptance criteria

Each slice is one ticket and one pull request. Order: **S1 → (S2, S3) → S4 (after S2) → S5 (after S3, S4)**. Backend engineers take S1 to S3; S2 and S3 run in parallel once S1 is merged. The frontend engineer takes S4 once S2 is merged (its pages build on S1's and S2's contracts) and S5 after S3 and S4. S1 delivers the interview, transcript, recording, and search contract.

"Backend" below means the slice adds no page. Every slice that adds or changes an API operation regenerates `openapi/openapi.json` and `frontend/src/lib/api-types.gen.ts`, so it changes `frontend/` and passes the full gate, existing E2E suite included (§10).

| Slice | Size (changed lines, estimate) | Depends on | Waits for |
| :--- | :--- | :--- | :--- |
| S1 Interviews, WebVTT transcripts, speaker roles, recordings, and keyword search (the API contract) | 2,400 | ATS-004 S1 (`applications`); ATS-004 S3 (stages' panels) | ADR: A1, A2, A3 |
| S2 Copilot scorecard synthesis with candidate-only citations | 1,700 | S1; ATS-004 S3 (scorecard templates) | ADR: A4 |
| S3 AI interviewer (EE): invitations, the room API, practice and official attempts with server timers, the opt-out, the turn loop, and resume-anchored STAR questions | 2,500 | S1; ATS-008 S3 (`transcribe_for_candidate`); ATS-006 S1 (the parsed profile) | ADR: A2, A5, A6, A7 |
| S4 Copilot pages: upload, speaker roles, transcript with keyword search, the player, and the cited synthesis with timestamp jumps | 2,200 | S1, S2; ATS-004 S4 (the application drawer); ATS-004 S5 (the scorecard drawer) | — |
| S5 The interview room (EE), sending AI interviews, and the epic's journey | 2,300 | S3, S4 | ADR: A8 |

### Files and tables shared with epics in flight

Engineers on other epics change these at the same time. Each slice rebases on `main` before its gate and keeps its edits to these files additive.

| Slice | Shared with ATS-004; ATS-005; ATS-006; ATS-008; ATS-011; ATS-012; ATS-015; ATS-021; ATS-023 |
| :--- | :--- |
| S1 | Tables: `applications`, `pipeline_stages`, `scorecard_submissions` (read only; ATS-004 S1, S3 create them), `candidates` (read), `audit_logs` (new actions), `object_deletions` (rows; ATS-002 S7). Files: the role matrix and its snapshot (`crates/ats-core/src/auth/permissions.rs`; ATS-004, ATS-005, ATS-008, ATS-011, ATS-012, ATS-015, ATS-021, ATS-023 add permissions), the `AuditEvent` enum (`crates/ats-core/src/privacy/audit.rs`), the problem types (`crates/ats-api/src/error.rs`), `ContentKind` and the object store (`crates/ats-core/src/storage/`; ATS-008 S3 uploads audio), the local signed download route (A2), the provider list (`crates/ats-core/src/privacy/registry.rs`), the `interview_recording` notices (`crates/ats-core/src/country_packs/*/notices/`; ATS-008, ATS-012, ATS-021 add versions), configuration, the cross-tenant proptest harness, the route coverage test, the edition parity transcript (`crates/ats-diff-oracle/`, a `CODEOWNERS` path), `Cargo.toml` and `Cargo.lock` if A1 or A2 adds a dependency, `openapi/openapi.json`, `frontend/src/lib/api-types.gen.ts`, a new file in `migrations/`. |
| S2 | Tables: `scorecard_templates` (read; ATS-004 S3), `ai_scoring_audit_logs` (rows). Files: the LLM gateway's fake provider rules (`crates/ats-core/src/ai/`; ATS-003, ATS-005, ATS-006, ATS-008, ATS-011 add rules), the scorecard visibility module (`crates/ats-core/src/pipeline/scorecards/`, read through its public function only), `crates/ats-workers/src/lib.rs` (the `interviews.*` jobs; ATS-004, ATS-005, ATS-006, ATS-008, ATS-012, ATS-015, ATS-021, ATS-023 add jobs), `openapi/openapi.json`, the generated types, a new file in `migrations/`. |
| S3 | Tables: `privacy_consents` (the `source` value, a `CHECK` change; ATS-005 S2 adds `application_form`, ATS-008 S1b `screening`), `resume_parses` (read only; ATS-006 S1), `candidates` (the email correction hook in the candidate update, `crates/ats-api/src/routes/candidates.rs`; ATS-005 S2 and ATS-008 S1b hold the same hook). Files: `transcribe_for_candidate` and `AudioInput` (`crates/ats-core/src/ai/`; ATS-008 S3 creates them, A7 adds `audio/webm`), the fake provider, the consent ledger writer, the legal guardrail phrase check (`crates/ats-core/src/jobs/` or where ATS-003 S2 put it; read only), `Extensions` (`crates/ats-core/src/extensions.rs`; ATS-021 S4, ATS-022 register extensions), `crates/ats-ee/`, the public route allowlist, every pack's `interviews/` directory (new), the email templates, `crates/ats-workers/src/lib.rs`, configuration (`INTERVIEW_LINK_KEY`), `openapi/openapi.json`, the generated types, a new file in `migrations/`. |
| S4 | Files: the application drawer (ATS-004 S4; ATS-004 S5, ATS-005 S5, ATS-006 S5, ATS-021 S5 add sections), the scorecard drawer form (ATS-004 S5; ATS-021 S6), a new route `frontend/src/routes/_app/recorded-interviews/`, the locale bundles, `frontend/e2e/fixtures/` (a small committed WebM and WebVTT pair). |
| S5 | Files: the application drawer (S4's section), a new public route `frontend/src/routes/interview-room/`, the locale bundles, the Playwright configuration (Chromium fake media flags, A8), `frontend/package.json` and `frontend/pnpm-lock.yaml` if A8 adds a dependency, `frontend/e2e/fixtures/`. |

### S1. Interviews, WebVTT transcripts, speaker roles, recordings, and keyword search (backend; full gate)

Depends on: ATS-004 S1, ATS-004 S3. Delivers the interview contract that S4 builds against.

1. Migration adds `interviews`, `interview_transcript_segments`, `interview_attempts`, and `interview_turns` per §5.1 to §5.4 (the room writes the last two from S3), under forced row-level security, with `CHECK` constraints on every closed set (every status of §6.1, S3's included), the counter limits, the partial unique index of one `in_progress` attempt, and composite foreign keys that never cascade. The schema test covers the four tables.
2. `interviews.read` and `interviews.manage` in the role matrix, its snapshot, the multi-tenant spec §6.2 table, and `GET /v1/roles`, with the panelist rule of §7.1. An API key never gets either one and gets `403` on every content operation (property test over every key scope).
3. WebVTT parsing (§6.2), pure, with a fixture per error code and per label form (`<v Name>`, `Name: `, an unlabelled cue inheriting the previous label), a Zoom, a Teams, and a Meet export fixture, and a proptest: any cue list rendered to WebVTT and parsed back gives the same segments.
4. The operations of §7.2 with their errors: upload without `interview_recording` consent (`409 consent-required`, nothing stored), roles with no candidate or a missing label, a role change on a `ready` interview (both JSON and index rewritten), a panelist uploading for another interviewer (`403`) or for a stage where they are not on the panel (`403`), an interviewer of the unit not on the panel reading an interview (`404`), and a panelist removed from the panel after uploading: they can no longer read or upload it (`403`), while an `interviews.read` holder still can.
5. Recordings (§6.2, A2): MP4 and WebM accepted by magic bytes, a mismatched or other type refused (`415`), the size limit (`413`) without buffering the whole file in memory, a second upload refused, the recording route answering the full body and a byte range on both the S3 and the local store with `Cache-Control: no-store` and no storage URL in any response, a request after the candidate's erasure committed (while its `object_deletions` row is pending) refused with the one `404`, deletion through `object_deletions` by the exact key, and a deletion held pending while a new upload takes a new key: the pending deletion removes only the old object.
6. Keyword search (§7.3): the semantics, the errors, and the **differential proptest** of §10.
7. The `interview_recording` notice versions of §7.7 in every pack and locale.
8. The candidate data provider for the four tables (§7.8): export, erasure with the recording queued by its exact key, `interviews.purge_consent` on withdrawal, and the canary test for this slice's fields. The export lists each recording's metadata and, for the portal, its export link: the link answers the bytes, and it answers the one `404` after an erasure, after the candidate's anonymization, or one hour after the export completed; the staff export holds no recording link, and no export holds an object-store URL (a search of both exports for the store's URL prefix and the `/v1/files/` route finds nothing).
9. **No automated decision (§6.8):** the source test with a failing fixture per forbidden reference, and the unchanged-application test over this slice's state changes. S2 and S3 extend it.
10. Cross-tenant proptest over the new operations and tables, route coverage, and the edition parity transcript.

### S2. Copilot scorecard synthesis with candidate-only citations (backend; full gate)

Depends on: S1, ATS-004 S3.

1. Migration adds `interview_syntheses` (§5.5) under forced row-level security. The schema test covers it.
2. `ats_core::interviews::synthesis::validate` (§6.3), pure, and the **citation proptest** of §10.
3. The job `interviews.synthesize`: enqueued by setting roles and by S3's final states (through a function S3 calls), and by `POST …/synthesis`; the three steps of the consent guard; the AI audit row; the fake provider rule `interviews.copilot_scorecard` (A4). **Tests:** a scripted answer with a valid citation, a citation of an interviewer segment, a citation of a nonexistent segment, a quote with changed whitespace, an invented quote, and an unknown attribute stores exactly the valid items, with `dropped_items` counting the rest and the stored quotes equal to the segment text; an attribute left without evidence gets `suggested_rating = null`; an answer with a `tone` member fails the schema; consent withdrawn during the call stores nothing (`discarded_consent_changed`); a request without a template gets `409 synthesis-unavailable`; a second request replaces the first; a role change after a completed synthesis deletes it and enqueues a new one (the old items are gone), and a role change while it is `pending` discards it (its job stores nothing when it finds its row gone).
4. The operations of §7.4 with the blind rule: a panelist with a `requested` row sees `{ locked: true }` for another interviewer's interview and the full synthesis for their own; after submitting, the full synthesis; a reader with `scorecards.read_all` not on the panel sees it; `scorecard_submissions` is unchanged by every synthesis (asserted). The staff export follows the same rule: a `privacy.manage` requester with a `requested` row, and one without `interviews.read`, gets the synthesis's status without its items, while the candidate export lists them all.
5. The content-only source test of §6.7 (A4), with a failing fixture per forbidden call.
6. The canary test of §7.8 for the synthesis, the cross-tenant proptest, and the parity transcript.

### S3. AI interviewer (EE): invitations, the room API, practice and official attempts with server timers, the opt-out, the turn loop, and resume-anchored STAR questions (backend; full gate)

Depends on: S1, ATS-008 S3, ATS-006 S1. Delivers the room contract that S5 builds against.

1. The `AiInterviewer` extension (A5): the Community implementation answers every operation of §7.5 and §7.6 with `403 enterprise-feature`; the Enterprise implementation in `crates/ats-ee` does the work. Tests in both editions and the parity transcript.
2. Invitations (§7.5) with the emails through the Mailpit harness, resend and cancel revoking earlier links, `409 interview-already-open`, expiry and `interviews.expire_sweep`, and the contact correction (§6.4): a correction of the candidate's email answers the old link with the same `401 invalid-token`, also after a change back to the first address, and ends an attempt in progress (its turns deleted, its recording queued).
3. The room's authentication (§7.6, A6): the token, `401 invalid-token` for every failure kind (one test each, same body), the rate limits, `Origin`, the public allowlist.
4. Consent in the room: the grant with `source = 'interview_room'` (the append-only table's `CHECK` change only), `409 notice-changed`, no attempt without the grant.
5. **Counters and timers (§6.4):** two concurrent starts give one `201` and one `409`; the fourth practice start and the third official start get `409 attempts-exhausted`; a practice attempt leaves `official_attempts_used` unchanged; with the injected clock, an answer at `deadline_at + 29 s` is accepted and one at `deadline_at + 31 s` gets `409 attempt-time-over` and ends the attempt `timed_out`; the deadline job and the sweep end an abandoned attempt; a second official attempt after a `timed_out` one, and none after a `completed` one. **Revocation barriers (§6.5):** for each of resend, cancel, opt-out, expiry, and a contact correction, held between the claim and the commit of an answer turn, of the plan, and of the attempt recording, the commit writes nothing (no turn text, no plan, no recording attachment), and a recording object uploaded meanwhile is queued for deletion. Expiry is the exception for an answer turn and the plan: it doesn't stop a running attempt (§6.4).
6. **The turn loop (§6.5):** `audio/webm` answers transcribed through the fake provider (A7), the same `client_turn_id` from two tabs transcribes once and returns the same result, two different keys are two turns and each sees the question the other committed, a turn racing the deadline job commits nothing once the job ended the attempt, a clip with a video track is refused (`422 media.video_not_allowed`) with no provider call, a follow-up at most once per question, the end after the last question, invalid offsets refused, the recording upload with a video-track WebM refused (`422 media.video_not_allowed`), an upload at 14 minutes after the end accepted, a retry returning `204` with one stored object, an upload for an attempt not chosen refused after the final state (`409`) with its object deleted, practice turns deleted at the end and never returned by any staff operation.
7. **Questions (§6.6):** with `ai_scoring` active, the plan's anchors name the parsed profile's positions and skills; without it, the parsed profile is never read (asserted on the gateway request) and every anchor is `criterion`; an anchor to a missing position becomes `criterion`; a short plan is completed; a question that fails the guardrail is replaced; a withdrawal of only `ai_scoring` while the plan is being made (test hook) discards the plan and the attempt uses the criterion-only questions.
8. **Final states (§6.1):** `completed` writes `transcript_segments_json` and the index from the completed attempt with `interviewer_ai` and `candidate` speakers and enqueues the synthesis; `incomplete` keeps the attempt with the most answers; every other attempt's turns and recordings are deleted.
9. **Opt-out:** in every non-final state, ends an attempt in progress, deletes attempt content, emails the sender, and leaves the application unchanged (§6.8 test extended to every state change of this slice).
10. The ai disclosure texts of §7.7 in every pack and locale, the canary test for turns (an official answer and a practice answer) and plans (no transcript text in any AI audit payload), the cross-tenant proptest, route coverage.

### S4. Copilot pages: upload, speaker roles, transcript with keyword search, the player, and the cited synthesis with timestamp jumps (frontend)

Depends on: S1, S2, ATS-004 S4, ATS-004 S5.

1. An **Interviews** section in the application drawer: the application's interviews with kind, stage, status, and date; "Upload interview" for `interviews.manage` holders and panelists, with stage, interviewer, the WebVTT file, and an optional recording; each `422` code translated; the consent state shown, with a `409 consent-required` message that tells the user the candidate can grant it in their privacy portal.
2. **Speaker roles** step: each label with candidate, interviewer, or other; save disabled until one is candidate.
3. The interview page `/recorded-interviews/$interviewId`: a `<video>` player (`data-testid="interview-player"`) when there is a recording, the transcript with speaker badges and timestamps, and a keyword search field that highlights matching segments with "previous" and "next" and a match count. Clicking a segment's timestamp seeks the player.
4. **Cited synthesis** beside the transcript: per attribute, the evidence with polarity and the suggested rating, the disclaimer, and each citation as a link. Clicking a citation sets `videoElement.currentTime` to its `start_ms / 1000`, scrolls to the segment, and highlights it. Without a recording, it scrolls and highlights only. A locked synthesis shows the blind-review lock. "Request synthesis" and its pending state.
5. **"Use as my draft"** for a panelist with a `requested` row: opens the ATS-004 scorecard form prefilled with the suggested ratings and the evidence statements as notes; nothing is sent until they submit.
6. E2E `frontend/e2e/interview-copilot.spec.ts` (`en-US` and `pt-BR`, Light and Dark): upload the committed WebVTT and WebM fixtures, set roles, search a word and step through matches, see the synthesis from the fake provider, click a citation and assert the player's `currentTime` equals the cited segment's `start_ms / 1000` (within 0.25 s) and the segment is highlighted; a panelist's locked view; "Use as my draft" prefills and submits as the panelist.

### S5. The interview room (EE), sending AI interviews, and the epic's journey (frontend)

Depends on: S3, S4.

1. **Send AI interview** in the drawer's Interviews section (Enterprise only, hidden when `Me.edition` is `community`): stage, question count, expiry; resend and cancel; the attempt counters and statuses; the "candidate chose a human interview" state.
2. The public room `/interview-room/open#token=…` (`data-testid="interview-room"`): the token removed from the address bar; the AI disclosure, privacy, and `interview_recording` notices; the consent step; **"I prefer a human interview"** visible on every screen of the room, with a confirmation; a microphone check; Practice Mode with the server's 2-minute countdown and "Practice attempts used: n of 3"; the official interview with "Official attempt n of 2", each question as text and read aloud, record, stop, and send, "What we heard", progress, and end; the completion page; the recording upload with retry.
3. The room calls `getUserMedia` with `video: false`, never with a video constraint (a unit test on the media module and an E2E assertion through an init script).
4. The room recording is made seekable before upload (A8).
5. The AI interview's page reuses S4's transcript, search, synthesis, and player.
6. E2E `frontend/e2e/ai-interview-room.spec.ts` with Chromium fake media streams (`--use-fake-ui-for-media-stream`, `--use-fake-device-for-media-stream`) against the Enterprise build (A5), `en-US` and `pt-BR`, Light and Dark: open the emailed link from Mailpit, grant consent, run a practice attempt and assert "Practice attempts used: 1 of 3" and "Official attempt" still 0 of 2, end an official attempt early and assert 1 of 2, complete a second official attempt, assert that starting again is refused, then as staff open the AI interview, click a citation, and assert the player's `currentTime` equals its `start_ms / 1000` (within 0.25 s). A second scenario opts out and asserts the staff state and the sender's email.

## 10. Verification gate

Every slice passes the repository gate (`.claude/skills/verify/SKILL.md`) on its final commit, plus `cargo deny check licenses bans sources`. New dependencies (A1, A2, A8) go to the CTO before they land, with their licenses on the `deny.toml` allow list.

Gate mode: every slice runs the full gate. A backend slice without pages still changes `frontend/` through the regenerated API types.

- **Citation proptest (S2; the epic's gate).** A proptest generates transcripts (1 to 200 segments with random speakers among `candidate`, `interviewer`, `interviewer_ai`, `other`, random texts with accents and whitespace) and model outputs whose citations name existing candidate segments, existing non-candidate segments, nonexistent and negative `segment_id`s, quotes taken from the segment, from another segment, with changed whitespace, and invented. **After `validate`:** every stored citation names a segment that exists in the transcript and whose `speaker` is `candidate`; every stored quote is a substring of that segment's text; every item with an invalid citation is gone and counted; every attribute without evidence has a null rating; the result is deterministic.
- **Search differential proptest (S1; the epic's gate).** A proptest generates transcripts over a small vocabulary with case, accents, punctuation, digits, and hyphens, and queries of 1 to 4 words drawn from it and outside it, stores them, and asserts that the PostgreSQL search's `matches` equal `linear_matches` on the same segments, for every query.
- **Timer and counter tests (S3)** with the injected clock, the concurrent start test, and the revocation barrier tests (each revocation kind held between a turn's, the plan's, and a recording upload's claim and commit).
- **Unchanged-application test and source tests** (§6.7, §6.8; S1, S2, S3).
- `proptest`: WebVTT round trip (S1), zero cross-tenant access (every slice).
- Playwright E2E, each in `en-US` and `pt-BR`, Light and Dark: **Copilot upload, search, cited synthesis, and timestamp jump** (S4); **the room with Chromium fake media streams: practice versus official counters, the opt-out, and the timestamp jump on a room recording** (S5).

| Slice | `FEATURE_MAP.md` row (Feature) | E2E spec or test command | Gate mode |
| :--- | :--- | :--- | :--- |
| ATS-010 S1 | Interviews API: `interviews` with both kinds and the attempt counters, WebVTT transcript upload with speaker labels and candidate roles, `transcript_segments_json` and its search index, optional MP4 or WebM recordings with inline ranged playback, keyword search, `interviews.read` and `interviews.manage` (users only), consent-first upload, export, erasure, and the consent purge | `cargo test -p ats-core -p ats-api -p ats-workers` (search differential proptest, WebVTT round trip, recordings, permissions, canary, unchanged-application test, cross-tenant proptest, parity transcript) | Full (existing E2E suite) |
| ATS-010 S2 | Copilot scorecard synthesis: a cited draft per scorecard attribute where every citation is a candidate segment with an exact quote, no delivery traits, the blind rule, never a scorecard submission | `cargo test -p ats-core -p ats-api -p ats-workers` (citation proptest, scripted fake answers, consent guard, blind rule, content-only source test) | Full (existing E2E suite) |
| ATS-010 S3 | AI interviewer (EE): invitations, the tokened room API, the `interview_room` consent, Practice Mode and official attempts with separate counters and server-side timers, the opt-out to a human interview, audio-only answers transcribed through the gateway, resume-anchored STAR questions with one follow-up | `cargo test --workspace --all-features` (counter race, timers, turn idempotency, video track refusal, plan anchors, opt-out, Mailpit) and `cargo test -p ats-api` (Community `403 enterprise-feature`) | Full (existing E2E suite) |
| ATS-010 S4 | Copilot pages: upload, speaker roles, transcript with keyword search, the player, the cited synthesis with citation clicks that set the player's time to the segment's start, "Use as my draft" | `frontend/e2e/interview-copilot.spec.ts` | Full (UI) |
| ATS-010 S5 | Interview room (EE): AI disclosure and consent, the human interview opt-out on every screen, Practice Mode and official attempt counters, audio-only capture, send AI interview, and the timestamp jump on a room recording | `frontend/e2e/ai-interview-room.spec.ts` | Full (UI) |

## 11. Decisions

### 11.1 Board questions

None. Every acceptance criterion of the epic is in a slice. For the Board's information, reported on the epic issue:

- The Copilot takes the transcript file that meeting tools export (WebVTT, with speaker names), plus an optional recording for playback. Transcribing an uploaded recording would need speaker separation, which the gateway does not give, and the epic's candidate-only citation rule needs to know who spoke. Phase 2 (§12).
- The room is turn-based over HTTPS with the browser's media capture, not a real-time streaming call: it meets the deliverables and the gate (Chromium fake media streams) without a media server. A real-time voice transport is Phase 2. Questions are read aloud by the browser's own speech synthesis and always shown as text.
- A second official attempt is a retry after an attempt that did not complete, never a "best of two".

### 11.2 Architecture decisions for the CTO (ADR)

| ID | Decision needed | What this spec assumes | Tickets it changes |
| :--- | :--- | :--- | :--- |
| A1 | Full-text search of transcripts: the first `tsvector` in the schema, its configuration, an immutable accent-removing wrapper, the GIN index, the query builder, and how the PostgreSQL tokenizer is held equal to §7.3's word rule (hyphens, digits, URLs). | `to_tsvector('simple', <immutable unaccent>(text))` as a generated column; the query as `&` of `simple` lexemes from the same word split; a word rule narrowed where the tokenizer differs, the differential proptest being the arbiter. | S1 |
| A2 | Large and media objects: the new `ContentKind`s (MP4, WebM) and their magic bytes, a streaming `put` (S3 multipart) with `INTERVIEW_RECORDING_MAX_BYTES`, a recording route that reads a byte range from `ObjectStore` and answers it itself (no storage URL leaves the server), the per-upload object keys, and the WebM track reader that refuses a video track. | A streaming `put_stream` on `ObjectStore` and a ranged `get`; a minimal EBML reader of the `Tracks` element, in-repo, bounded. | S1, S3 |
| A3 | Interview visibility and isolation: `interviews::visible_for` as the only path to synthesis content under the blind rule, the panelist rule, `StaffPrincipal` on every content operation, and the source tests of §6.8. | The scorecard source test method of ADR 0008 §4, with a reviewed allowlist of the files that may name interview tables. | S1, S2 |
| A4 | The synthesis: the job and its deduplication, the three steps of the consent guard, the AI audit fields, the fake provider's rule, replacement of a previous synthesis, and the content-only source test of §6.7. | As §6.3 and §6.7; the fake provider answers from a fixture keyed by the job's marker, as ATS-003 S4's `respond_for_marker`. | S2 |
| A5 | The Enterprise boundary of the room: the `AiInterviewer` extension in `Extensions`, its Community implementation, what code lives in `crates/ats-ee`, and how the S5 E2E runs the Enterprise build. | Routes and tables in CE; invitation, attempt, planner, and turn logic in `ats-ee`; the E2E starts `veytor-ee` for `ai-interview-room.spec.ts`. | S3, S5 |
| A6 | The room's session: the link token and key, `link_version` revocation (a resend, a cancel, and the contact correction of §6.4, which the candidate update performs), the rate limits, the public allowlist, synchronous turns (provider calls between two transactions within a request), the turn claim before the provider call, the revocation re-check at every commit, the attempt lock and counters, the deadline job and sweep, the one recording upload window, and the `interview_room` consent source (an amendment of ADR 0004's ledger sources). | As §6.4, §6.5, and §7.6, following ATS-011's link pattern. | S3 |
| A7 | Speech: `audio/webm` (Opus) in `AudioInput` and the OpenAI-compatible adapter, and a deterministic fake transcription for audio a browser recorded (which carries no tags). | The fake provider returns the next answer of a scripted list chosen by a marker in the job title, in turn order. | S3 |
| A8 | A seekable room recording: how the room writes the WebM's duration and cues before upload (MediaRecorder output has neither), with a permissive-license library or in-repo code; and the Playwright Chromium flags for fake media. | A small MIT-licensed EBML library in `frontend/`, or in-repo code; the flags in the Playwright project of the room spec only. | S5 |

This spec is security-sensitive: it adds a public tokened room that writes consent and receives uploads, large media uploads, AI calls on candidate data, a new consent source, and a blind-rule path.

### 11.3 Made in this spec (product)

| ID | Decision |
| :--- | :--- |
| P1 | Content-only: only the candidate's words are evaluated. No camera is requested, no video reaches a provider, and no schema has a member for a delivery trait. |
| P2 | Every AI claim cites the candidate's own words; a citation of anyone else's segment is rejected. |
| P3 | The synthesis is a draft for a person. It never submits a scorecard, moves an application, or feeds a score. |
| P4 | Consent first: no transcript, recording, or AI call without the candidate's active `interview_recording` consent; withdrawal deletes them. |
| P5 | Practice is free of consequences: separate counter, never seen by staff, content deleted when it ends. |
| P6 | Opting out to a human interview is visible on every screen and changes nothing about the application. |
| P7 | Two official attempts mean one retry after an attempt that did not complete, never a choice of the better one. |
| P8 | The room discloses that the candidate is talking with an AI system before anything starts. |
| P9 | The resume anchors questions only while `ai_scoring` consent is active; otherwise the questions come from the job's criteria. |
| P10 | The blind rule covers the synthesis: a panelist who has not submitted never reads another interviewer's draft. |

### 11.4 Assumptions on unmerged contracts

| Contract | Delivered by | Used by |
| :--- | :--- | :--- |
| `applications`, `pipeline_stages`, the application response | ATS-004 S1 | S1 to S3 |
| `scorecard_templates`, `scorecard_submissions` (panels), the blind rule's visibility function, `StaffPrincipal` | ATS-004 S3 | S1, S2 |
| The application drawer | ATS-004 S4 | S4 |
| The scorecard drawer and its form | ATS-004 S5 | S4 |
| `object_deletions` and the erasure transaction's provider hooks | ATS-002 S7 (merged; on `main`) | S1 |
| `LlmGateway::transcribe_for_candidate`, `AudioInput`, `LlmProvider::transcribe`, the fake transcription | ATS-008 S3 | S3 |
| `privacy_consents.source` values `application_form` and `screening` (kept by S3's `CHECK` change) | ATS-005 S2, ATS-008 S1b | S3 |
| `resume_parses`, the scoring parse, the parsed profile's positions and skills | ATS-006 S1 | S3 |
| The fake provider's marker rules | ATS-003 S4 | S2, S3 |

Already on `main`: tenancy, `AuthContext`, `TenantTx`, roles, `Extensions` and the edition boundary (ATS-001); Country Packs with the `interview_recording` notices; the consent ledger, guard, and hash-chained AI audit log (ATS-002 S1 to S6); object storage with signed URLs (ATS-000 S3); the LLM gateway and fake provider (ATS-000 S4, S5); email with the Mailpit harness (ATS-000 S6); the Underway worker; the legal guardrail phrase check (ATS-003 S2); ADR 0008 (lock order, the source test method).

## 12. Phase 2

Beyond the epic's acceptance criteria; no ticket in this epic.

- Transcribing an uploaded recording with speaker separation, so the Copilot works without a transcript file.
- A real-time voice transport for the room (a peer connection to a media server, interruptible questions), behind a transport trait.
- A server voice for questions through a gateway speech capability.
- Statements extracted from interview transcripts as a source of ATS-021's profile consistency.
- Sending an AI interview from a stage-entry automation (ATS-004) and from Autopilot (ATS-013).
- A staff consent request email for `interview_recording`.
- Verifying ATS-006's transcript citations against these transcripts.
- Search across every interview of a unit, and live transcription during a human interview.
- AI Interviewer 360 (live coding reasoning, CEFR language assessment), per the epics pack's Phase 2.

## 13. Glossary additions

Added to `GLOSSARY.md` by this spec's pull request, in a new "Interviews" section.

- **AI interviewer**: the EE public room where a candidate answers resume-anchored STAR questions by voice, evaluated on content only.
- **Candidate-only citation**: a citation whose segment exists in the interview and was said by the candidate; any other is rejected.
- **Content-only evaluation**: evaluation of what a candidate said, never of their face, video, voice, tone, or accent.
- **Copilot synthesis**: the AI draft of a scorecard, per attribute, in which every evidence item cites candidate segments; a draft, never a submission.
- **Human Interview Copilot**: the CE tool that indexes a human interview's transcript and drafts a cited scorecard for the interviewer.
- **Interview (recorded)**: one interview of an application with a transcript in Veytor, either an uploaded human interview (`human_with_ai_copilot`) or an AI interview invitation with its attempts (`ai_autonomous_voice`).
- **Official attempt**: one of at most two attempts of an AI interview whose transcript can become the interview's.
- **Practice attempt**: a 2-minute attempt in the AI interview room that never counts as official and is never seen by staff.
- **Speaker role**: `candidate`, `interviewer`, `interviewer_ai`, or `other`; staff assign it to each speaker label of an uploaded transcript.
- **Transcript segment**: one timed piece of a transcript with its `segment_id`, speaker role, `start_ms`, `end_ms`, and text.
