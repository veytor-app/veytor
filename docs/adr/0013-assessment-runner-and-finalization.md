---
status: proposed
---

# Assessment runner credentials, deadlines, and stage progression

The [ATS-011 specification](../specs/assessments-and-disc.md) defines the assessment journeys and API behavior. This ADR resolves the implementation decisions in §11.2. The assessment runner, queue jobs, and scoring live in Community Edition and use the same OpenAPI contract in both editions.

## Scope in 1.1.0

Version 1.1.0 ships the assessment runner without the signing registry, the
maintenance gate, and the release protocol. One key signs the links, and an
update stops the server. This section wins over A1 to A4 of this ADR, over the
[database runbook](../deployment/database.md#assessment-signing-registry-and-maintenance-gate),
and over the specification wherever they differ. Everything it does not name
stays as written.

**Why.** The left-out parts let an operator rotate the key or update a serving
fleet without interrupting an attempt. They bring five database roles, two
schemas, and a separate validator and release service, and they restrict the
runner to the protected role layout. An installation with one or two database
roles could then not use assessments at all. The authorization of a request
does not depend on them: the MAC, the link version, the recipient digest, and
the submission state decide it, under row locks in PostgreSQL.

**Left out of 1.1.0**

- The signing registry with its roles and routines, key fingerprints, operator
  rotation, and retired origins with their static page and edge cutover.
- The maintenance gate and its fence, incidents, planned drains, emergency
  closure, delivery worker registration, drain evidence, the validator, and the
  release service.
- The cancel reason `maintenance_interrupted` and the invitation state
  `link_revoked`. Nothing writes them, so the schema and the API do not name them.
- The dispatch rules that depend on a worker's signing capability.
- `ASSESSMENT_RUNNER_ENABLED`, `ASSESSMENT_LINK_GENERATION`, and
  `ASSESSMENT_RUNNER_ORIGIN`. These settings do not exist.

**What applies instead**

1. **One setting.** `ASSESSMENT_LINK_KEY` is 32 random bytes in base64url,
   without padding, and has the same value on every instance. It is optional. An
   invalid value refuses the start.
2. **Without the key the runner is off.** The server starts. The runner API,
   and staff send, resend, and share, answer the `503 service-unavailable` of
   A1 and change nothing. Templates, staff reads, cancellation, and voiding keep
   working. A `send_assessment` run and a queued invitation stay pending and are
   charged no attempt; the existing sweeps offer them again.
3. **One or two database roles.** The runner works with one role and with two,
   and needs no role or grant of its own. Version 1.1.0 does not support serving
   the protected layout, with or without assessments.
4. **The credential.** The token keeps the format of A1. `signing_generation`
   stays in the table and in the MAC and is always 1, so a later registry can
   start from it without a new token format. Links use the public origin of the
   installation, as the other candidate links do.
5. **Lock order.** There is no fence and no signing-generation lock. A runner
   write takes cutoff admission, then the save-ordering lock, then the row locks
   of A3. Every other assessment operation starts with the row locks of A3. All
   runner transactions share one first step in the code, where a gate can be
   added later.
6. **The overdue monitor of A2 stays,** without its maintenance cases.

**Two limits, which the release notes state**

- **The timer runs during an update.** `deadline_at` does not move while the
  server is stopped. An attempt whose cutoff passes meanwhile is finalized as
  `timed_out` with the answers saved before the stop. To let the candidate try
  again, staff void that result and send the assessment again.
- **A changed key ends every open link.** Each one answers
  `401 invalid-token` from the next start on. The staff view cannot show it: it
  keeps the last delivery state. Staff resend or share the link of each open
  assessment. A started deadline does not move.

No page lists the attempts in progress across an installation, so operators
plan updates and key changes for a quiet hour.

## A1. A credential for one submission

### Runner enablement

`ASSESSMENT_RUNNER_ENABLED` defaults to `false` in both editions. With it off,
the API and workers may start without signing configuration. Public runner
endpoints return `503 service-unavailable` with `Retry-After` and
`Cache-Control: private, no-store`, without doing credential or tenant-data
lookups. Template management and authorized staff reads, cancellation, and
voiding remain available. Turning the flag off on a serving deployment
requires the planned drain or emergency cancellation procedure in A2. It
cannot leave started attempts waiting for signing-dependent work.

Configure the expected database layout explicitly for the API and each worker.
Verify the layout and installation identity against the connected database before
serving. For a protected deployment, require readable matching local bindings and
the startup role, routine allowlist, and effective queue privilege checks in the
[database runbook](../deployment/database.md#assessment-signing-registry-and-maintenance-gate).
Missing or unexpected metadata keeps the process paused. This applies with the
runner disabled.

With it on, each API and signing-dependent worker must have a 32-byte
`ASSESSMENT_LINK_KEY`, a positive `ASSESSMENT_LINK_GENERATION`, and a canonical
`ASSESSMENT_RUNNER_ORIGIN` (HTTPS scheme and authority, no credentials, path,
query, or fragment). Require the protected role layout. The registry must contain exactly one active singleton whose generation, SHA-256
key fingerprint, and origin match all three local settings. Require a readable
durable maintenance gate and check its state under the fence for operations
covered by A2. A planned drain still permits admitted attempts to finish.
Invalid or unreadable startup state with the flag on prevents that process
from serving runner or issuing credentials. Deployment ingress returns the
same retry response when it cannot reach an enabled replica. During operation, an unavailable
or mismatched registry also disables issuance on the affected instance. A
credential rejected on an otherwise enabled instance still follows §7.5.

After normal staff authentication and authorization, manual send, resend with
or without email, and share all return the same Problem Details
`503 service-unavailable` with whole-second `Retry-After` and
`Cache-Control: private, no-store` when runner issuance is disabled or unavailable.
For staff and stage-entry issuance, delivery claims and claim recovery, and
the final delivery guard, take the shared maintenance fence and freshly read
the committed gate state and deployment phase before signing admission or
tenant entity locks. Require open admission. A closed or unreadable gate
refuses new issuance and provider handoffs even when the local signing
settings still match. Hold the fence through the guarded transaction. A
planned drain still admits runner writes and scoring for started attempts.
Refused staff issuance leaves submission, link version, deadline, delivery
state, issuance audit, and queue unchanged. Before a closed deployment can
enter the changing phase, the database transition requires committed
validator evidence that all previously admitted provider handoffs have
completed or can no longer start. This evidence binds the closed incident,
gate and configuration revisions, and the complete worker inventory
recorded at closure. The [database runbook](../deployment/database.md)
defines the worker-only registration and admission routines and the
validator-only snapshot read and evidence write routines. It binds drain or
termination evidence to an authenticated process instance and its registration
in the closed snapshot.

Only capable workers consume assessment invitation work or dispatch pending
`send_assessment` runs. A capable worker is enabled and has verified the
protected layout and active signing settings. Filter or route both initial work
and recovery to capable workers. If capability is lost before delivery claim
or stage-entry issuance, leave the work durably pending without recording a
delivery claim, charging an attempt, or scheduling ordinary failure retries.
Check maintenance admission, then signing admission before making those changes. If a worker has already
leased the queue task when capability is lost, positively acknowledge that
dispatch as deferred under the queue's lease fence, using ADR 0008 §2. This
retires the dispatch from the live set without marking the business work
complete or consuming a failure retry. Recovery uses the original run ID or
the original invitation generation and link version. Preserve any earlier
claim and its normal fenced recovery, including its original attempt charge.
When no capable worker exists, hold just assessment work until one becomes
available. Other stage automations keep their own consumers and retry behavior. Apply
the ordinary and assessment dispatch rules in ADR 0008 §2 to existing
transition-wide jobs as well as newly queued work. Re-enabled workers resume
through the normal guarded claim and run checks using the original run ID.

Use a derived HMAC-SHA256 credential as in spec §7.5. Encode the submission UUID as 16 bytes and the link version and signing generation as fixed-width, big-endian integers. Authenticate all three fields in the `assessment-link` domain and encode the payload and MAC with unpadded base64url. The API and invitation worker require the same 32-byte `ASSESSMENT_LINK_KEY` and its generation. The token stays out of persisted records, queue payloads, logs, and exports.

Keep the active generation, key fingerprint, and canonical public runner origin in PostgreSQL. A deployment operator rotates the key or origin through an operator-only maintenance command. The command authenticates with a dedicated database maintenance role authorized to change the deployment signing registry. Grant the API and worker roles execution of a fixed database routine that reads and takes the shared lock on the singleton registry row for the caller’s transaction. The routine runs with an owner limited to that registry, uses qualified object names and a fixed search path, and accepts no arguments. Revoke public execution. Keep the registry and its routines in a dedicated, non-public schema outside the deployment guide’s bulk grants. A dedicated non-login role owns that schema and its objects. The operator’s maintenance role requests rotation through the protected gate routine. The gate owner alone can invoke the private registry rotation routine during the matching closed incident and changing deployment revision, after taking the maintenance fence. A planned change must finish draining before rotation. The deployment guide specifies the bootstrap and effective grants. API and worker roles have schema usage and execution of the fixed lock-and-read routine only. They cannot write registry tables, create objects in the schema, execute rotation, or inherit or assume the owner or maintenance roles. Create or replace registry routines and install the restrictive grants in one transaction. Before an upgrade changes the schema or reapplies grants, pause runner requests, invitation issuance, and signing-dependent workers across all replicas and drain in-flight work as specified in the database deployment guide. Keep them paused through the effective-privilege checks for all deployed runtime identities. Resume only after those checks pass. Apply the same checks before initial enablement. The signing registry requires separate runtime and privileged roles when the runner is enabled. Tenant roles, including organization owners, sessions, and API keys cannot confer maintenance authority. No HTTP route exposes this operation. Under the exclusive generation lock, the maintenance transaction advances the generation monotonically and records the fingerprint of the new key. Keep retired fingerprints and reject reuse of any prior key. Store only fingerprints of the random keys. Startup fails closed on a configuration that does not match the active generation and fingerprint. Running instances also check their configured generation and fingerprint against the active record in credential transactions. Those transactions take a shared lock on the active-generation row before tenant data locks. Rotation takes the exclusive lock and touches no tenant rows, so its commit is the revocation boundary even across overlapping deployments. Issue links only for the active origin. To replace or retire the current origin, atomically activate the replacement origin and rotate to a new key and generation before serving the retirement page on the old origin. Keep every retired invitation hostname under durable operator control, including its DNS and TLS, for as long as previously issued URLs can be opened from old messages. The deployment runbook must prohibit transferring or abandoning these names. Serve the assessment route there as a static page that directs candidates to contact their recruiter. The page makes no API calls, requests no candidate data, and neither reads nor forwards the fragment. Serve the active runner HTML with `Cache-Control: no-store` for browsers and intermediaries and keep runner navigations out of service worker caches. Invalidate cached runner HTML at the edge before declaring a cutover complete. The deployment runbook verifies these controls and keeps the retired hostname serving the static page. The active runner hides questions and answers and disables edits and sends when the document becomes hidden or leaves the page. On initial load, resume, or history restoration, only a fresh request to the same origin that verifies the active origin and credential may restore sensitive content or enable input. If validation fails transiently, keep the content hidden while retrying with backoff. On confirmed revocation or retirement, clear displayed and in-memory data and the tab credential, stop queued writes, and show the contact-recruiter state. An unreadable response cannot validate display or writes. During an ambiguous submit, §7.6 of the assessment spec takes precedence: keep only the credential and unchanged pending submit for recovery in the current visible interval, hide sensitive content, and disable ordinary writes. While the tab remains visible, start a network-only current-state check within 20 seconds of the start of the last successful check. Authorization to display questions and answers or send edits expires 30 seconds after that successful check started, measured on the browser's monotonic clock. Recheck the deadline before displaying sensitive content or admitting an ordinary write. At expiry, hide content and disable editing, autosaves, and new submits, including when the candidate is idle. The only write allowed after display expiry is the single pending-submit replay authorized by fresh recovery status in the same visible interval (§7.6 of the assessment spec). A failed, delayed, or superseded check cannot extend the interval. At expiry, invalidate outstanding display checks. Keep the content hidden until a check started after expiry confirms the same origin and credential. Apply the same rule when a suspended document resumes. Confirmed revocation clears the credential and pending data immediately. Use independent, bounded per-submission budgets for authenticated state reads, ordinary writes, and submits (§7.5 of the assessment spec). Shared-IP limits on invalid credentials and infrastructure overload protection still apply. Ordinary state checks do not spend another submission’s quota or consume capacity reserved for submits. Startup and live credential transactions verify the configured origin alongside the key and generation. Rotation revokes every prior generation, including links already delivered, and preserves started attempts' deadlines.

Rotation requires the changing revision to be visible from an earlier
committed transaction. The database checks its own top-level transaction
identity at the rotation boundary, including the closed installation revision
for generation zero.

Manual send, resend (including no-email resend), staff share, and eligible stage-entry send take shared signing-generation admission before locking any tenant entity row. While holding admission, require the local key fingerprint, generation, and runner origin to match the active registry before taking tenant entity locks. A mismatch aborts issuance without changing the submission, link version, deadline, delivery state, audit, or queued work. A staff request can retry on an instance with the active configuration. A stage-entry run remains retryable under its existing run identity and cannot be marked sent by the stale worker. Hold admission through commit or rollback and record the generation read under that lock on the submission in the issuance transaction. Enqueue each invitation in the issuance transaction with the organization ID, submission ID, issued generation, and link version. Keep that issuance identity on every retry. Derive the provider idempotency key from the submission ID, issued signing generation, and issued link version in an assessment-invitation namespace. Each retry of that issuance uses the same opaque key and each resend uses a distinct key. Use the key only in provider request metadata that the transport guarantees is excluded from the delivered message. Omit it from message headers, tags, and MIME. Where there is no separate provider channel, omit it and apply the existing duplicate-delivery bound. Generate a random Message-ID independently of the key and internal identifiers, and keep it stable for that issuance wherever the adapter controls the Message-ID. A new emailed issuance starts with zero attempts and an empty claim slot in the same transaction that writes its identity and delivery state and enqueues its job. A share or no-email issuance also clears prior claim state, attempt count, and frozen message fields, and queues no email. Freeze the delivery route and all provider-visible message inputs before the first send: sender, recipient, reply-to, tags, subject, body template with its link placeholder, base URL, and a stable Message-ID. Freeze the other adapter-generated message fields needed to reproduce the request, including the SMTP Date header and MIME boundary when applicable. Use a generic localized subject and body with a short instruction and the runner link. Omit organization, job and assessment names, candidate names, timing, and application details from prose, display names, and optional provider tags or headers. Use only the routing metadata the transport requires. The recipient can still see routing addresses, the generic invitation, and the original runner hostname and link if the terminal transition races handoff. The application cannot recall those fields once handed to the provider. Keep the frozen inputs in the issuance's tenant-scoped delivery state with the existing privacy and erasure rules. Bind the route to an immutable provider account and endpoint identity, including the provider region or SMTP relay when applicable. A route identifier must never be reused or repointed to another identity. Keep the identifier and binding without provider credentials. Credential renewal may resolve the route only to the same account and endpoint. Require provider verification of account identity or trusted credential provisioning that binds the renewed credential to that account at issuance. A route label, endpoint, and sender alone do not establish account identity. The send consumes the exact credential version verified for the frozen identity or an immutable transport bound to that credential. The adapter cannot resolve a mutable alias again between verification and delivery. If that verified transport is unavailable, apply the same failure policy. If the adapter cannot verify a binding, fail the delivery through the existing failure policy without making a send call. Clear the frozen message inputs once the issuance can no longer be retried. Reconstruct the link in memory from the issuance at each attempt. Persist no credential or rendered body containing the link. A change to the job title, pack, sender, or provider configuration must never change the retry request or send it to another provider account under that key. Resolve the frozen account, endpoint, and sender through the shared EmailSender adapter. A retry uses that exact sender, including the SMTP envelope sender where applicable. Adapters accept these frozen values on this delivery path. If the frozen account, endpoint, or sender is unavailable, use the existing delivery failure policy without falling back to the current defaults. Transports without deduplication can deliver duplicates after an acknowledgment is lost, bounded by the five-attempt limit in ADR 0008 §2. The worker checks the job's identity against the submission and the active generation before it claims delivery or derives a link. A job that no longer matches the current issuance exits without writing to its replacement. Claim only an eligible pending issuance or an eligible sending issuance whose claim has expired by the database clock. Under the issuance fence, replace the claim token and deadline and increment the existing attempt count in the same update. Reuse the frozen request and idempotency key. A live claim cannot be taken over. When the attempt count is already five, end the delivery and clear its claim and frozen inputs without a provider call. The tenant-scoped recovery sweep re-enqueues eligible pending and expired-claim issuances with no live job, using their original issuance identity and the recovery schedule of ADR 0008 §2. The same claim check handles duplicate enqueues. Both the final guard and completion require the current unexpired claim, so an expired worker cannot begin a send after its guard fails or write over the replacement claim. When rotation invalidates an issued credential on a still-open submission, staff reads immediately project `link_revoked` by comparing the stored issued generation with the active generation, including for delivered and shared links. Preserve the original delivery outcome and timestamps as delivery history. Show authorized replacement actions on still-open submissions, and keep their existing deadlines. For a matching pending or sending delivery, the worker or periodic recovery sweep marks the issuance terminal and clears its frozen inputs and claim. Under the normal locks, fence that update by organization, submission, issued generation, link version, and pending or sending status. The completion write also checks the active generation so an in-flight send cannot revive a revoked issuance. The sweep covers an issuance whose job was lost. Whenever finalization, expiry, cancellation, or candidate erasure ends delivery eligibility, fence the matching pending or sending issuance and clear its frozen message fields and claim in the same transaction. Preserve a specific existing reason such as recipient change or revocation. Where finality alone ends an unsent delivery, use the existing failed state. Erasure clears frozen personal data from every issuance it owns, including for previously finalized submissions. The tenant-scoped recovery sweep also cleans eligible stale records after lost jobs regardless of generation. Completion may update only a matching, still-sending, eligible issuance with the original claim. It cannot recreate cleared inputs or claims. Delivery cleanup never changes the assessment result. Immediately before handing a frozen request to EmailSender, take the maintenance fence, require fresh open admission, take the remaining normal locks and recheck the active origin and generation, the matching issuance and claim token in sending state, current delivery eligibility by database time, and the current recipient digest under the candidate lock. A failed check makes no provider call. Release the locks before the provider call. A transition that commits after this final check can race the handoff, and the application cannot recall a request already handed to the provider. Credential validity and the completion fence still follow the committed state. If rotation races a send that passed the final check, its link is revoked at the rotation commit. Completion checks the same issuance identity and the claim token before writing the result. An email already handed to the provider may arrive with its old link, which is refused after rotation. After a rotation, staff can resend or share a still-open submission to issue a new credential. Open staff views revalidate invitation state under spec §7.4. Each response can authorize a label only until 30 seconds after its own request started, measured on the browser’s monotonic clock. A response at or beyond that age cannot restore an expired label. A share derives its credential from the committed issuance and returns it with `Cache-Control: no-store`.

The runner accepts the credential through `Authorization: Assessment`. Verify the MAC in constant time in the core runner module before resolving tenant scope. The module's private `lookup_runner_scope` takes only a MAC-verified credential. It runs one read-only lookup in an ADR 0003 system transaction by authenticated submission ID and returns only its organization and business unit IDs. The system transaction ends before tenant work begins. Core uses those IDs and the authenticated submission ID to open a guarded tenant transaction for the selected runner operation. It re-reads the submission under that operation's locks and constructs `AssessmentContext` only after checking the active, issued, and authenticated generations, the current link version, candidate state, recipient binding, and status cutoff. Neither the system transaction nor a general tenant constructor is exposed to handlers. State reads, submit-status reads, starts, saves, and submits all scope their queries to the resolved organization, business unit, and authenticated submission. Request fields never supply those identifiers. The context grants access to this submission's runner operations only. Use the rate-limit counters from ADR 0003 §2 for the request IP and for the authenticated submission. Invalid, unknown, expired, or revoked credentials all get the same `401 invalid-token` response. All runner API responses, including errors, use `Cache-Control: private, no-store`. The client uses network-only reads that bypass HTTP, application, and service worker caches. Resume and display validation use the full runner-state read. Submit recovery uses a separate read-only submit-status operation that checks the same credential and tenant scope. It returns only status and clock fields. Bound submit-status verification separately from ordinary reads and writes. Reserve bounded MAC verification capacity for submit-status. Before MAC verification, cap queued and in-flight submit-status work per client IP resolved through the trusted-proxy rules in ADR 0003 §2. Apply these caps to all requests because credential validity is unknown at ingress. Admit sources fairly within a bounded global queue and keep each source’s cap below total capacity. Enforce these limits at shared ingress across API instances. After a successful MAC check, admit the authenticated submission to a separate bounded and fair queue with its own reserved database verification slots and per-submission caps on queued and in-flight work. Enforce the queue capacity, per-submission queued and in-flight caps, and reserved database verification slot count jointly across all API instances using the same database. A submission’s aggregate allocation must leave room for another submission to queue and verify. If shared admission is unavailable, return a retryable 503 without starting database verification. Only a MAC-verified request can use those slots. Keep the authoritative per-organization and per-submission quota after the database-backed credential checks. A fresh recovery response can authorize one dispatch of the unchanged pending submit in the current visible interval, even after display authorization expires. It grants no display, editing, autosave, or new submit permission. Record the browser’s monotonic time immediately before starting the network request. When scheduling a replay, require the request age to be under five seconds and require the response’s `server_now` plus that full age to be strictly before `deadline_at + 30 s`. Check both bounds again immediately before sending the body. If either bound fails or the clock fields are unavailable, continue with status reads without sending answers. Once a valid current response confirms the cutoff has been reached, discard the pending body and queued replay and retain only status recovery. A further replay needs a new recovery response after the applicable wait. Bind every validation response and queued continuation to the current visible interval and current tab credential. Invalidate the interval's pending operations on hide, page exit, or credential clearing. An obsolete response cannot restore sensitive content, enable input, show an outcome, or schedule a write. Only a current valid response may confirm an outcome or authorize replay under spec §7.6. Use one active submit recovery operation per tab credential. Manual and countdown submits share it. Number current-state reads within the visible interval and discard a started response if a newer read has already been applied. A confirmed terminal result for the credential immediately invalidates outstanding nonterminal responses and queued writes, clears the pending body, and stays terminal for that credential. An invalid credential also clears the tab and invalidates the operation. Before dispatch, a replay checks that it still owns the active operation, is in the current visible interval, has fresh validation, and has observed no terminal result or revocation. A read that started before the replay wait ended cannot authorize another submit.

Use two API instances and controlled transaction ordering to verify rotation. Pause a runner write holding the shared generation lock and confirm rotation waits for it to commit or roll back. Then hold the operator's exclusive lock first and confirm a prior-generation write waiting on it cannot succeed after rotation commits. Verify that a still-running instance with the old configuration denies both reads and writes after commit. Verify that the API and worker database roles and a tenant owner cannot change the active key or origin. Test that rolling back process configuration cannot revive a retired credential, that a retired key cannot be registered under a new generation, and that a delivery left unclaimed across a rotation and subsequent resend cannot claim, send, or update the replacement delivery. Only the replacement job may claim and send it. Test the same stale-claim case for a resend without rotation, and verify that an already-claimed delivery cannot overwrite a newer delivery. Use a provider double that deduplicates by key and rejects a changed request for an existing key. Accept the original delivery, lose its acknowledgment, and change the job title, pack, and default sender on the same provider account before the retry. Compare the provider-visible requests, including the Message-ID and link, and assert that the retry creates no second email. Then assert that a resend uses a distinct key, creates a new email with a working link, and leaves the original link invalid. Test that an authorized resend or share issues a working credential without changing the deadline of a started attempt. With a retry pending, switch the active runner origin and rotate the generation. Verify the old job makes no provider call, an already delivered link is refused by the API, and a replacement resend issues a working link at the new origin. Exercise the cutover with a previously visited invitation and a primed edge cache. Verify that reopening the invitation loads the static page with no runner script, form, redirect, or API call. Change the defaults to a second account while leaving the same sender configured. Verify the retry still reaches the original account and endpoint after renewal of that account's credentials. Reject renewal with credentials bound to a different account even when its endpoint and sender match. Verify zero delivery calls with those credentials. Then make the original route unavailable and verify the failure policy and zero calls to the replacement account. Also remove the frozen sender while the account remains available and verify no fallback sender is used. Rotate without resending and verify an outstanding pending or sending issuance immediately reads as `link_revoked`, makes no new provider call, and loses its frozen inputs when the worker or recovery sweep runs. Exercise the sweep with the job lost and the submission already finalized. Verify the claim and frozen fields are cleared and the result is unchanged. Race cleanup and late completion against a resend and verify that both leave the replacement untouched. With no generation change and the delivery job lost, exercise finalization and erasure independently. Verify the terminal fence and scrub, recovery of stale frozen data by the sweep, and that a late provider completion cannot restore cleared data. Keep the verified transport available and swap the alias to a second credential for the same account between verification and delivery. Assert one send using the verified version and zero sends using the second. Repeat with the verified transport unavailable and assert the existing failure policy and zero sends. Pause a claimed job before its final guard and independently commit cancellation, expiry, finalization, or erasure without rotation. On release, verify zero provider calls, cleared frozen inputs and claim, and no write from a stale completion. Verify the retirement behavior from a live tab brought back to the foreground and from a back/forward-restored document. Prime a stale runner-state response and verify that submit recovery reads the committed result without replay and clears state on a fresh revocation response. Delay a successful validation from an earlier visible interval until a new interval receives a 401 and clears state. Verify that the delayed response leaves data cleared and input and writes disabled. After a retryable submit response, test finalization and revocation separately during Retry-After. Verify that the next network read discovers the committed state and no submit body is replayed.

Test recipient correction and erasure on both sides of the final guard. Before the guard, verify zero handoffs. After the guard, verify the complete provider-visible request has only the minimal invitation content and necessary routing metadata, the link is refused, and late completion leaves the terminal state and cleared fields intact. Lose the original job with an expired claim, run the sweep, and verify a new claim on the same issuance with the original request and key, the incremented attempt count, and no write from a late original completion. Verify the attempt cap holds when the expired claim used the fifth attempt. Resend after exhaustion and demonstrate fresh claim state, a first delivery attempt, and immunity to late completion from the exhausted issuance. For share and no-email resend, verify immediately after commit that attempts are zero, claims and frozen delivery inputs are empty, and no job exists for the new issuance. Verify a stale completion cannot restore cleared fields. Inspect the serialized provider request and delivered MIME separately. Verify that the provider-only deduplication key is stable on retry, absent from delivered headers and body, and absent from SMTP delivery metadata. The delivered Message-ID must remain opaque and independent of it. With the tab continuously visible and idle, revoke its credential and delay network validation. Verify content and edits are unavailable by the 30-second deadline, an overdue response cannot extend display, and a fresh revocation response clears the tab. In the same visible interval, delay a started response until after confirmed submission and verify it cannot restore answers or trigger a replay.

Email-bound links require a matching current email digest under the candidate lock. A correction or clearing applies revocation and invitation delivery changes in the candidate update transaction, before it releases that lock. It increments the version for affected invitations and usable final links, including links whose final cutoff is still in the future. It cancels affected started attempts, clears the saved answers, and records `recipient_changed` without scoring. This persists revocation when the same address returns. Staff-shared links have a null digest and remain valid across email changes. Resend, share, cancel, and erasure retain their own revocation rules in spec §7.5.

For every runner operation, each deployment-controlled ingress component that enforces a runner limit or sheds load must produce or forward the same retry response as the API. Use the matching `application/problem+json` type for 429 or 503, whole-second `Retry-After`, and `Cache-Control: private, no-store`. Document the ingress configuration and verify these responses through the deployed ingress path (spec §7.5).

Complete submit response reads within ten seconds and submit-status reads within five
seconds from network dispatch, including headers and body. Abort and invalidate an
expired operation. Treat a submit timeout as an unknown commit outcome and a status
timeout as a transient recovery failure. Retry status with backoff and keep the original
pending body only until its hard local expiry under spec §7.6. Expire the payload 30 seconds after original submit dispatch. Use an earlier receipt
cutoff when the last trusted server sample gives one, anchored to that sample's
monotonic request start. Later
responses may shorten this deadline. At expiry clear the body, revisions, and queued
replay while continuing status-only recovery.

## A2. Database time and durable finalization

The start transaction reads `clock_timestamp()` from PostgreSQL and derives the immutable deadline from that time and the snapshotted time limit. A repeat start returns the stored times. For an untimed assessment the deadline is its invitation expiry. Use the same database clock path in the API and worker, with an injectable clock in tests.

Server receipt for the cutoff is the database registration of a fully received, validated runner write. After preliminary credential verification, the write transaction first takes the shared maintenance fence and checks the gate with a fresh read. When the gate permits the write, the transaction takes a shared, transaction-scoped advisory lock for cutoff admission. A save then takes a shared lock on a separate, submission-scoped advisory key for save and submit ordering, and immediately samples database time. A submit samples database time just after taking cutoff admission. Do this at database entry, before acquiring the signing-generation lock or any tenant row lock, including the organization guard when one applies. Saves share both locks, so a save holding its row locks cannot delay another save's registration unless a submit is already waiting to finalize. Keep the shared lock through commit or rollback for a write received at or before the inclusive cutoff of `deadline_at + 30 seconds`. Apply that write under the normal row locks using its recorded receipt time and rechecking the credential and current submission state. The API reports success only after commit. All runner lock waits, including admission, save ordering, and tenant row locks, use the configured timeout in ADR 0007 §1. A timed-out wait rolls back the attempt and releases its locks. Return the retryable 503 with Retry-After. Its receipt and body expire with the transaction. A retry gets a fresh receipt and can submit only within the cutoff. After the cutoff, timeout finalization uses the answers that committed. If the browser loses the submit response, it preserves the pending revisions in memory and reads the runner state before replaying the same body. Use the separately limited submit-status read of A1 even when the ordinary read budget is exhausted. The server's confirmed final state ends recovery. Replay is allowed only while the server reports `started` and the server-aligned cutoff estimate permits another attempt (spec §7.6).

A timely submit takes the save-ordering lock exclusively before taking the signing-generation lock or any tenant row lock. Saves hold their shared ordering lock through commit or rollback. This drains all already registered saves before submit reads the answers, including saves that have taken no row locks. Use the highest committed or submitted revision per item, with committed values winning ties. A submit without an answers body scores the drained committed answers. A save that reaches the ordering lock after submit takes it waits and observes the final state when submit commits. Both operations take the maintenance fence and read the gate before cutoff admission, then take the save-ordering lock. A timeout takes the maintenance fence and reads the gate before taking exclusive cutoff admission. It does not take the save-ordering lock.

The first start of a timed or untimed submission enqueues `assessments.finalize` through the transactional Underway enqueue in ADR 0008 §2, with organization and submission IDs and the cutoff as its scheduled time. The scheduled job and sweep take the shared maintenance fence and read the gate before attempting exclusive cutoff admission for that submission. They check that database time is strictly past the cutoff before attempting cutoff admission. Use a nonblocking exclusive attempt for background finalization. If the cutoff has not passed or an admitted runner write holds the lock, durably defer the job for at least one second after the later of the cutoff and the current database time sampled when deciding to defer. If the job obtains exclusive admission and then hits the guarded row-lock timeout, roll back the finalization transaction and durably reschedule by the same rule before acknowledging the current job. The sweep skips that submission for this pass. The next attempt must retain the same submission identity and the queue must honor its scheduled time. The sweep leaves the submission for the next pass. Under exclusive admission, re-read the database time and submission state under the normal locks before scoring. A job at the exact cutoff therefore leaves the attempt open. With the sweep stopped, verify that an untimed start records `expires_at` as its deadline and enqueues once for `expires_at + 30 seconds`. Run the job at that instant and verify it defers and cannot be reclaimed before its scheduled retry. In a separate case, hold a timely write’s admission lock past the cutoff while the job runs. Verify the same backoff from current database time, then release the lock and advance the clock to the retry. Verify one finalization with the committed timely answer in the contention case. In a third case, with the sweep still stopped, let the job acquire exclusive admission while a separate transaction holds the candidate row lock past the configured timeout. Verify rollback and the same scheduled backoff for that submission. Release the row lock and advance the database clock to the retry. Verify exactly one final result.

A runner write received after the cutoff stores none of its input. End the receipt transaction to release the maintenance fence and shared cutoff admission without upgrading either lock. In a new transaction, take the shared maintenance fence, read the gate from a fresh post-acquisition snapshot, and then take exclusive cutoff admission before acquiring tenant row locks. Hold the maintenance fence through commit or rollback. If emergency maintenance closed the gate between those transactions, return the maintenance 503 with Retry-After. Revalidate the credential and status after taking the normal locks. If scoring is permitted, the submission is still started, and the database time is past the cutoff, finalize the saved answers and return `409 assessment-time-over` after committing. If another transaction finalized first, return the applicable final-state response. Every timeout path uses exclusive admission, so it can score only after timely registered writes finish. Run the recovery sweep every five minutes, one organization at a time, to expire overdue invitations and retry finalization past the cutoff, including submissions whose scheduled job was lost. Use a separate guarded transaction for each submission that the sweep finalizes. The recovery target is 15 minutes after the cutoff for a started submission or after expiry for an unopened invitation. Persistent contention can exceed the target. Report overdue work without candidate data and keep retrying under the same admission and locking rules. Submit and all timeout paths share the finalization operation. The transition from `started` to a final status decides ownership of scoring, audit, and progression.

Use separate connections and the controlled database clock to force lock order. Hold an earlier save after it acquires its submission row lock. Register a second write at the exact cutoff while the first still holds that row lock. The submit then waits for the save-ordering lock; the second autosave waits for the row lock. After the cutoff, run timeout finalization while the second write is still waiting. Release the earlier save and verify that a timely submit produces `submitted` with its revision and score, or that a timely autosave is included in the eventual `timed_out` score. In each case require exactly one finalization. Test that a job at the exact cutoff leaves the row open, and that a later runner write cannot change the answers or score after timeout wins.

Test the scheduled job, the sweep, and a late runner write separately. Pause a timely write immediately after recording receipt at the cutoff, before it takes any tenant row lock. Leave those row locks free and advance the database clock past the cutoff. Verify that the scheduled job defers, the sweep skips, and the late runner write reaches exclusive admission and waits without finalizing. Release the timely write, then let timeout recovery finish where needed. For both a timely submit and a timely autosave, require exactly one finalization with the timely revision and its score, and verify that no late input is stored.

Before either request takes the signing-generation lock, pause an already registered autosave with a newer revision and start a timely submit with no answers in its body. Assert that submit waits at the ordering lock while tenant row locks are free. Release the save and require exactly one submitted result with the new revision and its score. In a second case, hold the ordering lock beyond the configured timeout while tenant row locks remain free. Submit at the cutoff with a higher revision found only in its body. Assert the 503 and Retry-After, release the save, and require exactly one timed-out result scoring the committed save. Retrying that submit after the cutoff cannot apply its rolled-back revision.

Planned maintenance closes the durable database start gate exclusively before counting
started attempts. An admitted start holds the shared fence through transaction completion.
Existing attempts keep access to runner and finalization paths during the drain.

Emergency maintenance uses a durable closed gate with a unique incident identifier.
Runner writes and every scoring path take the shared maintenance fence and read the
gate before taking cutoff admission or tenant row locks. They hold the fence through
transaction completion. The order applies separately to the receipt and finalization
transactions of a late write. The operator closes the gate under
the exclusive fence before an emergency service interruption. For an unplanned outage,
keep ingress and scoring consumers stopped on recovery until the gate is confirmed
closed. Once closed, the gate allows cancellation and denies runner writes and scoring
on every replica. Results committed before closure remain valid.

Cancel every attempt still started at closure, including attempts with editing time
left. Cancel under the shared fence and the normal guarded locks, checking the closed
incident identifier before acting.
Use the existing cancellation transaction with reason `maintenance_interrupted`.
While holding the candidate lock, apply the legal-hold policy and respect any
scheduled erasure under the consent spec §7.6. Preserve held answers and their
saved timestamp even before an erasure request exists. The normal erasure
transaction (§7.10 of the assessment spec) clears them when policy permits. Revoke runner access
and withhold interrupted answers from assessment reads regardless of retention.
Both assembled privacy export paths omit interrupted answers and their saved
timestamp, including for shared invitations without a recipient binding. The
export provider limits its query to the authorized organization, business unit,
and candidate before checking current-recipient eligibility or projecting fields.
For portal export, use the ATS-002 S3 session guard under the candidate lock in
the export transaction. Evaluate idle and absolute expiry with database time
sampled after acquiring the lock, before refreshing the session or creating
export records. Hold the lock through projection and commit. A revoked or
expired session receives 401 with no attachment, export request, or audit record. Staff export
uses its existing authorization. If the recipient digest does not match the
current address, both exports omit the entire submission (§7.10).
An authorized staff member can issue a fresh invitation. Recovery never scores
partial answers from the incident.

Store the gate in a protected non-public schema, outside runtime bulk grants.
Runtime identities may execute its fixed shared-lock-and-read routine.
Only configured invitation delivery worker identities may also execute the
fixed fleet registration and admission routines. Registration takes the
process public key. The validator alone can read the current committed
pending registration without its admission handle, activate it after
verifying a durable supervisor binding and proof that the bound process
owns it, read the closed fleet snapshot, and record drain evidence. Only committed
activations can admit handoffs. Closure retires pending registrations and
includes live activated registrations in the snapshot. Runtime, validator, and operator identities have no direct gate
table access.
Every gate decision reads the committed state, incident identifier, and transition
revision after obtaining the required fence. With an advisory fence, use READ
COMMITTED and acquire the fence and read the gate in separate SQL statements. A
database routine that performs both steps must refresh the snapshot for the read.
Any other locking design must provide equivalent post-acquisition visibility. If
the operation cannot establish that visibility, it cannot proceed.
Only the database deployment maintenance role can execute gate transitions.
Tenant roles, sessions, and API keys grant no maintenance authority.
Planned abort matches the planned-drain state, revision, and incident under
the exclusive fence. It reopens starts even with active attempts and preserves
those attempts and their deadlines. It applies only before deployment changes
begin and cannot open an emergency incident. The deployment gate refuses
to begin a changing revision for a planned drain while any organization
has a started attempt. It checks under the exclusive fence with a fresh
system-scoped read and preserves the prior gate state and revision on
refusal. Planned resume matches the
planned-drain state after a completed drain and upgrade. It requires current
deployment validation and the same fresh zero-started check as emergency
reopen.
Emergency reopen matches the emergency-closed state, revision, and incident
under the same fence. It requires completed cancellation, a successful and
unexpired deployment validation record for the exact incident and revision,
and the fresh zero-started check below. First protected release uses the
installer's committed closed incident, a stable initialized configuration,
and the same validation and zero-started checks. First release, planned resume,
and emergency reopen stage a pending release with admission still closed. After the zero-started
check, validate freshness against the live database clock. The database
stamps staging with its top-level transaction ID. Only a separate
transaction may confirm a freshly observed pending release before the
original deadline for the matching incident, revisions, and signing
generation. Confirmation requires the reserved validation to remain current
and successful. Starting a new validation invalidates the earlier pending
release in the same transaction. The deadline bounds the fenced confirmation
observation. The isolated release service authorizes the deployment
controller workload before using its exclusive database login. A committed
single-use reservation binds the winning service request to the exact
staging. Only that request may execute the fixed confirmation statement,
once in its own database session. A rollback or interruption leaves the
reservation spent and requires fresh validation and staging if still closed. It uses the configured
five-second PostgreSQL transaction limit and a server with prepared
transactions disabled. Confirmation commits a release with a durable
admission pause tied to its incident, revision, deployment and signing
generation. Ingress, API admission under the maintenance fence, and every
protected assessment consumer enforce the pause across startup and restart.
The operator reads back the exact committed release. The independent
validator verifies its live deployment and commits evidence bound to that
release and fleet. At the authorized controller's request, the isolated
release service consumes that evidence and commits a fenced admission-resume
request with the pause still set. The same service owns a second fenced
transaction, which must observe the committed request before evidence expires
and recheck all bindings before clearing the pause. Each action has a fixed
statement and the same five-second transaction limit as confirmation.
The operator's database login cannot execute either action. Effective admission
begins after the second transaction commits. A late or unverifiable first
commit keeps admission paused and requires fresh fleet validation. If confirmation did not commit, require
new validation and staging, even if an earlier pending release is fresh.
After a controller restart, the original service request may still finish.
If it commits first, reconcile that exact release under the fence before
resuming. If replacement validation commits first, the original request
leaves admission closed and the replacement state intact.
A changed or unverifiable deployment keeps traffic paused under the
recovery rules in the database runbook. The separate deployment validator
records the result, bound to the closed incident, transition revision, active
signing generation, and stable deployment configuration revision checked.
Each run completes once and expires from probe start. The database runbook
defines the validation lifecycle and grants. Each close or open request names the
expected gate state and transition revision and its incident identifier. Persist the
last incident across reopening and advance the revision on each committed transition.
A duplicate or stale request cannot change the gate. This applies when two controllers
act on the same incident and when an earlier close is replayed after reopening.

In the READ COMMITTED planned-resume or emergency-reopen transaction, after acquiring the fence and checking
the expected state, run a fixed deployment-only existence check for started
submissions across every organization. Call the privileged routine through a
named operation in `ats-core`. The routine itself rejects any transaction
isolation level other than READ COMMITTED before changing the gate. Use a
`VOLATILE` routine with separate statements for exclusive fence acquisition and
the fresh gate and submission reads. For the fixed existence check, the routine
establishes and verifies system scope itself as in ADR 0003, with the scope
setting limited to the routine call and restored on exit. Run with forced
row-level security in effect, as a non-superuser without `BYPASSRLS`. Missing
scope, unverified post-fence visibility, or a failed check prevents reopening,
including for direct operator calls. The check returns only a boolean, and
starts stay fenced through commit. Cancellation stays
tenant-scoped and counts only after commit. A rolled-back cancellation or opening
leaves the gate closed. After a restart or an uncertain outcome, read the durable
gate and incident before proceeding. Until the checks pass and the current gate
reads open, keep service paused. Keep any rollback replica or worker that cannot
enforce the current gate contract paused. A separate operational monitor checks overdue work even while
all finalization jobs and sweeps are stopped. Its aggregate carries the database time
of observation. Publish only fresh, increasing observations from successful reads. Report unknown
freshness if the evaluator cannot read database time. Keep a watchdog that expires
health two minutes after dispatch of its observation request on its own monotonic
clock, including through maintenance and database or evaluator outages.

## A3. Lock order and move principal

Extend the explicit lock order in ADR 0008 §3 to **candidate → application → assessment submission → job → stage**, with the existing scorecard position unchanged. Take locks on rows of the same kind in ascending ID order. Every assessment write uses the guarded `TenantTx` of ADR 0007 §1, with explicit `READ COMMITTED` and the configured lock timeout. Read identity for lock routing before row locks, then check mutable state under them. After transaction setup, take the maintenance fence and read the gate first on paths that use it. Then, where applicable, take cutoff admission, the save-ordering lock, and the signing-generation lock in that order before any tenant row lock. A path holding cutoff admission never attempts to acquire the maintenance fence. Take the organization guard before tenant entity locks when required. Operations that do not take admission, including cancellation and erasure, never wait for admission while holding row locks. They serialize with runner mutations under the existing candidate and submission row locks.

| Operation | Explicit locks in order |
| --- | --- |
| Ordinary answer save | Candidate `FOR SHARE`, submission `FOR UPDATE` |
| Staff void | Candidate `FOR UPDATE`, application `FOR SHARE`, submission `FOR UPDATE`, then affected pending stage-entry runs |
| Finalization that can progress an application | Candidate `FOR UPDATE`, application `FOR UPDATE`, submission `FOR UPDATE`, job `FOR SHARE`, target stage `FOR SHARE` |

Take the finalization row-lock path for submit and for the exclusive transaction of a late write. The autosave path does not upgrade its candidate lock after it has locked the submission. The finalizer uses the locks above to check the originating transition, job status, and target stage. S2 records the result. S3 passes `MovePrincipal::Assessment(submission_id)` to the existing move operation in the same transaction, using the caller's locks. Keep the Board-approved forward-only exception in spec §11.1. Store `{ kind: "assessment", id }` in the transition. History and event serializers use the same authorization rule for assessment and API-key principals. Readers without `assessments.read` in the unit get `{ kind: "automated", id: null }` for both.

## A4. Stage-entry worker

The `send_assessment` run finishes in its guard transaction. Reuse the assessment send operation with the stage-entry guard's current stage and transition, candidate and application checks, and current compliance rules. For an assessment send, acquire the signing-generation lock before the guard takes candidate and application locks, then lock the run. The transaction creates the submission, writes its audit record, enqueues its own invitation when applicable, and marks the run `sent`. A unique `automation_run_id` on the submission makes repeat delivery a no-op. A candidate without an email still gets a submission in the `no_email` delivery state and the run ends `sent`.

The guard can end a run with `already_sent`, `template_archived`, `compliance_blocked`, or `result_voided` in addition to the existing applicable skips. A void and the workers serialize on the candidate. The void skips pending runs, and each guard checks whether the initiating result was voided before it claims or completes a run. The invitation email job alone handles delivery, using the existing guarded claim and fenced result write.

## A5. DISC numerics

Spec §6 owns the calculation. Use integer hundredths and largest-remainder normalization with D, I, S, C as the tie order. Store bounded `smallint` values with a sum check of 10,000 for complete vectors. Compute Euclidean distance with an integer square root rounded half up. Both implementations check the same 100-row reference sheet. This records the existing S1 contract. Numerical changes go through a spec amendment.

## A6. Runner response types

Define dedicated runner response and item types in the OpenAPI contract. Project the permitted fields from the submission into those types and expose the types to the frontend generator. They have no correctness, points, knockout, passing score, progression target, or DISC-dimension fields. Before start and after finalization, omit questions and saved answers as required by spec §7.5. Keep staff and export projections separate.

Add a source check for prohibited fields in runner types and compare the serialized bytes of every runner response for otherwise identical submissions whose hidden scoring settings differ. Cover the start, resume, save, and final states. The tests exercise the same serializers used by the public routes.
