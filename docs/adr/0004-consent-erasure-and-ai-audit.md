---
status: proposed
---

# Consent guard, append-only records, the AI audit hash chain, the privacy portal, and erasure

Veytor promises that no AI touches a candidate's data without that candidate's own opt-in, and that every AI evaluation leaves a record that cannot be changed without detection. The same candidate may ask at any time for every copy of their personal data to be erased. These promises pull against each other: an append-only, hash-chained log must survive erasure, and the AI Act asks deployers to keep the logs of high-risk systems, while GDPR and LGPD ask them to erase personal data on request.

This ADR decides how the consent guard is enforced, how append-only tables are protected, how the AI audit chain is built and verified, how candidates sign in to the privacy portal, and how erasure and the retention sweeper work. `docs/specs/consent-privacy-and-ai-audit.md` owns product behaviour and follows this ADR on these contracts. It builds on ADR 0003: tenant isolation, `TenantTx` and `SystemTx`, token storage, the `Origin` check, and `Extensions` apply unchanged.

## Decision

### 1. One lock order: the candidate row first

Consent grants, withdrawals and expiries, the commit of an AI result, erasure, and the retention sweeper all change what may happen to one candidate. Each of them starts its transaction by locking that candidate's row:

- writers of the consent ledger and erasure take `SELECT … FROM candidates WHERE organization_id = $1 AND id = $2 FOR UPDATE`;
- the commit of an AI result takes `FOR SHARE`, so two results for one candidate can commit at once, but never while a withdrawal or an erasure is in flight;
- the sweeper takes `FOR UPDATE SKIP LOCKED` (section 7).

Every other lock comes after the candidate row. With one order there is no deadlock between these paths, and the database, not timing, decides which of two racing actions happened first.

Organization and business-unit settings writers use `FOR NO KEY UPDATE` for those rows. Retention updates can hold those locks while waiting on a candidate. A portal operation that already holds the candidate lock can still insert an audit row or a session because its foreign-key checks take compatible `FOR KEY SHARE` locks on the organization and business unit.

### 2. The consent guard: a proof before the read, a proof again at the commit

**Types.**

- `require_active_consent(&mut TenantTx, BusinessUnitId, CandidateId, Purpose) -> Result<ConsentProof, ConsentError>` lives in `ats-core`. It locks the candidate row (section 1) and checks the spec's definition of an active consent on the injectable clock.
- `ConsentProof` has private fields and no public constructor, and it is neither `Clone` nor `Copy`. It names the organization, the business unit, the candidate, the purpose, the `consent_id` of the grant, and the identity of the transaction that produced it. Every `TenantTx` gets a random transaction identity when it begins, and each function that takes a proof first checks that the proof belongs to the transaction it is given (`ConsentError::ProofFromAnotherTransaction` otherwise). So a proof cannot outlive its transaction.
- `ConsentProof::ticket(&self) -> ConsentTicket` gives an owned, `Send` value for the time between the two transactions (below). A ticket names the same organization, unit, candidate, purpose and `consent_id`. It authorizes the AI call only, never a database write.

**Where it is required.**

1. **Reading candidate data for AI.** The repository functions that read candidate data for an AI feature (`ats_core::privacy::ai_inputs::*`) take `&ConsentProof` and return `CandidateAiInput`, a type with no public accessor to its text. The functions that read candidate data for a staff screen are separate and return ordinary types.
2. **The gateway.** `LlmGateway::complete_for_candidate(ctx, &ConsentTicket, request, check: &dyn AttemptCheck)` is the only way a `CandidateAiInput` becomes an `UntrustedInput`. The gateway checks that the ticket's organization equals the call context's organization and that every candidate input in the request was read for the ticket's candidate, and it authorizes every outbound attempt again (the amendment below). `LlmGateway::complete` keeps working for text that is not candidate data.
3. **The commit.** The function that stores an AI result and appends its audit row (`ats_core::privacy::ai_audit::append`) takes a `ConsentProof` produced in the committing transaction (below).
4. **Jobs.** An AI job opens its `TenantTx` from its payload's organization (ADR 0003 §1) and calls the guard before anything else (REL-03). A refusal ends the job without a gateway call, writes `ai.skipped_no_consent`, and completes the job instead of retrying it.
5. **The database.** A `BEFORE INSERT` trigger on `ai_scoring_audit_logs` refuses a row whose `consent_id` is not a `granted` ledger row of the same organization, candidate and purpose, or is not the latest ledger row for that pair. A composite foreign key `(organization_id, candidate_id, purpose, consent_id)` to `privacy_consents` makes a mismatched reference impossible. Expiry and the minimum notice version stay in the application check, because they depend on the injectable clock and on the Country Pack.

The type rules make the right path the easy one, but Rust cannot stop feature code from copying text it read for a staff screen into `complete`. Review enforces that rule (a candidate field never reaches `LlmGateway::complete`), and so does the spec's proptest: the fake provider records every input and fails when a candidate's canary arrives without an active consent.

**Two transactions, never one around the AI call.** An AI call takes seconds. Holding a transaction, and the candidate row lock, open that long would block every consent change for that candidate and pin a pooled connection. So an AI operation runs in three steps:

1. **Before the call:** a `TenantTx` runs the guard, reads the inputs with the proof, takes a ticket, and commits.
2. **The call:** `complete_for_candidate` with the ticket, outside any transaction.
3. **The commit:** a new `TenantTx` runs the guard again, which locks the candidate row `FOR SHARE`. If the new proof's `consent_id` equals the ticket's, the result and its audit row are written and committed. Otherwise the result is discarded: nothing is stored, no audit row is written, and `ai.discarded_consent_changed` is written to `audit_logs` (with the purpose and both consent IDs, never the result).

**A withdrawal during the call.** The candidate row lock orders the two commits:

- If the withdrawal commits first, step 3 sees it and discards the result. The provider has already received the data, but it did so under a consent that was active when the call began; the result is never stored or used.
- If the result commits first, it was covered by an active consent at the moment of its commit, which is the spec's rule. The later withdrawal stops every future use.
- A withdrawal followed by a new grant during the call also discards the result, because the `consent_id` differs. The candidate agreed again, but not to the call that was already running.

**Every outbound attempt is authorized again (amendment of 2026-12-16).** One gateway call can send the candidate's data more than once: the first request, its transport retries after a backoff, and one schema repair attempt with its own retries. A ticket checked once before the first request would let a retry that follows a withdrawal by seconds send the data again. So:

- **The gateway owns the consent check, from its own ticket.** Before every outbound attempt the gateway itself opens one short `TenantTx` on its pool (the one its budget store already uses), for the ticket's organization, and runs `require_active_consent` for the ticket's unit, candidate and purpose, which locks the candidate row first (section 1). The attempt is allowed only when the new proof's `consent_id` equals the ticket's. The gateway never takes an authorization result from its caller, so a check built for another candidate or another grant cannot authorize the call: the consent part always comes from the same ticket the gateway matched against the inputs (**Where it is required**, item 2).
- **The gateway also owns the source binding of ADR 0016 A3.** For `resume.extract`, `resume.ocr`, `fit.embed` and `fit.explain`, the ticket carries the bound source document and, for embedding and explanation, the bound application and exact scoring parse. In the same transaction, right after the consent check, the gateway itself re-reads them as ADR 0016 A3 requires. No caller can skip that re-read or replace it: the caller's check below runs after it and can only narrow. `embed_for_candidate` follows every rule of this section, as `complete_for_candidate` does.
- **Expiry is judged at the end of the authorization.** The gateway reads the clock only after the last lock of the authorization is taken (the candidate row, the bound rows and any lock of the caller's check), immediately before the commit, and the grant must still be active at that time. A grant that expires by time while the authorization waits for a lock therefore refuses the attempt, with no new ledger row needed.
- **The caller gives the gateway one more check, which can only narrow.** `complete_for_candidate(ctx, &ConsentTicket, request, check: &dyn AttemptCheck)` takes a required argument; a feature with nothing to add passes `NoFurtherCheck`. There is no variant of the call without it. `AttemptCheck` has one method, `async fn check(&self, tx: &mut TenantTx, proof: &ConsentProof) -> Result<(), AttemptRefusal>`. The gateway calls it after the consent check passes, in the same transaction, with the candidate row already locked, so the consent state and the feature's state are read at one point in time. It runs only on the transaction it is given: it never opens another transaction and never acquires another connection. It locks its own rows after the candidate row and the bound application and parse, in the order its own ADR names (ADR 0011 section 5: the job's calibration). It can only refuse or let the attempt continue; it never runs when consent or the binding refused. For a candidate explanation, ADR 0011's target gate runs its predicate on that transaction, in the order candidate, bound application and parse, job, with its digest and association checks unchanged; its own entry point stays for its other callers.
- **The order of one attempt.** Provider resolution and budget admission (the attempt's reservation) come first, then the authorization transaction, which commits and returns its connection to the pool, then the hand-off of the request to the adapter, with nothing awaited in between. A wait for budget can therefore never sit between an authorization and its send, as in ADR 0016 A3. No lock and no connection is held across the provider call. This runs before every outbound attempt of the call: the first request, each transport retry (after its backoff), the schema repair attempt, and each retry of that repair (after its backoff).
- **A refusal sends nothing and keeps its reason.** The call ends at once with `CandidateCallError::AttemptRefused { reason, sent }`, and the refused attempt's reservation is released. `reason` is `Consent` (withdrawn, expired, or replaced by a new grant), `Superseded` (the binding of ADR 0016 A3 no longer holds), or the caller's check's own typed reason (for example a calibration change under ADR 0011 section 5). `sent` lists the committed usage IDs of the attempts already sent, in dispatch order. The caller handles it by reason:
  - `Consent` before any attempt was sent is a guard refusal at the start of a job (section 2, item 4): no result and no audit row, `ai.skipped_no_consent` with the purpose, and the job completes instead of retrying.
  - `Consent` after an attempt was sent is a discard (step 3 above): nothing is stored and `ai.discarded_consent_changed` records the usage IDs in `sent`.
  - A feature reason always follows that feature's own finalization contract, with the usage IDs in `sent` (ADR 0016 A3: the supersession outcome, then a new evaluation under the current input). It is never recorded as a consent outcome.
  - A failure of the authorization transaction itself (database unavailable, lock timeout) is not a refusal, and the failed attempt sends nothing and releases its reservation. Before any attempt was sent, the call fails with a retryable error, as for any transient error. After an attempt was sent, the call ends with `CandidateCallError::AuthorizationUnavailable { sent }` and makes no further attempt: the caller records the one outcome ATS-006 §4 requires for a dispatched call, under the call's original key, with the usage IDs in `sent`, and sends nothing again while it finalizes.
- **What it does not cover.** A withdrawal that commits after the check of an attempt and before the provider has the request does not stop that attempt; its result is discarded at the commit, as above. The check bounds the window to one attempt, never to the whole call. A durable, candidate-linked record written before each dispatch is not part of this decision and is deferred past v1; the specs of ATS-006 and ATS-008 state that limitation.
- **Tests.** With the recording fake provider and the injectable clock:
  - **Every attempt boundary.** For each boundary of one call (the first request, a transport retry after its backoff, the schema repair attempt, and a retry of that repair after its backoff), a control with the consent unchanged reaches that boundary and the provider records the attempt. The same run with the consent withdrawn just before that boundary records no request from it on; so does a withdrawal followed by a new grant. The send count is asserted at every boundary, not only at the end.
  - **A mismatched check.** The call's ticket names candidate A; the caller passes a feature check built for candidate B, whose grant stays active. After A withdraws, the provider records zero further requests.
  - **A stale binding with a passing check.** The ticket names candidate A, whose grant stays active; A's current scoring parse changes after the ticket was issued, and the caller passes `NoFurtherCheck` (and, in a second case, a check for an unchanged application). The provider records zero requests from that point on, for an explanation and for an embedding.
  - **Expiry under a lock.** A grant with an expiry; another transaction holds the candidate row while the clock passes the expiry, then releases it. The waiting authorization refuses the attempt, no new ledger row exists, and the provider records zero requests.
  - **Authorization failure after a send.** The first request is sent and answered; the authorization of the repair attempt times out on a lock. The call ends with `AuthorizationUnavailable` carrying the first attempt's usage ID, the caller records one terminal outcome under the original key, and the provider records no further request.
  - **Typed refusals.** A feature check that refuses after one sent attempt returns its own reason and that attempt's usage ID, and the caller records no consent outcome.
  - **Budget before authorization.** Budget admission is held behind a barrier, a withdrawal commits, then admission is released: the provider records zero requests and the reservation is released.
  - **Nothing held across the call.** With a pool of one connection, the fake provider holds the first request behind a barrier; a withdrawal commits on that one connection while the request is held, which shows that the authorization transaction committed and released both the candidate lock and its connection before the send. The same run with a calibrated candidate explanation (consent, binding and the job check in one transaction) completes on that one connection. With a normal pool, a withdrawal that is already waiting for the candidate row when the authorization reaches the job check commits after the authorization; the authorized attempt is sent, and the next attempt is refused.

### 3. Append-only tables: triggers, privileges, and detection

`privacy_consents`, `audit_logs`, and `ai_scoring_audit_logs` accept `INSERT` and `SELECT` only.

- **Triggers.** One function, `talvoro_append_only()`, raises an error with SQLSTATE `55000` and the table's name. Each append-only table has a `BEFORE UPDATE OR DELETE … FOR EACH ROW` trigger and a `BEFORE TRUNCATE … FOR EACH STATEMENT` trigger that call it. They stop every change from the application, from a later migration, and from an operator's `psql` session, unless someone first removes the trigger.
- **Privileges.** The migration revokes `UPDATE`, `DELETE`, and `TRUNCATE` on these tables from `PUBLIC`. When an install runs the API as a role other than the table owner, as the Board's staging environment does, the deployment grants that role only `SELECT` and `INSERT` on them. Then even a removed trigger does not let the API change a row. The deployment documentation and the staging configuration list the three tables.
- **What the owner can still do.** A role that owns a table can disable or drop its triggers. PostgreSQL has no way to stop an owner short of a superuser's event trigger, and ADR 0003 forbids superuser roles at run time. So in an install where the API's role owns the tables (the default single-role install and CI), the triggers stop mistakes, and detection covers deliberate changes:
  - `ai_scoring_audit_logs` is hash-chained (section 4), so a changed, removed, or inserted row is reported by verification.
  - `privacy_consents` and `audit_logs` are not chained in this epic (see *Considered options*).
- **At startup** the API checks whether its role can `UPDATE`, `DELETE`, or `TRUNCATE` any append-only table (`has_table_privilege`). If it can, it logs one warning that names the tables and says that the triggers are the only protection. It does not refuse to start: a single-role install is supported.
- **Migrations.** No migration after the one that creates an append-only table may change or delete its rows. A schema test lists the append-only tables and fails unless each has both triggers, enabled (`pg_trigger.tgenabled = 'O'`). A later change to such a table's columns is additive and reviewed as a change to this ADR.
- **Erasure needs no exception.** None of the three tables holds candidate PII: the ledger and the compliance audit trail reference candidates by ID only, and the AI audit log keeps its personal data in a separate table that is not append-only (section 5). Erasure therefore never updates or deletes an append-only row.

### 4. The AI audit hash chain

**Scope: one chain per organization.** Verification answers for one controller, and the compliance export covers one organization. One chain per candidate would make a removed candidate's whole chain disappear without a trace; one global chain would serialize every tenant's appends.

**Columns added to `ai_scoring_audit_logs`:** `chain_seq` (`bigint`, `UNIQUE (organization_id, chain_seq)`), `prev_hash` (`bytea`, 32 bytes), `row_hash` (`bytea`, 32 bytes), `input_digest` and `payload_digest` (`bytea`, 32 bytes each; section 5). `weights` is stored as `text` holding the exact JSON bytes that were hashed, not as `jsonb`, because `jsonb` reorders keys and rewrites numbers.

**The head.** `ai_audit_chain_heads (organization_id PRIMARY KEY, chain_seq, row_hash)`, under row-level security like any tenant table. It is not append-only: each append moves it forward.

**Appending.** In the commit transaction of section 2, after the guard:

1. `SELECT chain_seq, row_hash FROM ai_audit_chain_heads WHERE organization_id = $1 FOR UPDATE` (created on first use with `chain_seq = 0` and a `row_hash` of 32 zero bytes).
2. The new row gets `chain_seq = head.chain_seq + 1`, `prev_hash = head.row_hash`, and `row_hash = SHA-256(prev_hash ‖ encoding(row))`.
3. The row is inserted and the head updated in the same transaction.

The head lock serializes appends within one organization only for the few milliseconds of these statements; the AI call happens before the transaction (section 2). Organizations never wait for each other.

**Canonical encoding.** A versioned binary encoding defined in `ats-core`, not JSON canonicalization, so no new dependency is needed and nothing depends on how `jsonb` stores values:

- the domain tag `talvoro.ai-audit.v1`;
- then each field, in a fixed order, as a 4-byte big-endian length followed by its bytes: UUIDs as their 16 bytes, timestamps as 8-byte big-endian microseconds since the Unix epoch (PostgreSQL's precision), integers as 8-byte big-endian, text as UTF-8, `weights` as its stored bytes, and the two digests as their 32 bytes;
- the fields are every column except `prev_hash` and `row_hash`.

A new column means a new tag (`…v2`), and verification reads the version from a `chain_version` column.

**Algorithm:** SHA-256 (`sha2`, already a dependency).

**Verification** (`POST /v1/ai-audit-logs/verify`) reads the organization's rows in `chain_seq` order, in batches, in a `TenantTx`. It reports the first entry where any of these fails:

- `chain_seq` is not the previous one plus 1 (a removed row is reported at the first row after the gap);
- `prev_hash` is not the previous row's `row_hash`;
- `row_hash` does not match the recomputed hash;
- the payload check of section 5 fails.

At the end, the last row's `chain_seq` and `row_hash` must equal the head's; otherwise a removed last row is reported at the head. It runs on demand only, so it may read the whole chain; batches keep memory flat.

**Anchoring** outside the database is not part of this epic. The compliance export (section 8) includes the head's `chain_seq` and `row_hash`, so a data protection officer who keeps each export holds an outside copy of the head. A scheduled anchor (for example to a write-once object) can come later without a format change.

### 5. Erasure and the AI audit log: personal data in a separate, erasable payload

The chained row keeps what the AI Act's record-keeping asks for and holds no personal data. The personal data lives next to it and can be erased.

- **Chained row** (`ai_scoring_audit_logs`, append-only): IDs, purpose, `consent_id`, feature, gateway purpose, provider, model, prompt version, weights (criteria names and weights, which describe the job, not the person, in a `talvoro.ai-audit.v1` row; in a `talvoro.ai-audit.v2` row of `fit.score` or `fit.explain`, criterion IDs, sources, weights and the calibration version only, with no name: a job-owned criterion's name is in the payload's structured name map, and a calibration criterion has no name in either, resume matching spec A6 and ADR 0011 sections 6 and 8; v1 rows keep their stored bytes and hashes byte for byte, are never rewritten to the v2 form, and verify unchanged, which A6's v1 verification test covers), the usage record, the trace ID, the time, the chain columns, `input_digest`, and `payload_digest`.
- **Payload** (`ai_audit_payloads`, keyed by the entry's ID, row-level security, not append-only): the `outcome` (scores and the quotes that back them) stored as the exact JSON bytes that were hashed, and a 32-byte random `salt` drawn for that entry.
- **Digests.** `input_digest = HMAC-SHA-256(salt, canonical inputs)` and `payload_digest = HMAC-SHA-256(salt, outcome bytes)` (`hmac`, already a dependency). With a random salt per entry, the digests reveal nothing about the inputs: a short or guessable quote cannot be confirmed by hashing guesses.
- **Erasure** deletes the candidate's payload rows. The chained rows stay, unchanged, so the chain still verifies, and the record that an evaluation happened, with which model and under which consent, survives erasure as the AI Act requires. Once the salt is gone, the digests can never be linked to the person again.
- **Payload check in verification.** For each entry with a payload, `payload_digest` must match. An entry with no payload is reported as broken unless its candidate is anonymized; then it counts as erased, and verification returns the number of erased entries.
- **Export** (spec §7.5) includes each entry's payload while it exists, for every entry the export's other rules include. An entry that another rule leaves out stays out whole, chained row and payload alike, and is counted where that rule says so: for example an entry tied to a document under a previous address (resume matching spec §4). The next bullet narrows only what an included entry carries.
- **Calibrated outcomes in a candidate export (the Board's export decision of 2026-12-12).** A candidate export omits the generated explanation prose of an AI audit outcome that the export includes and that used a job calibration, which the outcome's own entry records: its payload holds a non-empty `calibration_criteria`, or its chained `weights` hold, in the `components` member that ATS-006 A6 adds (ADR 0011 section 6), a criterion entry whose `source` is `calibration`. Either branch alone suffices. The earlier top-level criteria list of `Weights` carries no `source` and decides nothing (ADR 0011 section 8; job calibration spec §6.10 item 7). The export keeps the payload's other fields: the scores and structured outcome, the criterion IDs, and each `calibration_criteria` entry's `criterion_id` and `text_mac`, never the salt. The omission belongs to the export alone. The stored outcome bytes, the salt, `input_digest`, `payload_digest` and the chained row are unchanged. The payload check of verification still runs over the stored bytes, and the chain verifies. The rule applies always, before and after any privacy correction of a criterion, on every candidate export route, and the ATS-006 evaluation provider applies the same omission to its explanations (ADR 0011 section 8). It needs no lookup outside the entry, no correction state and no check of the prose. Each route re-checks the export's authorization in the transaction that reads the providers, under the candidate lock the registry already takes (spec §7.5). The omission never brings back an entry that another rule of the Export bullet leaves out: a calibrated entry tied to a document under a previous address stays out whole and counted. Erasure, the digests and verification stay as this section states.

### 6. The privacy portal: a candidate principal outside `AuthContext`

- **Tables** (row-level security; tokens as ADR 0003 stores them: 32 random bytes, SHA-256 only, looked up by indexed equality):
  - `portal_links`: organization, business unit, candidate, `token_sha256` (unique), `email_sha256`, `message_id`, `created_at`, `expires_at` (24 hours), `used_at`.
  - `portal_sessions`: organization, business unit, candidate, `token_sha256` (unique), `email_sha256`, `evidence_message_id`, `created_at`, `idle_expires_at`, `absolute_expires_at`. Like staff sessions, the idle expiry is extended at most once per minute.
- **System-scope functions** (named functions in `ats-core`, ADR 0003 §1):
  - `portal::links::candidates_for_link(organization_slug, email)`: the organization and every non-anonymized candidate with that email in it. Email is one of two proofs of control: a candidate with a phone and no email signs in with a one-time code instead (ADR 0010 section 5), and every link, code and session is bound to the key it proved (ADR 0010 section 6);
  - `portal::links::redeem(token_hash)`: in one `SystemTx`, it filters out used and expired links before locking the candidate row `FOR SHARE`. It then locks the still-unused link row and reads the injectable clock again to check expiry when marking the link used. A session opens only if the candidate is active and still holds the key the link proved (ADR 0010 section 6). This lock order ensures that a link that expires while waiting is refused and that concurrent redemptions can open only one session;
  - `portal::sessions::authenticate`: locks the candidate `FOR SHARE` and re-reads the session to check its expiry and email digest. An email correction revokes the candidate's links and sessions in the correction transaction, so changing the address back cannot restore them.
  - expired links and sessions are deleted by the existing purge job.
- **The principal.** The `PortalContext` extractor in `ats-api` reads only the `__Host-talvoro_portal` cookie. It calls `authenticate` and gets a `PortalPrincipal` (organization, unit, candidate, session ID, session creation time) and a `TenantScope` that `ats-core` mints, exactly as it does for staff sessions. A portal handler rechecks the session expiry and email digest in its `TenantTx` under the candidate lock, using `FOR SHARE` for reads and `FOR UPDATE` for writes. Portal repository functions take `(&mut TenantTx, &PortalPrincipal)` and filter on `organization_id`, `business_unit_id`, and `candidate_id`.
- **Separation.** `AuthContext` reads only `__Host-talvoro_session` and `Authorization: Bearer`; `PortalContext` reads only `__Host-talvoro_portal` and refuses a request that carries a Bearer key. Every `/v1/portal/*` route takes `PortalContext`, and no other route does. So a portal session cannot reach a staff handler and a staff session cannot reach a portal handler, whichever cookies the browser holds. The spec's test checks this over every operation in the OpenAPI document.
- **Cookie:** `__Host-talvoro_portal`, with the staff cookie's attributes (`HttpOnly; Secure; SameSite=Lax; Path=/`, no `Domain`).
- **CSRF:** the existing `Origin` check covers every unsafe portal request, because none carries a Bearer key. The link token travels in the request body; the page reads it from the URL fragment, so it reaches no server log.
- **Evidence.** `EmailSender` sends each link with a Message-ID that Veytor generates and stores on the link. The session copies it, and each consent row the session writes stores it as `evidence_message_id`. A session opened by a one-time code copies instead the evidence ID that Veytor minted for that one candidate and that proof, a random value that is never shared by two candidates and whose only link to the challenge is an erasable row (ADR 0010 sections 5 and 7); the challenge has no `message_id` column.
- **Throttling** reuses the PostgreSQL fixed-window counters of ADR 0003 §2 with their own key prefix, and the same client IP rule.
- **Recent sign-in** for erasure compares the session's `created_at` with the injectable clock.

### 7. Erasure and the retention sweeper

**A registry of candidate data.** `ats_core::privacy::registry` holds one `CandidateDataProvider` per module that stores data about candidates:

```rust
pub trait CandidateDataProvider: Send + Sync {
    /// Tables this provider owns that have a `candidate_id` column, or whose rows it erases.
    fn tables(&self) -> &'static [&'static str];
    /// This module's section of the candidate's export.
    fn export<'a>(&'a self, tx: &'a mut TenantTx, candidate: &'a CandidateRef) -> BoxFuture<'a, Result<ExportSection, PrivacyError>>;
    /// Removes the candidate's personal data from this module's tables and returns the stored
    /// objects to delete.
    fn erase<'a>(&'a self, tx: &'a mut TenantTx, candidate: &'a CandidateRef) -> BoxFuture<'a, Result<Vec<ObjectKey>, PrivacyError>>;
}
```

- The registry is a static list in `ats-core`; every module that stores candidate data lives in `ats-core` and registers there. The Enterprise build stores no candidate data.
- A schema test lists every `public` table with a `candidate_id` column and fails unless a provider claims it or an explicit list in the test keeps it on purpose, with a reason. In this epic that list holds only `privacy_consents`, which stores no PII and is the proof that past processing was lawful. A provider may erase only some columns and keep the row, as the spec's §5.8 requires for candidates and privacy requests.

**One transaction, and an outbox for objects.** Erasure runs in one `TenantTx`:

1. lock the candidate row (section 1); if it is already anonymized, return the original receipt and stop;
2. call each provider's `erase`; the candidate provider sets every PII column to null and sets `anonymized_at`; the request provider removes `message` and `response`; the AI audit provider deletes the payloads (section 5); the portal provider deletes every link and session;
3. write a `withdrawn` ledger row for every active consent. The row carries the requester's evidence, except for a grant with source `screening`, whose withdrawal carries the grant's own `evidence_message_id` (the ID of the message that made the choice);
4. insert one `object_deletions` row per returned object key (organization, erasure request, object key, created time), and enqueue the Underway job `privacy.delete_objects` with `enqueue_using` on the same transaction;
5. complete the privacy request and write `erasure.completed`;
6. commit.

The database change, the list of objects to delete, and the job that deletes them commit together or not at all.

- The job's payload is `{ organization_id, erasure_request_id }`: no object key, no PII. It reads its rows, calls `ObjectStore::delete_permanently` for each (deleting a missing object counts as done), and deletes each row once its object is gone. Underway retries failures. An object that cannot be deleted does not stop the others: its row records the failed attempt and the time of the next one, which both this job and the scheduled deletion run wait for. The sweeper re-enqueues the job for any organization whose `object_deletions` rows are older than one day, so a lost job cannot leave an object behind.
- Object keys contain no PII (spec §4), so the outbox holds none.
- Until the job runs, a deleted object can still exist for seconds. Signed URLs issued earlier expire within one hour (ATS-000). The receipt is issued at the commit, because from then on Veytor no longer reads that data.

**Legal hold.** Under a hold, erasure in one transaction locks the row, writes the `withdrawn` rows, and records the request as `scheduled` with `execute_after`. The sweeper runs the steps above on that date.

**The retention sweeper.**

- **Scheduling.** A daily Underway job, `privacy.retention_sweep`, on `RETENTION_SWEEP_SCHEDULE`. It calls the system-scope function `privacy::sweep::organizations_due(now)`, which returns only the organizations that have due work (partial indexes on `candidates (retention_until) WHERE anonymized_at IS NULL`, on grants' `expires_at`, and on scheduled requests' `execute_after`). For each, it enqueues `privacy.sweep_organization` with the organization ID only. One organization's failure is retried on its own and never blocks another.
- **Tenant scope.** `privacy.sweep_organization` gets its `TenantScope` from `ats-core`'s sweep function, which mints it for the organization in its payload. All its work runs in `TenantTx`s, under row-level security.
- **Batches.** Each batch is its own transaction. The steps that work on candidates select them by state, in ID order, and each selection continues after the last candidate of the one before: `… WHERE organization_id = $1 AND id > $after AND id <> ALL($failed) AND <the step's condition> ORDER BY id LIMIT $limit FOR UPDATE SKIP LOCKED`. A step ends only when a pass from the first candidate selects nothing. Consent expiry takes at most 100 candidates in one transaction. A scheduled erasure and a retention erasure take exactly one (ADR 0014 A11), then run the same erasure function as a request. For retention, the condition is `anonymized_at IS NULL AND retention_until <= $now` with no live `talent_pool` grant and no erasure scheduled for later, checked again after the candidate is locked. A candidate whose erasure fails stays due and is left out for the rest of the run (`$failed`).
- **Crash resumption.** The sweeper selects work by state and stores no position, and every batch commits on its own. After a crash, the next run finds exactly the work that is left. It skips nothing and repeats nothing, because finished candidates no longer match the query.
- **Concurrency.** `SKIP LOCKED` lets two sweeper runs split the work, and it skips a candidate that a portal erasure is erasing right now. Both paths lock the row first and check `anonymized_at`, so a candidate is anonymized once and has one receipt. A skipped candidate is picked up by a later pass or the next day's run.
- **Clock.** The job takes `now` from the injectable clock, so tests move time instead of waiting (REL-03).

### 8. The Enterprise seam for compliance export packs

- `ats-core` adds a `ComplianceExporter` trait to `Extensions`: `export(&self, &mut TenantTx, ComplianceExportRequest) -> BoxFuture<Result<ComplianceDocument, ComplianceError>>`. The Community implementation returns `ComplianceError::EnterpriseFeature`, which the route maps to `403 enterprise-feature` (ADR 0003 §5).
- The route `POST /v1/compliance-exports` is defined in `ats-api` for both builds and appears in the single OpenAPI document. It checks `privacy.read` and opens the `TenantTx` before it calls the trait.
- The data the packs need is read through public read functions in `ats-core` (`privacy::reports::*`), which take `&mut TenantTx` and are tested in the Community workspace. The Enterprise implementation in `ats-ee` only assembles them into a pack. It runs no SQL of its own.
- `ats-ee` depends on `ats-core` as before; no Community crate learns about the packs.

## Considered options

- **Crypto-shredding the AI audit payload** (encrypt each candidate's payloads under a per-candidate key and delete the key on erasure). The ciphertext could then stay inside the chained row. Rejected: it needs key management on every install (`SECRETS_ENCRYPTION_KEYS` is optional today), the per-candidate keys are themselves a table whose deletion must be trusted, and the ciphertext stays in backups next to a key table that may also be restored. Deleting a separate payload row is simpler and is a real deletion.
- **Updating the chained row on erasure** (null the outcome and recompute the chain from that row on). Rejected: rewriting history is what the chain exists to detect, and it would need an exception to the append-only rule.
- **A chain per candidate.** Rejected: erasing or removing a candidate would remove the whole chain with no trace left.
- **RFC 8785 JSON canonicalization.** Rejected: it needs a new dependency, and `jsonb` does not keep the bytes that were hashed. A fixed binary encoding over stored bytes is simpler and stable.
- **Holding one transaction across the AI call.** It would make the guard and the commit one check. Rejected: it holds a pooled connection and the candidate row lock for the whole call, which blocks the candidate's own withdrawal.
- **Only a check at the commit, none before the call.** Rejected: candidate data would reach the provider without any consent check, which breaks the spec's rule that no AI touches the data without consent.
- **One consent check per call, none per attempt.** Rejected (amendment of 2026-12-16): a transport retry or a schema repair attempt after a withdrawal would send the candidate's data again under a consent that no longer exists.
- **An optional per-attempt callback.** Rejected: a candidate call without it would silently keep the gap. The further check is a required argument, and the gateway runs the consent check itself.
- **A caller-built gate that returns the authorization.** Rejected: the gateway cannot tell which candidate and grant such a result was checked for, so a gate built for another candidate could authorize the call. The gateway derives the consent check from its own ticket, and a caller can only add checks that narrow it.
- **Hash-chaining `privacy_consents` and `audit_logs` too.** It would make deliberate changes by a table owner detectable there as well. Deferred: every audited action would take a per-organization lock. The triggers and the separate-role deployment protect them now; the chain module of section 4 is generic, so chaining them later is a migration and a reviewed change to this ADR.
- **A separate `NOLOGIN` role that owns the append-only tables**, so that the API role can never drop their triggers. Rejected for now for the reason ADR 0003 rejected a `BYPASSRLS` role: creating roles needs privileges a small install does not grant. A deployment that wants it can do it with the separate-role setup described in section 3.
- **Portal sessions as rows in `sessions` with a principal kind.** Fewer tables. Rejected: every staff lookup would have to exclude candidates, and one forgotten check would let a candidate act as staff. Separate tables, cookies and extractors make the two principals unable to meet.
- **Deleting objects inside the erasure transaction.** Rejected: object storage is not transactional, so a rollback after a deletion would lose data that the database still references, and a slow storage call would hold the candidate row lock.

## Consequences

- Every AI feature in later epics uses the three-step flow of section 2 and `complete_for_candidate`; feature code never calls `complete` with candidate text. Reviews check this, and each feature's tests run the fake provider's canary check.
- A result that loses its consent while its AI call runs is discarded, and its tokens are still spent. This is the price of storing nothing a candidate has withdrawn from.
- Each attempt of a candidate call costs one short transaction before it is sent (the per-attempt authorization). The number of attempts per call is already bounded by the retry and repair limits of the gateway, so the cost is bounded the same way.
- In a single-role install, a person with the database owner's password can disable the append-only triggers. The AI audit chain detects changes to that log; changes to the consent ledger and the compliance audit trail are not detected in this epic. The deployment documentation recommends a separate runtime role, as the Board's staging environment already uses, and the startup warning names the tables while the API's role can still change them.
- Appends to the AI audit log are serialized per organization by the head row. At one append per AI result this is not a bottleneck.
- Verification reads the whole chain of an organization; its time grows with the log. Incremental verification (from a stored, verified checkpoint) can come later without a format change.
- Erasure leaves stored objects for the seconds until the outbox job runs.
- Deployments that run the API as a separate role grant it only `SELECT` and `INSERT` on the three append-only tables. The deployment documentation says so, and the slice that creates the tables states it in its pull request so that operators update their grants when it merges.
- Every table a later epic adds with a `candidate_id` column needs a registered provider, or the schema test fails.
