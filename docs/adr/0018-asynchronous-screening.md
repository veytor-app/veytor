# ADR 0018 — Asynchronous screening over messaging channels

- **Status:** Proposed
- **Spec:** [Asynchronous Audio/Text Screening](../specs/async-messaging-screening.md), §11.2
- **Related:** [ADR 0003](0003-tenant-isolation-and-authentication.md), [ADR 0004](0004-consent-erasure-and-ai-audit.md), [ADR 0007](0007-api-key-writes-and-invitation-issuance.md), [ADR 0008](0008-pipeline-moves-queued-automations-and-blind-scorecards.md), [ADR 0010](0010-candidate-identity-keys-and-proof-of-control.md)

The screening core owns tenant scope, candidate state, suppression, and consent. Provider adapters translate transport contracts. Workers call those adapters with bounded deadlines and hold no database lock across a network call. Both editions use the same contracts.

Three rules hold for the whole design:

- **Time is the database clock.** Every deadline, lease, window and expiry in this ADR is read from PostgreSQL (`now()` or `clock_timestamp()`) in the transaction that decides on it. A failover or a restore from backup is an operator procedure in `docs/deployment/database.md`; this ADR adds no recovery protocol of its own.
- **A stop, a withdrawal and an erasure always commit.** A stop keyword, the answer page's stop, a provider opt-out, a consent withdrawal and an erasure are never refused by a screening rule. The only failures are those of any request: a failed webhook authentication (`401`) or an unavailable database (`503`, so the provider or the client retries).
- **Lock order.** ADR 0004 §1 governs candidate data locks: candidate → application → session → message. The channel account row (A2, A4) comes after the candidate data locks an operation needs, and the address lock (A4) comes last. A transaction that holds the account row or an address lock never waits for a candidate data lock afterwards. Account changes and disable lock only the account row.
- **One address lock with outreach.** The address lock is the advisory lock of [ADR 0017](0017-outreach-dispatch-and-inbound-routing.md) B5, taken after the candidate, application, screening session and screening message locks and before any outreach enrollment or outreach message lock. A transaction that holds the address or number lock waits for no row lock, except on rows of a candidate it already holds `FOR UPDATE`: every writer of those rows locks that candidate first.

## A1. Channel trait and adapters

Define the object-safe, asynchronous `MessagingChannel` in `ats_core::messaging`, using the workspace's asynchronous trait convention. It exposes `capabilities()`, `send(Option<&ChannelAccount>, &OutboundMessage, WindowDecision)`, and `fetch_media(&ChannelAccount, &MediaRef)`. The send result carries an opaque provider ID or the typed outcomes `Retryable`, `Permanent { code }`, and `OptedOut` of spec §7.2. Media returns bytes, normalized media type, and size, or a typed error including unsupported capability. Keep recipient, body, tokens, provider IDs and responses out of error text and debug formatting. The outbound type distinguishes free-form text and templates. The WhatsApp adapter returns a typed refusal, before any provider request, for a free-form message whose decision is `TemplateRequired`; S2 tests that combination against the production adapter. WhatsApp and SMS refuse an absent or wrong-kind account before any provider request. Email takes no account and delegates to the shared `EmailSender`.

Implement provider adapters under `ats_core::messaging::adapters` and put the deterministic recording `FakeChannel` under core testing. Webhook verification and parsing are adapter entry points, separate from outbound capabilities. Verified events use the shared ingress in A2. Reuse the workspace HTTP client stack with a client per adapter, a 3-second connect timeout, and a 15-second total send deadline. Apply a 30-second total deadline to the media metadata and download together. Stream within the spec's 16 MiB limit and apply its type, magic-byte and digest checks. Use configured provider base URLs. Media downloads use HTTPS on an exact configured host with redirects disabled. Use a trusted local HTTPS endpoint for the inspector's media tests.

**Account checks.** Each adapter supplies an account validator that the account write calls outside any database lock before it commits:

- **WhatsApp:** the access token reaches the configured business account through the Graph API, the configured `sender_id` is a phone number of that business account, and the opening templates match (spec §7.3).
- **SMS:** the auth token authenticates the configured account SID, and the configured sender is a number of that account.

The write then commits only when the account's `verification_revision` is still the one it read; otherwise it answers `409 conflict` and the caller retries. A failed check is `422` with the field's pointer, and nothing changes. S1a injects a deterministic validator in tests; S2 and S4 register the production WhatsApp and SMS validators.

**Ownership.** A provider account belongs to one organization. A unique index across organizations covers the normalized `provider_account_id` per `kind` (the WhatsApp business account ID, the Twilio account SID) on every existing account row, active or disabled. For WhatsApp, a second unique index covers a keyed digest (A6, its own domain, no organization input) of the `webhook_secret`, so two organizations never share the app secret that signs their webhooks. A conflict is the same `422` as an invalid value and names no owner. Rows go only with their organization's teardown; nothing is reserved beyond it.

**Routing identity is stable while sessions run.** A `PATCH` that changes `sender_id` or `provider_account_id` of an account with an open session answers `422` with that field's pointer. Changing only a secret keeps the account and its sessions. To move to another number while sessions are open, staff disable the account (A4) and create a new one.

## A2. Webhook ingress and transactional enqueue

The Axum route caps the raw body before parsing: 1 MiB for WhatsApp, 64 KiB for Twilio. A narrowly scoped `SystemTx` lookup by path account ID reads only that adapter's account, its status, its verification revision and its verification material. Verify before parsing, using the adapter's provider contract and constant-time comparison. Unknown, disabled, wrong-kind and unauthenticated accounts get the same `401`. A database failure returns `503`. Both POST routes are on the closed `Origin` exemption list of ADR 0003 §3; the candidate answer page is not.

**Account fence.** Every account row carries `verification_revision`, advanced in the same transaction by every change to its verification material, its routing identity or its status. Mint organization scope from the verified account. In each event's guarded `TenantTx`, after the candidate data locks the event needs, take the account row `FOR SHARE` and require it to be `active` with the revision used for verification; hold it through commit. A rotation or disable that commits first makes the event's transaction write nothing and the request answers `401`. Provider-supplied identifiers supply no tenant authority.

**Provider identity in the payload.**

- **WhatsApp:** an `entry` whose ID is not the account's business account is ignored, and so is a change whose `metadata.phone_number_id` is not its `sender_id` (spec §7.6).
- **Twilio:** the route decodes the form body once, keeps each field's repetitions, and uses that one decoding both for the signature and for routing. A repeated field that the route reads as a single value is the common `401`. `AccountSid` and `To` are checked as spec §7.12 states.

**`messaging::inbound::receive`** uses a guarded `TenantTx` per event. Match by the account and the snapshotted address hash. Lock the candidate, application, session and message in that order, and recheck the routing match under those locks. One inbound provider-message insert establishes ownership of the event using `ON CONFLICT DO NOTHING` against the partial unique index on `(organization_id, channel, direction, provider_message_hash)` for non-null provider hashes. Make state changes and queue writes conditional on a new insert. Session-bound page events have a null provider hash and use the session and turn checks in the same transaction (spec §7.13). Where an authenticated stop keyword has no open session, upsert the suppression without storing the message. Update receipts monotonically within the verified account. The typed core queue interface enqueues last through the existing guarded connection, using the worker's Underway adapter and the protected queue contract of ADR 0008 §2. Return success after commit.

**Reply deadline.** Under the session lock, `receive` and the page compare the session's `reply_due_at` with the database clock. A message at or after it changes no session state and enqueues nothing. A stop keyword still applies the stop. The sweep (A7) persists the expiry.

## A3. Turn fencing, transcription attempts, and audio

**Turn claim.** Schedule each counted inbound trigger with the configured debounce (10 seconds by default, 0–60). A job reads its turn, latest counted trigger and the ordered IDs of the counted inbound messages. A superseded trigger returns before provider work. A current trigger takes an execution claim under the session lock: a fresh `turn_claim_token` and a `turn_claimed_until` lease of 5 minutes on the database clock, committed before any slow work. Each slow step (media download, upload, transcription, scoring, criteria repair) starts only when the lease has at least that step's deadline left, read from the database clock in the transaction that authorizes the step. When it has less, the job first renews the lease to 5 minutes from the database clock, in a short transaction under the session lock that requires its own token and an unexpired lease; a renewal that fails ends the job without further provider work.

**Which prompt a message answers.** An inbound message counts for a prompt only when that prompt can have been seen. Stop keywords are outside this rule and always act at once, and the `resume_reply` rule of spec §6.1 is unchanged.

1. The prompt's message row keeps the database time of its first delivery claim. A retry never changes it.
2. Current prompt never claimed: the message is a late part of the previous answer. It is stored with its body under the previous turn and question and is not counted: no trigger, no score, no advance. Staff can read it.
3. Current prompt claimed, send result not written: the message is stored under the current turn, held and not counted. The transaction that writes the result `sent` settles the held messages by rule 4 and enqueues the turn job for those that count. If the prompt fails for good, the session expires and nothing held is counted.
4. Current prompt sent: the message counts when its `received_at` is not earlier than the first claim, compared at the precision of the provider's timestamp. Otherwise rule 2 applies.
5. Where the channel gives a reply context that names a prompt of the session, that binding decides instead of the time. A context that names an older prompt gives rule 2.
6. The opening follows the same rules: a choice validly bound to the opening that arrives before its send result is held. Before the opening's first claim, and for an unbound message before its result, the message is `ignored`, as there is no previous turn.

**Fenced commit.** After the slow work, under the candidate → application → session → message lock order, recheck all of these:

- the session is open and the recipient is still verified;
- for a WhatsApp or SMS session, its account is `active` (A2);
- the turn and the counted IDs match;
- the execution still holds the claim token, and the lease has not expired.

Every score and turn write is conditional on that token. Commit the decision and its enqueues together. An execution that lost its claim commits nothing of its decision. A current trigger whose lease expired without a committed decision is recovered by the sweep (A7), which enqueues it again whether or not a newer message arrived. Ignored events are outside the fence. Set and clear `resume_pending` under the session lock. Store `ai.discarded_superseded` for discarded provider work with only the identifiers in spec §7.9. Use the consent-change outcome when the consent guard rejects the commit.

**Transcription attempt.** Persist a single transcription attempt per message before dispatch, under the same candidate and session guards, with an attempt deadline of 120 seconds on the database clock. The claimant commits the transcript and its audit together, independently of the turn fence, through the third step of the consent guard (A5). That commit is conditional on the attempt still being in flight. A competing turn retries through the queue while the attempt is in flight and then reuses its result. The sweep marks an attempt whose deadline passed as `failed`, with no second provider request; the answer stays available for staff review (`evaluation_failed`). A late result for a failed attempt writes nothing but its content-free discard audit. The worker holds no lock during the call.

**Upload.** Follow spec §7.10 exactly: commit the upload intent (`media_object_key`, `pending`, `media_upload_start_by` from the database clock) before I/O, start the request only before the start deadline, bound it by `SCREENING_UPLOAD_REQUEST_SECONDS`, and confirm or schedule deletion under the candidate lock. A worker that finds the start deadline passed writes nothing to storage.

- **Bounded cleanup.** An intent that is never confirmed is deleted on a fixed schedule, whatever happened to its worker. Its session ends at the latest at `reply_due_at`. Once the session has ended or the candidate was erased, `media_upload_start_by` plus `SCREENING_UPLOAD_REQUEST_SECONDS` has passed, and the intent is older than `SCREENING_UPLOAD_RECONCILE_MINUTES`, the sweep (A7) writes the two `object_deletions` rows of spec §7.10 (due now, and due one reconcile interval later) and clears the key in one transaction. Nothing waits for the outcome of the upload request. Both rows are scheduled deletion intents of the offers and onboarding spec §7.17, which amends ADR 0004 §7: each carries its due time in `object_deletions.due_at`, `reason = 'upload_reconcile'` and no erasure request, and deletes every version under the key. No request that started before its start deadline can outlive the second pass, so no object outlives it either.
- **Confirmed recordings.** An open-session STOP under §6.1 clears confirmed keys at commit and queues immediately due `disposed` intents without an erasure request in the same transaction. The outbox deletes the objects. Pending uploads follow reconciliation. Otherwise confirmed recordings stay until erasure or retention expiry deletes them through ADR 0004 §7 (spec §7.14).

**Audio downloads.** The three audio operations (spec §7.5 playback, §7.14 export audio link and handover) serve the bytes through Veytor, never a storage URL (spec §7.10):

1. In a short guarded transaction, authorize the request with the route's checks and capture the confirmed key, size and digest.
2. Reserve download capacity (below).
3. Outside any transaction, read exactly that object from storage within 30 seconds, buffer at most 16 MiB, and verify size and digest.
4. In a second short transaction, repeat every route check under the candidate lock (`FOR SHARE`) and then the session, require the same confirmed reference, and write the access audit.
5. After that commit, answer `200` with the verified bytes.

A stop, an erasure, a contact correction or a permission change that commits before step 4 refuses the whole response with the common `404`. Bytes already sent are outside this guarantee.

**Download limits.** The three routes share one non-waiting admission limit per API process. Default budgets per process are 8 concurrent downloads and 128 MiB overall, and 2 downloads and 32 MiB per organization; each download reserves one slot and 16 MiB in both before it opens storage. The reservation lasts until the response body is fully sent, the client disconnects, or the 60-second response deadline from step 4 passes, whichever comes first, and it is released on every error path. An authorized request that finds no capacity gets `503 screening-audio-busy`, reads nothing, and writes no audit. S3 tests saturation with a stalled storage read and with a stalled response, checks that one organization's downloads leave capacity for another and that ordinary API requests still succeed, and checks that cancellation and deadlines return capacity.

## A4. Outbound claim, suppression, and the 24-hour window

Use the claim, send and fenced result pattern from ADR 0008 §2. Claim for 45 seconds on the database clock, with the 15-second total dispatch deadline from A1. In the guarded claim transaction, lock rows in the common order with `SKIP LOCKED` on the message, and apply the candidate, session, and suppression checks and the terminal exceptions in spec §7.8. For WhatsApp and SMS, also take the session's account row `FOR SHARE` and require it to be `active`. Count each claim against the five-attempt limit and issue a fresh token only when work can start. Fence the result on organization, message, sending state and claim token. Write the content-free outcome for a successful dispatch even if erasure invalidated the claim. Email uses the message ID for provider idempotency. Record the documented possibility of a repeated send after an ambiguous provider result (spec §7.8).

For a prompt (`question`, `follow_up`, `resume`) of a session whose `reply_due_at` has passed on the database clock, mark the message `skipped` (`session_ended`) instead of claiming it; the sweep expires the session.

**Suppression is serialized with starts and sends.** Every suppression writer, session start, outbound claim, and opt-out takes a transaction-level advisory lock keyed by (organization, channel, address hash). The opt-out paths are a stop keyword, the page's stop, and a provider `OptedOut`. Each takes the lock after the domain row locks it needs and rechecks suppression under it. So after a suppression commits, no start, claim or send on that address commits, through any candidate or account. A claim committed before the suppression keeps its bounded dispatch (ADR 0008 §2). The terminal acknowledgement exception of spec §7.8 holds.

**Provider opt-out.** An `OptedOut` result writes the suppression (`provider`) and ends the session `opted_out` (spec §7.8). Its write needs no claim token: it upserts the suppression for the claimed address even when the message's claim was lost, and ends the session only if it is still open.

**The service window.** Choose the window decision under the final claim guards, from the database clock and the session's `last_inbound_at`. At or after the boundary, mark free-form work `skipped` (`window_closed`) and, only when the session is open and has a current prompt, enqueue the resume template in the same transaction that sets `resume_pending`. Give the dispatcher the remaining window time with the claim, measured from a monotonic clock read before the database read. Immediately before dispatch, refuse if the dispatch deadline would pass the end of the lease or of the free-form window. Leave the message recoverable, so a later claim applies the then-current decision. Recover deliverable messages without live jobs after 15 minutes using the scheduled sweep.

**Disable.** Disabling an account commits `disabled`, the new verification revision and the account audit in one short transaction that locks the account row exclusively and touches no candidate data. From that commit:

- the account's webhooks get `401` (A2);
- its claims refuse, including the terminal exceptions;
- turn work and page actions on its sessions commit nothing, except the page's stop: the stop and its suppression row commit whatever the account status (A9).

The sweep (A7) then expires its open sessions (`delivery_failed`) and marks their pending messages `skipped` in bounded per-organization batches, skipping contended candidates and revisiting them on its next run. Until the sweep has expired a session, it keeps its application slot (`409 screening-session-active`). A claim committed before the disable keeps its bounded dispatch.

## A5. Transcription through the gateway

Give `LlmProvider` a transcription capability and expose it to screening only as `LlmGateway::transcribe_for_candidate` under the purpose `interview_recording`. It uses the three steps of ADR 0004 §2 as merged:

1. A first guarded transaction calls the consent guard and runs the session check of spec §7.9, then takes the ticket.
2. The call runs outside any transaction.
3. The committing transaction runs the guard and the session check again.

The ticket and the recheck at commit order a withdrawal against the call. A withdrawal that commits first makes step 3 discard the result and write `ai.discarded_consent_changed`.

The ticket names the message. The turn job reads that message's confirmed object (A3) within 30 seconds and 16 MiB, verifies size and digest against the message row, and passes `AudioInput { organization_id, candidate_id, bytes, media_type, seconds, language_hint }` (spec §7.10). The fourth argument to the gateway is `check: &dyn AttemptCheck`. It checks the remaining attempt time immediately before dispatch. The gateway checks both IDs against the ticket and refuses a ticket for another organization, candidate or purpose before dispatch. Label the input as untrusted candidate data. Route through the organization's existing provider configuration and budget and rate controls. Budget transcription in equivalent input tokens at 50 per second, rounded up with a minimum of one and reserved before dispatch. Use the same estimate for accounting when the provider returns no usage. Bound the provider request to 60 seconds within the 120-second attempt of A3, and check the remaining attempt time before dispatch. The request is not retried inside the gateway: one attempt makes at most one provider request, and an ambiguous timeout is a failed evaluation. Audit with `feature` and `llm_purpose` set to `screening.transcription`, using identifiers and metadata from spec §7.10. Store transcript text only on the message.

The OpenAI-compatible adapter uses `LLM_TRANSCRIPTION_MODEL` (default `whisper-1`). Other adapters return a typed unsupported-capability result without a network request. The fake transcribes only the fixture's `VEYTOR_FAKE_TRANSCRIPT` OpusTags comment and returns a typed fixture error if it is absent. The text and audio paths then share the same scoring input and evaluator.

The staff handover (spec §7.14) stays bound to the phone revision that its own identity check recorded, and refuses a missing or stale revision.

## A6. Keyed routing and suppression hashes

Provision a dedicated 256-bit secret, `SCREENING_HASH_KEY`, independent of the provider, encryption, and page-token keys. Hash canonical addresses with HMAC-SHA256 over a versioned address domain, the organization UUID, channel and the canonical address. Normalize phones using the identity domain's E.164 rules and email using its case-normalized address. For the digest only, a phone first takes its Country Pack's canonical mobile form, because WhatsApp can report a Brazilian mobile without its ninth digit. For message IDs, use a distinct versioned domain, organization UUID, channel, account ID, and the provider's exact case-sensitive ID bytes. Include lengths for variable-width fields. Hash a provider reply context and receipt through the same account-scoped message-ID function, so they match the outbound ID. Validate provider IDs at adapter ingress without lowercasing or trimming them. Store the full 32-byte digest only.

Apply the database-backed key check of ADR 0010 §2 with its own screening domain. A process whose key does not match the stored check refuses to start screening work, so two keys never write digests side by side and no opt-out is missed.

Erase routing and message hashes alongside the session data. Keep the candidate-independent suppression digest so erasure cannot restore permission to message a later import. Back up the hash key through secret management and keep it stable across routine encryption and page-key rotation. Because suppression rows lack raw addresses, a digest-key replacement needs a versioned lookup that keeps every old suppression key. That is an explicit migration outside this epic; replacing the key in place would lose opt-outs. If the key is lost or compromised, suspend screening delivery until an approved replacement preserves suppression enforcement.

## A7. Scheduled expiry and the idle assertion

Schedule `screening.expire_sweep` every 15 minutes, dispatching guarded work one organization at a time in bounded batches that skip contended candidates. Each item rechecks its condition under the usual locks and the database clock. The sweep:

- expires open sessions at their `reply_due_at` (`no_reply`);
- expires open sessions of disabled accounts (A4);
- writes the cleanup of unconfirmed upload intents (A3);
- marks expired transcription attempts `failed` (A3);
- re-enqueues current turn triggers whose execution lease expired without a decision (A3);
- re-enqueues deliverable messages with no live delivery job (A4).

Turn jobs end after processing their trigger. There is no per-session timer or worker waiting for the next reply.

The S5 fixture queries the test database through its verification role, with `$1` bound to the organization UUID and `$2` to the session UUID. Underway stores a job's input under `step_input`:

```sql
SELECT NOT EXISTS (
    SELECT 1
    FROM underway.task AS task
    WHERE task.state IN ('pending', 'in_progress')
      AND task.input -> 'step_input' ->> 'organization_id' = ($1::uuid)::text
      AND (
          (task.task_queue_name = 'screening.turn'
           AND task.input -> 'step_input' ->> 'session_id' = ($2::uuid)::text)
          OR
          (task.task_queue_name = 'messaging.deliver'
           AND EXISTS (
               SELECT 1
               FROM messaging_messages AS message
               WHERE message.organization_id = $1
                 AND message.session_id = $2
                 AND message.id::text = task.input -> 'step_input' ->> 'message_id'
           ))
      )
) AS session_queue_idle;
```

Underway represents delayed and retry-waiting work as pending. S5 checks, with one job of each queue enqueued for the session, that the predicate is false while the job is pending, so the probe cannot pass by reading the wrong field. Assert terminal session state and wait for this predicate in the same fixture through its bounded verification assertion. No production staff or candidate route exposes queue rows.

## A8. Test inspector

Provide a reusable library and test executable in `crates/ats-channel-inspector`. Use the real adapters with redirected provider base URLs and synthetic credentials. Fixture-owned listeners bind loopback port zero and pass their actual addresses to the test process. The Playwright server launcher starts the inspector, reads its bound endpoints from its readiness output, and supplies them to the API and workers before startup. Use the same startup path locally and in CI. The library lets Rust tests start a fresh instance per fixture. Keep the test binary out of release build targets and images. The inspector records messages, serves deterministic media and templates, and drives the replay, window, and full-loop journeys in spec §10.

## A9. Answer-page, opening-choice and export-audio tokens

Use a required `SCREENING_PAGE_TOKEN_KEY` when screening messaging is configured. Use the spec's separate HMAC domains for the page, the WhatsApp quick-reply choice and the export audio link (spec §6.2, §7.13, §7.14). Encode UUIDs as 16 bytes, the choice digit as ASCII, and tokens as unpadded base64url. Validate exact decoded lengths and compare MACs in constant time. Build page and choice tokens only inside outbound dispatch and keep placeholders in storage; build export-audio tokens only while building the candidate export. A button choice must also satisfy the opening, contact, enrollment and grant checks of spec §6.2 and ADR 0010. A valid MAC alone cannot grant consent.

Deliver page links with the token in the fragment. Remove the fragment when the page loads, keep the token in memory, and send it in `Authorization: Screening` only. Use no cookie, the configured `Origin` on unsafe methods, and the spec's 60 requests per IP per minute. Recheck open session state, the account fence (A2) and current recipient status at use under the guarded tenant scope. The page's stop skips the account fence: the stop and its suppression row commit whatever the account status (A4). The page's read is the exception to the open-session and account checks: it stays available after a session ends, and is refused only when the link may be in another person's hands (spec §7.13). Keep credentials out of telemetry, logs and stored message bodies.

Rotation is a configuration change. It invalidates every outstanding page link, button payload and export audio link at once, with no grace key, as `docs/deployment/messaging.md` states. A candidate whose link stopped working uses the chat, or staff start a new session.
