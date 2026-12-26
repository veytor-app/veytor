# Embedded MCP Server and Signed Webhooks

- **Status:** Draft (revision 2). Slices S1 to S5 are ready to file once this spec is merged. S1 builds on API keys and Bearer authentication (ATS-001 S8a1 and S8a2, on `main` as #113 and #141); S2 on the job approval gate (ATS-003 S3); S3 on applications and stage moves (ATS-004 S1) and on talent pool search (ATS-007 S1); S4 on the Shortlist Room (ATS-013 S1, S3) and on offer approvals (ATS-015 S1). None of these four is on `main` yet (§11.4). Every backend slice builds on the architecture decisions B1 to B6 (§11.2), which the CTO answers in an ADR before that slice's own code starts.
- **Edition:** Community Edition (`AGPL-3.0-only`: `ats-core`, `ats-api`, `ats-workers`, `frontend/`) for everything in this epic. Nothing is added to `crates/ats-ee`. Every slice builds and passes tests in both editions, and both editions serve one OpenAPI contract and one MCP tool catalog (§8).
- **Epic:** ATS-014. Depends on ATS-001 (`docs/specs/multi-tenant-workspaces.md`, ADR 0003, ADR 0007: API keys, grants, Bearer authentication), ATS-007 (`docs/specs/talent-pool-search-and-rediscovery.md`, merged: talent pool search), and ATS-013 (`docs/specs/autopilot-shortlist-room.md`, pull request #84: the Shortlist Room and its human decision). Also uses ATS-003 (`docs/specs/job-requisitions.md`, ADR 0005: job drafts and the approval gate), ATS-004 (`docs/specs/pipeline-and-scorecards.md`, ADR 0008: stage moves), ATS-015 (`docs/specs/offers-and-onboarding.md`, merged: offer approvals), and ATS-002 (`docs/specs/consent-privacy-and-ai-audit.md`, ADR 0004: `audit_logs`, `PiiMasker`, the consent guard).

## 1. Why

Recruiting teams already run AI agents and workflow tools (an assistant in their chat, an orchestrator in their automation platform). Today those tools can reach Veytor only through the REST API and a lot of glue code, and they learn that a human decision is waiting only when someone opens the app.

This epic gives them two native doors:

- **An MCP server at `/mcp`.** Any client that speaks the Model Context Protocol (Streamable HTTP, JSON-RPC 2.0) can list open jobs, draft a job, search the talent pool, read a candidate's dossier, move an application, and submit a person's decision on a human gate, with six typed tools. Each tool does exactly what the matching REST operation does, with the same permissions, the same checks, and the same audit trail.
- **Signed webhooks for human gates.** When a job needs approval, a shortlist is ready for review, or an offer needs an approver, Veytor posts a signed event (HMAC-SHA256, `X-Veytor-Signature`) to the customer's endpoint, and retries with exponential backoff when the endpoint fails.

Together they close the loop for an external orchestrator: the webhook says "a person must decide", the orchestrator brings the decision to that person wherever they work, and `ats_submit_human_gate_decision` records the decision as a **proposal for that person**, who confirms it in Veytor with their own session. A human gate stays a human gate: no key closes one, and no event carries candidate PII.

## 2. Scope

The epic's acceptance criteria (the epics pack) and nothing more. Anything beyond them is in §12, Phase 2.

1. **Authenticated `/mcp` endpoint (CE)** with the `mcp:invoke` API key scope (§5.1, §6.1, §7.2), exposing six tools: `ats_list_open_jobs`, `ats_create_job_draft`, `ats_search_talent_pool`, `ats_get_candidate_dossier`, `ats_move_application_stage`, `ats_submit_human_gate_decision` (§7.4).
2. **Signed outbound webhooks (CE)**: HMAC-SHA256 in `X-Veytor-Signature`, with exponential retry on `5xx`, for the critical human gates `job.approval_requested`, `shortlist.ready_for_review`, and `offer.approval_requested` (§5.2 to §5.4, §6.4 to §6.7, §7.6).
3. **Frontend (CE)**: `/settings/mcp-and-webhooks` with an interactive MCP test playground (§9 S5).
4. **Verification**: `proptest` verifying strict JSON-RPC 2.0 envelope compliance; a differential test proving MCP mutations match REST API state and audit logs 100%; Playwright E2E verifying playground execution and a signed webhook round-trip (§10).

## 3. Out of scope

- **An agent deciding a human gate on its own.** `ats_submit_human_gate_decision` only proposes a decision for the person whose MCP key or session calls it; the person confirms it in Veytor (§6.3a), under every rule the REST route applies (permission, separation of duties, "users only"). No API key can close a gate (P1).
- **OAuth 2.1 authorization for MCP, server-sent event streams, server-initiated messages, MCP resources, prompts, and sampling.** v1 is stateless request and response over Streamable HTTP with API key or session authentication (§12).
- **Webhooks for any event other than the three human gates** (and the `webhook.test` event of the settings page). Application, pipeline, and candidate events are Phase 2.
- **Candidate PII in webhook payloads.** Events carry IDs only (P3).
- **Changing any REST contract.** MCP tools call the same core operations; the REST routes keep their behaviour, including `403` for API keys where their specs say so (§6.3) and `422 gate-required` for a key's move into or out of a `rejected` or `hired` stage (pipeline spec §7.4).
- Everything listed in §12 (Phase 2).

## 4. Conventions for every slice

Everything in §4 of the shared core spec, the multi-tenant spec, the consent and privacy spec, the job requisitions spec, the pipeline spec, and the specs of ATS-007, ATS-013, and ATS-015 applies: typed configuration, no PII in logs, the injectable clock, no `sleep`, tenant-owned tables under forced row-level security with the schema test, `TenantTx` only through `AuthContext` (or a scope minted from a payload's organization), the guarded `TenantTx` of ADR 0007 §1 for every write, the cross-tenant proptest extended in every slice that adds a tenant table or an operation, `404` for another organization's IDs, and `403` inside the caller's organization. In addition:

- **Typed IDs.** `WebhookEndpointId`, `WebhookEventId`, and `WebhookDeliveryId` are distinct newtypes over UUID. MCP keys reuse `ApiKeyId`.
- **Organization-owned.** Webhook endpoints, events, and deliveries belong to the organization and live under `/v1/webhook-endpoints` (no business unit in the path). MCP keys live under `/v1/me/mcp-keys` (the caller's own) and `/v1/mcp-keys` (administration).
- **One operation, two doors (B2).** Every MCP tool calls the same `ats-core` function as the REST route it mirrors (§7.4), with the same `AuthContext`, never a copy of its rules. Where a REST handler still holds rules of its own, the slice that adds the tool moves them into `ats-core` first, and the REST route's tests stay green unchanged.
- **Tool input and output are untrusted text.** Tool arguments, tool results, webhook URLs, and endpoint responses are never logged, never put in a metric label, Problem Details detail, `audit_logs`, or a job payload. Logs carry the JSON-RPC method and the tool name only when the registry recognizes them, otherwise the fixed label `unknown` (both come from the caller), the key's display prefix (`tlv_<key_id>`), the outcome class, and the duration.
- **No candidate PII leaves through a webhook.** Event payloads hold IDs, statuses, and counts (P3).
- **Problem types added by this epic** (RFC 7807, as in shared core §5.3):

| Type slug | Status | When |
| :--- | :--- | :--- |
| `scope-required` | 403 | A valid API key without `mcp:invoke` calls `/mcp` (§6.1). |
| `mcp-protocol-version` | 400 | The `MCP-Protocol-Version` header names a version the server does not support (§6.2). |
| `webhook-url-rejected` | 422 | A webhook URL fails the URL rules of §6.6; the body names the rule (`scheme`, `userinfo`, `length`, `blocked_address`, `own_origin`, `unresolvable`). |

- **Existing types reused:** `validation-failed`, `forbidden`, `not-found`, `conflict`, `unauthenticated`, `csrf-rejected`, `rate-limited`, `payload-too-large`, `unsupported-media-type`, `encryption-not-configured`, every problem type of the operations the tools mirror, and the retryable `503` of a lock timeout (ADR 0007 §1).

## 5. Data model

### 5.1 MCP keys (CE, S1)

An **MCP key** is an API key (ADR 0003 §4: the format `tlv_<key_id>_<secret>`, the hashed secret, the one-time display, the display prefix) that differs from an organization key in three ways:

| Attribute | Organization key (ATS-001) | MCP key (this epic) |
| :--- | :--- | :--- |
| Scopes | none | exactly `mcp:invoke` |
| Grant | organization-wide `admin`, or one unit role in one unit | none: it **acts as its user** (`user_id`) with that user's permissions as they are at each request |
| Where it authenticates | the REST routes that accept a key | `/mcp` only |
| Expiry | optional | required, at most 90 days after creation |

- Each user has at most 5 MCP keys that are neither revoked nor expired.
- An MCP key stops working, with the same `401` as an unknown key, when its user is deactivated, when it is revoked, or when it expires. **A password change or reset revokes every MCP key of the user in the same transaction that revokes their sessions (ADR 0003)**, so a person who recovers a compromised account does not leave a key behind that a thief minted; deactivation also stops them at the next request. **Creating a key requires the current password** in the request (`current_password`), verified with the sign-in's own hashing and throttling (the same per-account and per-IP limits, ADR 0003; a wrong password answers `401 invalid-credentials`, as `POST /v1/me/password` does; a user without a password gets `403 forbidden` with `code` `password-required`), so a copied session cannot mint a key without the password. Issuance takes the user's exclusive authorization lock first and re-checks that the creating session is still live under it, and a password change or reset takes the same lock first, so a key issued concurrently is either revoked by it or refused (`401`).
- Creating an MCP key sends the person an email notice (the existing outbound email sender, no key material in it), and writes `mcp_key.created`.
- Whether MCP keys are rows of `api_keys` with a `scopes` and a `user_id` column, or a table of their own sharing the format, is B1. Either way the `tlv_<key_id>` namespace is one: a key ID is unique across both kinds, and the lookup of ADR 0003 §4 finds exactly one row.

### 5.2 `webhook_endpoints` (CE, S2)

| Column | Type | Notes |
| :--- | :--- | :--- |
| `id` | uuid | |
| `organization_id` | uuid | Forced row-level security, `tenant_isolation` policy. |
| `url` | text | Absolute URL after normalization, at most 2,048 characters (§6.6). |
| `description` | text | Optional, at most 200 characters. |
| `events` | text[] | Non-empty subset of `job.approval_requested`, `shortlist.ready_for_review`, `offer.approval_requested` (`CHECK`). `webhook.test` is always delivered on request and is never listed. |
| `enabled` | boolean | Default true. A disabled endpoint receives no new delivery. |
| `secret_ciphertext` | bytea | The signing secret, AES-256-GCM under `SECRETS_ENCRYPTION_KEYS`, bound to the organization, the endpoint ID, the table, and the column (ADR 0003 §6, B5). Never returned after creation or rotation. |
| `secret_rotated_at` | timestamptz | |
| `created_by`, `created_at`, `updated_by`, `updated_at` | | |

At most 10 endpoints per organization. The signing secret is `whsec_` followed by 32 random bytes in lowercase base32 (52 characters).

### 5.3 `webhook_events` (CE, S2)

One row per gate event, written in the transaction that commits the gate's change (§6.4).

| Column | Type | Notes |
| :--- | :--- | :--- |
| `id` | uuid | The event ID sent as `id` in the payload. |
| `organization_id` | uuid | Forced row-level security. |
| `business_unit_id` | uuid, nullable | Null only for `webhook.test`. |
| `type` | text | `job.approval_requested`, `shortlist.ready_for_review`, `offer.approval_requested`, or `webhook.test` (`CHECK`). |
| `data` | jsonb | The event's `data` object (§7.6): IDs, statuses, and counts only. |
| `created_at` | timestamptz | |

An event row is written only when at least one enabled endpoint of the organization subscribes to its type at commit time; otherwise nothing is written.

### 5.4 `webhook_deliveries` (CE, S2)

One row per event and endpoint (and one more per redelivery).

| Column | Type | Notes |
| :--- | :--- | :--- |
| `id` | uuid | Sent as `X-Veytor-Delivery`; the same across the attempts of one delivery. |
| `organization_id`, `endpoint_id`, `event_id` | uuid | Composite foreign keys within the organization. Deleting an endpoint deletes its deliveries. |
| `status` | text | `pending`, `succeeded`, `failed`, or `cancelled` (`CHECK`). |
| `attempts` | integer | `0` to `8` (`CHECK`). |
| `next_attempt_at` | timestamptz, nullable | Set exactly when `status = 'pending'`. |
| `last_status_code` | integer, nullable | The HTTP status of the last attempt, when one was received. |
| `last_error` | text, nullable | One of `timeout`, `connect`, `dns`, `blocked_address`, `tls`, `redirect`, `http_status` (`CHECK`). Never a response body or header. |
| `redelivery_of` | uuid, nullable | The delivery this one repeats. |
| `created_at`, `last_attempt_at`, `succeeded_at` | timestamptz | |

Events and deliveries are deleted 30 days after the event's `created_at` by a daily sweep.

### 5.5 `mcp_gate_proposals` (CE, S3)

One row per proposed gate decision (§6.3a). Tenant-owned, forced row-level security, composite foreign keys within the organization.

| Column | Type | Notes |
| :--- | :--- | :--- |
| `id` | uuid | The `proposal_id`. |
| `organization_id`, `business_unit_id`, `user_id` | uuid | The proposing person. |
| `via_api_key_id` | uuid, nullable | The MCP key that carried the proposal; null for a playground session call. |
| `gate` | text | `job_approval`, `shortlist`, or `offer_approval` (`CHECK`; the last two from S4). |
| `subject_id` | uuid | The job, dossier, or offer. |
| `binding` | jsonb | The state the decision was checked against: `approval_id`, or `revision` and `recipient_tag`, or the dossier ID and run. |
| `decision`, `comment` | text | As the tool's arguments; `comment` and feedback are untrusted text, never logged. |
| `status` | text | `pending`, `confirmed`, `superseded`, `expired`, `cancelled` (`CHECK`). |
| `expires_at`, `created_at`, `confirmed_at` | timestamptz | `expires_at` is 1 hour after creation (`CHECK`). |

At most one `pending` row per (`user_id`, `gate`, `subject_id`) (partial unique index). Rows are deleted 30 days after they leave `pending`.

## 6. Rules

### 6.1 Authentication on `/mcp` (CE, S1)

`/mcp` accepts two principals, resolved in the order of checks of ADR 0003 §3 (B1):

1. **An MCP key** in `Authorization: Bearer`, with no Veytor cookie. The request then runs as the key's user: an `AuthContext` with a user principal whose organization role and memberships are read at this request, and which records `via_api_key_id` (B6). It is exempt from the `Origin` check like any key, except that a request that carries an `Origin` header must carry `PUBLIC_ORIGIN` exactly, or it gets `403 csrf-rejected` (DNS rebinding protection, as the MCP transport requires).
2. **A session cookie**, with the `Origin` check of every unsafe request. This is how the settings playground calls `/mcp` (§9 S5).

Everything else gets the existing answers: no credential, an unknown, revoked, or expired key, a key whose user is deactivated, or a key together with a Veytor cookie: `401 unauthenticated`. A valid **organization** key (no `mcp:invoke`): `403 scope-required`. An MCP key on any REST route is not a credential that route accepts: the route answers as if no key were sent (so `403 csrf-rejected` on an unsafe method without `Origin`, else `401`). `last_used_at` follows ADR 0003 (written in the handler step, at most once per minute).

### 6.2 Transport and envelope (CE, S1)

- **HTTP.** `POST /mcp` only; `GET` and `DELETE` get `405` with `Allow: POST` (no server-sent stream, no session to end). The request needs `Content-Type: application/json` (`415` otherwise) and a body of at most 1 MiB (`413`). When an `Accept` header is present it must allow `application/json` (`406` otherwise). The response to a request is `200` with `Content-Type: application/json` and exactly one JSON-RPC response. A notification, or a JSON-RPC response sent by the client, gets `202` with no body.
- **Stateless.** The server issues no `Mcp-Session-Id` and ignores one if sent. `tools/list` and `tools/call` work without a prior `initialize`.
- **Versions.** Supported protocol versions: `2025-06-18` and `2025-11-25`. `initialize` answers with the client's requested version when it is supported, otherwise with `2025-11-25`. A request with an `MCP-Protocol-Version` header naming an unsupported version gets `400 mcp-protocol-version`; without the header the server assumes `2025-06-18`. (The MCP transport says a server assumes `2025-03-26` for a missing header; this server does not support that version, so it uses its oldest supported one. This is a recorded deviation.)
- **Strict envelope** (JSON-RPC 2.0, one message per POST):
  - The body must parse as JSON, else error `-32700` (parse error) with `id: null`.
  - It must be one object (an array, a batch, is refused) with `jsonrpc` exactly `"2.0"`. It is then one of three shapes. A **request** has a string `method`, an optional `params` that is an object, and an `id` that is a string of at most 128 characters or an integer in the signed 64-bit range; `null`, a fraction, a boolean, an object, or an array as `id` is refused. A **notification** is a request without `id`. A **client response** (an answer to a server request, which this stateless server never sends) has no `method`, no `params`, an `id` valid as above, and exactly one of `result` (any JSON value) and `error` (an object with an integer `code` and a string `message`, and an optional `data`); it gets `202` and is discarded. A member other than those of its shape is refused. A refused message gets `-32600` (invalid request) with `id: null`, or with its `id` when that `id` itself is valid.
  - Unknown method: `-32601`. `params` that do not fit the method (for example `tools/call` without a string `name`, or with an unknown tool name): `-32602`. An unexpected server failure: `-32603` with the message `Internal error` and no detail.
  - Every response has `jsonrpc: "2.0"`, the request's `id`, and exactly one of `result` or `error`; `error` has an integer `code` and a string `message`, and `data` only for `-32602`, as `{ "pointer": "<JSON pointer>" }`.
- **Methods.** `initialize` (result: `protocolVersion`, `capabilities: { tools: { listChanged: false } }`, `serverInfo: { name: "veytor", version }`, and `instructions` naming the tools and the rule that gate decisions are recorded as the calling person), `notifications/initialized` (accepted, `202`), `ping` (result `{}`), `tools/list` (all six tools, no pagination), and `tools/call`.
- **Tool results.** `tools/call` returns `{ content: [ { type: "text", text } ], structuredContent, isError }`, where `text` is the JSON serialization of `structuredContent`. Arguments that fail the tool's `inputSchema`, and every error of the mirrored operation (`403`, `404`, `409`, `410`, `422`, `429`, `503`), are **tool errors**: `isError: true` and `structuredContent` is the operation's Problem Details object (`type`, `title`, `status`, and its `code`, `errors`, or other members as the REST route returns them). They are never JSON-RPC errors.
- **Rate.** At most 120 `tools/call` requests per minute per MCP key, and per user for session calls; above it, HTTP `429 rate-limited` with `Retry-After` before the body is read. The mirrored operations' own limits (for example ATS-007's per-user search limits) also apply, as tool errors.

### 6.3 Tools mirror their REST operations (CE, S1 and S3)

- Each tool runs the operation named in §7.4 as the calling user. Permissions, `BusinessUnitScope`, masking through `PiiMasker`, consent checks, rate limits, locks, and audit rows are those of the REST operation.
- Where a REST operation is "users only, never an API key", the **read and non-gate tools** are allowed, because their principal is a user (§6.1). This amends, for `/mcp` only, ATS-007 §7.1 (talent pool search). Their REST routes are unchanged and still refuse every API key.
- **A key never rejects or hires a candidate (P1).** Entering a stage of category `rejected` or `hired` is a decision about a candidate, and leaving one undoes it, so `ats_move_application_stage` refuses both (§7.4); the person does it in Veytor. The REST moves refuse both to an API key too (pipeline spec §7.4). The check is by category, not by stage name.
- **A key never closes a human gate (P1).** `ats_submit_human_gate_decision` only **proposes** a decision (§6.3a). No gate (ATS-003 §7.2 `jobs.approve`, ATS-013 §7.1 `shortlist.decide`, ATS-015 §7.1 `offers.approve`) changes state until the person confirms the proposal in Veytor with their own session. This keeps the REST rule "users only, never an API key" true for every gate, and it keeps a decision about a candidate (a finalist rejection) from being made while the person is away.
- Separation of duties holds through the tool as on REST: a person who submitted a job or an offer cannot approve it through MCP either (`403 self-approval-not-allowed` as a tool error), with the owner exception of each spec.
- **Audit attribution (B6).** An operation called through an MCP key writes the same `audit_logs` rows as through REST, with `actor: { kind: "user", id }` of the key's user and `via_api_key_id` recording the key. A session call through the playground records `via: "mcp"` without a key ID. Nothing else in the operation's own row differs; a gate decision through MCP also leaves the proposal evidence of §6.3a.
- `ats_get_candidate_dossier` also writes one `audit_logs` row, `candidate.dossier_read` (subject the candidate, details the sections returned), because it hands a candidate's record to an external agent.

### 6.3a Gate decision proposals (CE, S3 and S4)

- `ats_submit_human_gate_decision` validates the arguments like the REST route (permissions, scope, the current state, separation of duties, `approval_id`, `revision`, `recipient_tag`) and, when they would pass, **records a pending proposal** (§5.5) instead of deciding. Its result is `{ status: "pending_confirmation", proposal_id, expires_at, confirm_path }`. A call that the REST route would refuse returns the same tool error as REST. No gate row, stage, or candidate state changes, and no `audit_logs` row of the gate is written, until confirmation.
- **Confirmation** is `POST /v1/me/gate-proposals/{id}/confirm` (§7.3a), made by the proposing person with a session cookie (the `Origin` check applies; an API key never confirms, and neither does another user). It runs the mirrored `ats-core` function as that user, in one transaction with the proposal's single-use status change, re-checking the binding: the gate and subject, the `approval_id` or `revision` and `recipient_tag`, and the decision. If any no longer holds (the job was withdrawn and resubmitted, the offer revised, the recipient changed, the dossier already decided), the proposal becomes `superseded` and the confirmation gets `409 conflict` with `code: "proposal-stale"`; nothing is decided.
- A proposal lives 1 hour (`expires_at`); an expired proposal cannot be confirmed (`409`, `proposal-expired`). Confirming twice commits once (the second call gets `409`, `proposal-used`). A new proposal for the same gate, subject, and person replaces the earlier pending one.
- **Proposals follow their key.** The pending proposals a key carried are cancelled **in the same transaction** that revokes it, by every path: a password change or reset (§5.1), `DELETE /v1/me/mcp-keys/{id}`, `DELETE /v1/mcp-keys/{id}`, and expiry is not needed because a proposal outlives its key only up to its own 1 hour. They are also cancelled when the user is deactivated, and on `DELETE` of the proposal by the person. Confirmation re-checks under the proposal's lock that the proposing key is still live (not revoked, user active) and refuses otherwise with `409 proposal-stale`.
- **Audit.** `mcp_gate_proposal.created` (details: the gate, the subject ID, the decision, the proposing `via_api_key_id` or `via: "mcp"`), and on confirmation the gate's own audit row exactly as REST writes it, with the user as actor, plus `confirmed_proposal_id` and the proposing `via_api_key_id`. The person's session is the credential that closed the gate; the key only carried the proposal.
- **Board alternative to this default (Q1).** If the Board decides that a key decides without a confirmation, the tool would commit at once as the key's person. This spec does not ship that.

### 6.4 Gate events (CE, S2 and S4)

| Event | Written when | Slice |
| :--- | :--- | :--- |
| `job.approval_requested` | A job moves from `draft` to `pending_approval` (job requisitions §7.4, submit). Every submission, also after a rejection. | S2 |
| `shortlist.ready_for_review` | An Autopilot run enters `awaiting_human_judgement`, and each time a replacement's dossier becomes `ready` or `failed` while the run is in that status (ATS-013 §6.1). | S4 |
| `offer.approval_requested` | An offer moves from `draft` to `pending_approver` (ATS-015 §7.3, submit). Every submission, also after a rejection or a recall. | S4 |

- **Atomic with the gate (B3).** The event row and its deliveries are written, and the dispatch job is enqueued, in the transaction that commits the gate's change. A rolled-back change writes nothing; a committed change always has its event (when an endpoint subscribes, §5.3).
- **One emitter.** The three gate operations call one `ats-core` function, `webhooks::emit(tx, GateEvent)`, typed so that only the four event types of §5.3 exist and `data` can hold only the fields of §7.6.

### 6.5 Signing (CE, S2)

- Every delivery attempt is a `POST` with `Content-Type: application/json`, `User-Agent: Veytor-Webhooks/1`, `X-Veytor-Event: <type>`, `X-Veytor-Delivery: <delivery id>`, and `X-Veytor-Signature: t=<unix seconds>,v1=<hex>`.
- `v1` is the lowercase hex HMAC-SHA256, keyed with the endpoint's secret (the whole `whsec_…` string as bytes), of `<t>.<raw body>`: the decimal timestamp, a full stop, and the exact bytes sent. `t` is the attempt's time on the injectable clock, so each attempt has a fresh signature over the same body.
- The body is the same bytes on every attempt of a delivery and on a redelivery (§7.6).
- Receivers are told (in `docs/integrations/webhooks.md`, S2) to recompute the signature in constant time, reject a `t` more than 5 minutes from their clock, and deduplicate by the payload's `id`.
- **Rotation** replaces the secret at once; the next attempt of every pending delivery is signed with the new secret.

### 6.6 Endpoint URL rules and outbound safety (CE, S2)

- **At save** (`POST` and `PATCH`): the URL parses as an absolute URL; the scheme is `https` (or `http` when `WEBHOOK_ALLOW_HTTP` is true, default false); it has no user information; it is at most 2,048 characters; when its host is an IP literal, the address is allowed (below). Failures: `422 webhook-url-rejected` with the rule.
- **At every attempt** (B4): the host is resolved, and **every** resolved address must be allowed, or the attempt fails with `blocked_address` and is not retried. The connection goes to an address that passed the check (no second resolution). Redirects are not followed (a `3xx` fails with `redirect`, not retried). No proxy from the environment is used. Connect timeout 5 seconds, total timeout 10 seconds; at most 4 KiB of the response body is read, then discarded.
- **Blocked addresses**, unless inside a CIDR of `WEBHOOK_ALLOWED_CIDRS` (operator setting, default empty, for intranet targets of a self-hosted install and for E2E): loopback, unspecified, private (RFC 1918), shared address space (`100.64.0.0/10`), link-local (including `169.254.169.254`), multicast, broadcast, documentation and reserved ranges, the other special-purpose IPv4 blocks (`192.0.0.0/24`, AS112 `192.31.196.0/24` and `192.175.48.0/24`, 6to4 relay `192.88.99.0/24`, benchmarking `198.18.0.0/15`), every IPv6 address outside global unicast (`2000::/3`), which includes unique local (`fc00::/7`) and link-local, the IETF protocol assignments (`2001::/23`, which holds Teredo), all of 6to4 (`2002::/16`), and IPv4-mapped, IPv4-compatible, and NAT64 (`64:ff9b::/96`) forms of a blocked IPv4 address. It is the classifier that AI endpoints and SSO use. An operator who needs a 6to4 or AS112 target adds it to `WEBHOOK_ALLOWED_CIDRS`. A block of either list covers an IPv6 address when it covers that address or the IPv4 address it carries, 6to4 included.
- **Operator denylist and the deployment itself.** `WEBHOOK_DENIED_CIDRS` (operator setting, default empty) lists addresses that are refused even when they are public, for services the deployment runs on addresses the worker can reach. It wins over `WEBHOOK_ALLOWED_CIDRS`. A URL whose host and effective port equal those of `PUBLIC_ORIGIN` is refused by default (rule `own_origin`, at save and at every attempt), and so is any resolved address inside `WEBHOOK_DENIED_CIDRS`. These checks reduce what an endpoint can reach; they cannot know every service on a network, so the operator keeps the denylist current.

### 6.7 Retries (CE, S2)

- An attempt **succeeds** on any `2xx`. It is **retried** on a network error, a timeout, a TLS error, a `5xx`, `408`, or `429`. Any other status, a redirect, and a blocked address make the delivery `failed` at once.
- A delivery has at most 8 attempts. Attempt `n + 1` is due `min(6 hours, 1 minute × 4^(n − 1))` after attempt `n` (1, 4, 16, and 64 minutes, about 4.3 hours, then 6 hours twice), with up to 20% random jitter added; for a `429` with a `Retry-After` the delay is the larger of the two, still at most 6 hours. After the eighth failed attempt the delivery is `failed`.
- Attempts are counted when a worker claims them, the result is written with a fence on the attempt number, and a claim lost for 15 minutes is retried, as in the pipeline spec §7.5 (ADR 0008 §2) (B3). **Admission** is the last step before the request is written: after the URL rules and the address check (§6.6) and after the connection (and TLS) is set up, the dispatcher re-reads the delivery (still `pending`) and its endpoint (exists, enabled, and the URL as it is now) in a read that sees committed disabling, deletion, and URL changes. If the URL differs from the one that was validated, or the delivery or endpoint no longer qualifies, nothing is written to the connection, it is closed, and the attempt ends as `cancelled` (or restarts validation for a changed URL). Only then is the request written. The guarantee is "no attempt is admitted after the delivery is `succeeded`, `failed`, or `cancelled`, or after its endpoint is disabled or deleted"; a request already admitted (written) may complete and is not aborted, and its result is discarded by the fence when the delivery was cancelled.
- Disabling or deleting an endpoint cancels its `pending` deliveries (`cancelled`). Re-enabling it does not resume them; a person may redeliver.
- Deliveries are independent: no ordering is promised between events, and one endpoint's failures never delay another's.
- Each worker process runs at most 32 attempts at once, at most 8 of them for one organization and at most 4 for one endpoint. A dispatch task over either limit is put back for 5 seconds before the claim: no attempt is counted, and only its `next_attempt_at` moves, to the end of those 5 seconds, so that recovery does not take it for lost. A task enqueued with a delay (a put-back or a retry) stands behind one enqueued without, so waiting deliveries never stand in front of a new one.

## 7. Contracts

### 7.1 Permissions (amends the multi-tenant spec §6.2)

| Permission | Scope | Granted to |
| :--- | :--- | :--- |
| `mcp_keys.manage_own` | organization | **new:** owner, admin, and a member who holds `recruiter` or `hiring_manager` in at least one active business unit; users only. Creates, lists, and revokes the caller's own MCP keys. |
| `webhooks.manage` | organization | **new:** owner, admin; users only. Manages webhook endpoints and reads their deliveries. |

- Owners and admins also list and revoke every MCP key of the organization with the existing `api_keys.manage` (§7.3); an API key never manages MCP keys or webhooks (`403`).
- S1 adds `mcp_keys.manage_own` and S2 adds `webhooks.manage`; the role matrix in `ats-core`, the multi-tenant spec's §6.2 table, `GET /v1/roles`, and its snapshot change in the slice that adds each.

### 7.2 The MCP endpoint (CE, S1)

| Operation | Principal | Request | Success | Errors |
| :--- | :--- | :--- | :--- | :--- |
| `POST /mcp` | MCP key, or session (§6.1) | one JSON-RPC 2.0 message (§6.2) | `200` JSON-RPC response, or `202` | `400 mcp-protocol-version`, `401`, `403 scope-required`, `403 csrf-rejected`, `406`, `413`, `415`, `429` |
| `GET /mcp`, `DELETE /mcp` | — | — | — | `405` |

The OpenAPI document describes `/mcp` as one operation with a JSON-RPC request and response schema. The tool catalog (`tools/list`'s result) is also committed as `openapi/mcp-tools.json`, generated from the same Rust types as the tools' validation, with a drift check like the OpenAPI document's (B2).

### 7.3 MCP keys (CE, S1)

| Operation | Permission | Request | Success | Errors |
| :--- | :--- | :--- | :--- | :--- |
| `POST /v1/me/mcp-keys` | `mcp_keys.manage_own`, session only | `{ name, expires_at, current_password }` (`expires_at` after now and at most 90 days ahead) | `201 { id, name, display_prefix, expires_at, created_at, key }`, the only time `key` is returned | `401 invalid-credentials` (wrong `current_password`, throttled like sign-in), `403 forbidden` (`password-required`, a user without a password), `409 conflict` (`mcp_keys.limit`, 5 live keys), `422 validation-failed`, `429 rate-limited`, `503` (lock timeout) |
| `GET /v1/me/mcp-keys` | `mcp_keys.manage_own`, session only | — | `200 { items }`: name, display prefix, created, last used, expires, revoked | |
| `DELETE /v1/me/mcp-keys/{id}` | `mcp_keys.manage_own`, session only | — | `204` | `404` (another user's key, too) |
| `GET /v1/mcp-keys` | `api_keys.manage` | `?cursor` | `200 { items, next_cursor }`: the above plus the user `{ id, display_name }`, newest first | |
| `DELETE /v1/mcp-keys/{id}` | `api_keys.manage` | — | `204` | `404` |

- Issuance and revocation follow ADR 0007 §1 (the caller rechecked under the lock, atomically with the write; bounded lock waits), with the lock order B1 fixes.
- `audit_logs`: `mcp_key.created` and `mcp_key.revoked`, subject the key's user, details the key ID and, for a revocation by an administrator, the revoker.
- MCP keys never appear in `GET /v1/api-keys`, and organization keys never appear here.

### 7.3a Gate decision proposals (CE, S3 and S4)

| Operation | Permission | Request | Success | Errors |
| :--- | :--- | :--- | :--- | :--- |
| `GET /v1/me/gate-proposals` | session only | `?status` (default `pending`), `?cursor` | `200 { items, next_cursor }`: `{ id, gate, subject_id, business_unit_id, decision, comment, via_key_prefix, expires_at, status }` | |
| `POST /v1/me/gate-proposals/{id}/confirm` | session only, and the permission of the mirrored gate operation, checked now | — | `200` the mirrored operation's response | `404` (another user's proposal, too), `403` (the operation's own errors, such as `self-approval-not-allowed`), `409 conflict` with `code` `proposal-stale`, `proposal-expired`, or `proposal-used`, and the operation's own `409`s |
| `DELETE /v1/me/gate-proposals/{id}` | session only | — | `204` (status `cancelled`) | `404` |

- Confirmation and cancellation follow ADR 0007 §1 (the proposal row and the gate's rows under the guarded `TenantTx`, bounded lock waits).

### 7.4 Tools (CE, S1 and S3; gate kinds S4)

Every tool's `inputSchema` has `additionalProperties: false`. IDs are UUID strings. `business_unit_id` selects the unit as the REST path does, through `BusinessUnitScope`.

| Tool | Arguments | Mirrors | `structuredContent` on success | Annotations | Slice |
| :--- | :--- | :--- | :--- | :--- | :--- |
| `ats_list_open_jobs` | `{ business_unit_id?, cursor?, limit? }` (`limit` 1 to 50, default 20) | `GET …/jobs?status=open` (job requisitions §7.1) per unit | `{ items, next_cursor }`: the REST job list items with `business_unit_id`; without `business_unit_id`, open jobs of every unit where the caller holds `jobs.read`, newest `opened_at` first, then ID. **Composition:** the tool calls the per-unit `ats-core` list for each such unit (a unit without `jobs.read` is skipped, never an error), merges the pages by that order, and returns `limit` items; `next_cursor` is a sealed cursor holding each unit's keyset position, so a page repeats nothing and misses nothing between calls | read-only | S1 |
| `ats_create_job_draft` | `{ business_unit_id, title, …the optional content fields of job requisitions §5.1, openings? }` | `POST …/jobs` (§7.1) | the REST job, with `compliance` | not read-only, not destructive | S1 |
| `ats_search_talent_pool` | `{ business_unit_id, semantic_text?, filter?, cursor?, limit? }` | `POST …/talent-pool/search` (ATS-007 §7.2) | `TalentSearchResult` as REST returns it | read-only | S3 |
| `ats_get_candidate_dossier` | `{ business_unit_id, candidate_id }` | `GET …/candidates/{id}` (consent spec §7.1), `GET …/candidates/{id}/applications` (pipeline §7.3), and, from S4, `GET …/shortlist-dossiers/{id}` (ATS-013 §7.3) | `{ candidate, applications, shortlist_dossiers }`: each part exactly as its REST read returns it; `applications` only with `applications.read`, `shortlist_dossiers` only with `shortlist.review` (each otherwise `null`), and the dossiers of the candidate's current, not purged shortlist places in the unit. `candidate` includes `job_preferences` (desired pay and contract types) for a caller who may see it, masked as on REST for a `client_reviewer`; `candidate.dossier_read` records the read. `candidate` and `applications` are read in one snapshot, with the audit row | read-only | S3 (shortlist part S4) |
| `ats_move_application_stage` | `{ business_unit_id, application_id, from_stage_id, to_stage_id, expected_revision }` | `POST …/applications/{id}/move-stage` (pipeline §7.4) | the REST application; **a source or destination stage of category `rejected` or `hired` is refused** (see below) | not read-only, not destructive | S3 |
| `ats_submit_human_gate_decision` | one of the three shapes below, chosen by `gate` | below (validated like the route; **proposes**, §6.3a) | `{ status: "pending_confirmation", proposal_id, expires_at, confirm_path }`, or the mirrored route's tool error | not read-only, not destructive, not idempotent | S3 (`job_approval`), S4 (`shortlist`, `offer_approval`) |

`ats_submit_human_gate_decision` shapes (`oneOf` on `gate`):

| `gate` | Arguments | Mirrors |
| :--- | :--- | :--- |
| `job_approval` | `{ gate, business_unit_id, job_id, approval_id, decision: "approve" \| "reject", comment? }` (`comment` required for `reject`) | `POST …/jobs/{id}/approve` or `…/reject` (job requisitions §7.4) |
| `shortlist` | `{ gate, business_unit_id, dossier_id, decision: "approve_final_interview" \| "reject_finalist", feedback? }` | `POST …/shortlist-dossiers/{id}/decision` (ATS-013 §7.3) |
| `offer_approval` | `{ gate, business_unit_id, offer_id, revision, recipient_tag?, decision: "approve" \| "reject", comment? }` (`comment` required for `reject`; `recipient_tag` required for `approve`, as the offer response shows it to approvers, and an approval after the recipient changed gets `409 offer-recipient-changed`, ATS-015 §7.3) | `POST …/offers/{id}/approve` or `…/reject` (ATS-015 §7.3) |

Before S4, the `shortlist` and `offer_approval` shapes are not in the schema; a call with them fails the `inputSchema` (tool error `validation-failed`).

### 7.5 Webhook endpoints (CE, S2)

| Operation | Permission | Request | Success | Errors |
| :--- | :--- | :--- | :--- | :--- |
| `POST /v1/webhook-endpoints` | `webhooks.manage` | `{ url, description?, events, enabled? }` | `201` endpoint plus `secret`, the only time it is returned | `409 conflict` (`webhooks.limit`, 10 endpoints), `422 validation-failed`, `422 webhook-url-rejected`, `503 encryption-not-configured` |
| `GET /v1/webhook-endpoints` | `webhooks.manage` | — | `200 { items }` | |
| `GET /v1/webhook-endpoints/{id}` | `webhooks.manage` | — | `200` endpoint | `404` |
| `PATCH /v1/webhook-endpoints/{id}` | `webhooks.manage` | any of `{ url, description, events, enabled }` | `200` endpoint | `404`, `422` |
| `DELETE /v1/webhook-endpoints/{id}` | `webhooks.manage` | — | `204` (deliveries deleted, pending ones never attempted again) | `404` |
| `POST /v1/webhook-endpoints/{id}/rotate-secret` | `webhooks.manage` | — | `200` endpoint plus the new `secret` | `404`, `503 encryption-not-configured` |
| `POST /v1/webhook-endpoints/{id}/test` | `webhooks.manage` | — | `202 { delivery_id }`: a `webhook.test` event and its delivery to this endpoint, even when disabled | `404` |
| `GET /v1/webhook-endpoints/{id}/deliveries` | `webhooks.manage` | `?status&cursor` | `200 { items, next_cursor }`, newest first: `{ id, event: { id, type, created_at }, status, attempts, last_status_code, last_error, next_attempt_at, last_attempt_at, succeeded_at, redelivery_of }` | `404` |
| `POST /v1/webhook-endpoints/{id}/deliveries/{delivery_id}/redeliver` | `webhooks.manage` | — | `202 { delivery_id }`: a new delivery of the same event (same body and event `id`) | `404`, `409 conflict` (the original is still `pending`, or the endpoint is disabled and the delivery is not a test: `webhooks.endpoint_disabled`) |

- Endpoint = `{ id, url, description, events, enabled, secret_rotated_at, created_at, updated_at }`. The secret is never returned except as `secret` in the two responses above.
- `audit_logs`: `webhook_endpoint.created`, `.updated` (the names of the changed fields), `.deleted`, `.secret_rotated`, `.test_sent`, `webhook_delivery.redelivered`; subject the endpoint; never the URL or the secret.

### 7.6 Event payloads (CE, S2 and S4)

```json
{
  "id": "<webhook event id>",
  "type": "job.approval_requested",
  "created_at": "2026-12-05T12:00:00Z",
  "organization_id": "<uuid>",
  "business_unit_id": "<uuid>",
  "data": { }
}
```

| Type | `data` |
| :--- | :--- |
| `job.approval_requested` | `{ job_id, approval_id, submitted_by_user_id }`: what `ats_submit_human_gate_decision` with `gate: "job_approval"` needs. |
| `shortlist.ready_for_review` | `{ autopilot_run_id, job_id, pending_dossier_ids }`: the dossiers whose `human_decision` is `pending`. |
| `offer.approval_requested` | `{ offer_id, application_id, job_id, revision, approver_user_ids }`: what `gate: "offer_approval"` needs. |
| `webhook.test` | `{ endpoint_id }` |

No name, email, title, free text, or candidate field. The orchestrator reads what it needs through MCP with a person's key, under that person's permissions and masking.

## 8. Edition split

Everything is Community Edition. In the Enterprise build, `PiiMasker` masks tool results for an external-client unit's reviewer exactly as it masks the mirrored REST responses (ADR 0003 §5); no tool, event, or route differs between editions. The edition parity transcript gains `initialize`, `tools/list`, one `tools/call`, and an endpoint creation (secret normalized).

## 9. Slices

Slices are ordered by dependency. Each one cuts through what it needs of the database, the API, and the UI, and is verifiable on its own. S1 and S2 have no dependency on each other and start together; between them they deliver the whole API contract (the MCP key routes, `/mcp`, and the webhook routes, with OpenAPI, the tool catalog, and the generated types) that S5 starts on. S5 does not wait for S3 or S4.

**Shared with epics in flight** (so engineers on different epics can work at once):

| Slice | Shared tables and files |
| :--- | :--- |
| S1 | Tables: `api_keys` (ATS-001 S8a1 to S8a3), `users`, `business_unit_memberships` (read), `jobs` (read), `audit_logs`. Files: the authentication extractor and the order of checks (`crates/ats-api/src/auth/`; ATS-001 S8a2, S11), the role matrix and its snapshot (`crates/ats-core/src/auth/`; every epic that adds a permission: ATS-008, ATS-009, ATS-010, ATS-011, ATS-012, ATS-013, ATS-015, ATS-020), the job draft functions (`crates/ats-core/src/jobs/`; ATS-003 S3, S4, ATS-020), the router (`crates/ats-api/src/routes/`), `openapi/openapi.json`, the generated types, the cross-tenant proptest harness, the parity transcript (`crates/ats-diff-oracle`), a new file in `migrations/`. |
| S2 | Tables: `job_approvals` and the submit function (ATS-003 S3), `audit_logs`. Files: the secrets module (`crates/ats-core/src/secrets.rs`; ATS-001 S9), the role matrix and its snapshot, `crates/ats-workers/src/lib.rs` (ATS-004 S2, ATS-005 S2, ATS-008, ATS-009, ATS-012, ATS-013 S2), the typed configuration (`crates/ats-core/src/config.rs`), `openapi/openapi.json`, the generated types, the cross-tenant proptest harness, `docs/deployment/`, a new file in `migrations/`. |
| S3 | Tables: `candidates`, `applications`, `stage_transitions`, `audit_logs`, the talent pool index (ATS-007 S1). Files: the stage move function (`crates/ats-core/src/pipeline/`; ATS-004 S2, S6, ATS-013, ATS-015), the job approval functions (ATS-003 S3), the talent pool search function (ATS-007 S1, S2), the candidate read (ATS-002, ATS-006), `crates/ats-diff-oracle`. |
| S4 | Tables: `shortlist_dossiers`, `autopilot_runs` (ATS-013), `job_offers`, `offer_approvals` (ATS-015). Files: the dossier decision and the run's status transition (`crates/ats-core/src/autopilot/`; ATS-013 S2, S3, S5), the offer submit, approve, and reject functions (`crates/ats-core/src/offers/`; ATS-015 S2, S3). |
| S5 | Files: the settings sub-navigation and router (`frontend/src/routes/_app/settings/`; ATS-001 S8b, S9b, ATS-005, ATS-022), the locale bundles `frontend/src/locales/en-US.json` and `pt-BR.json`, the Playwright fixtures and E2E servers' environment (`frontend/e2e/`). |

### S1. MCP keys and the `/mcp` endpoint with the job tools (backend; full gate)

Depends on: ATS-001 S8a1 and S8a2, both on `main` (§11.4). Waits for: the ADR answering B1, B2, and B6. Authentication change: kept smaller on purpose; its pull request gets the adversarial review.

1. MCP keys (§5.1) in the storage B1 decides, with the migration, forced row-level security, the schema test, and the `CHECK`s of §5.1 (exactly `mcp:invoke`, a user, an expiry within 90 days, no grant); the routes of §7.3 with the ADR 0007 §1 recheck and bounded lock waits; 5 live keys per user; `audit_logs` rows; organization keys and MCP keys never listed together.
2. **Authentication (§6.1):** an MCP key on `/mcp` runs as its user with the permissions read at the request (a test changes the user's membership between two calls and sees the second call follow it); a deactivated user's key, a revoked key, an expired key, and a key with a cookie get `401`; an organization key gets `403 scope-required`; an MCP key on a REST route gets what a request without a key gets; a wrong `Origin` with a key gets `403 csrf-rejected`; the playground's session call needs `Origin`; `last_used_at` at most once per minute. A password change or reset revokes the user's MCP keys in the same transaction as their sessions, with a test that a key issued before recovery fails after it and a test that races issuance against the reset (the key is revoked or refused, never live); creating a key needs the current password: a session that was live before a password change cannot issue a key after the change commits (both orders tested, with the password change and the issuance racing), a wrong password issues nothing and counts toward the sign-in throttle; creating a key sends the notice email. No log line contains the secret, and the log capture test also sends an unrecognized method and an unknown tool name and finds only the `unknown` label (§4).
3. **Transport and envelope (§6.2):** `405`, `406`, `413`, `415`, `202`, `initialize` with version negotiation, `MCP-Protocol-Version`, `ping`, `tools/list`, and `tools/call`; the rate limit; **the envelope proptest** (§10): for arbitrary bytes, arbitrary JSON values, and mutations of valid requests (each member removed, retyped, or duplicated; extra members; arrays; `id` of every JSON type; `jsonrpc` other than `"2.0"`), the response is either `202` with an empty body for a valid notification or response, or `200` with exactly one object that has `jsonrpc: "2.0"`, exactly one of `result` and `error`, an `id` equal to the request's valid `id` or `null`, and an error `code` among the five of §6.2; never a `5xx`. A client response of the shape of §6.2 is `202`, and any other message without a `method` is `-32600`.
4. **The tool registry (B2)** with `ats_list_open_jobs` and `ats_create_job_draft` calling the same `ats-core` functions as REST, tool errors as Problem Details (§6.2), the committed `openapi/mcp-tools.json` with its drift check, and the audit attribution of §6.3 (B6).
5. `mcp_keys.manage_own` joins the role matrix (§7.1): snapshot, `GET /v1/roles`, the multi-tenant spec table; an interviewer-only member gets `403`.
6. **Proptest, zero cross-tenant access:** the harness covers MCP keys and every new operation, with MCP key principals, and foreign organization, unit, and job IDs in tool arguments. The parity transcript gains `initialize`, `tools/list`, and one `tools/call`.

### S2. Signed webhooks: endpoints, the outbox, signing, retries, and `job.approval_requested` (backend; full gate)

Depends on: ATS-003 S3 (§11.4). Waits for: the ADR answering B3, B4, and B5. Writes to an external provider and a worker with retries: its pull request gets the adversarial review.

1. Migration adds `webhook_endpoints`, `webhook_events`, and `webhook_deliveries` (§5.2 to §5.4) with forced row-level security, composite foreign keys, and every `CHECK`. The schema test passes.
2. The routes of §7.5 with the secret generated, encrypted (B5), shown once, and rotated; `503 encryption-not-configured` storing nothing; the 10-endpoint limit; `webhooks.manage` in the role matrix (§7.1); `audit_logs` rows without the URL or the secret (canary).
3. **URL rules (§6.6):** a table test of accepted and rejected URLs at save; a proptest over IPv4 and IPv6 addresses (including mapped, compatible, NAT64, 6to4, and Teredo forms) proving every blocked range is refused unless inside `WEBHOOK_ALLOWED_CIDRS`; at attempt time a host that resolves to one allowed and one blocked address is refused; the connection goes to the checked address (a resolver double that answers differently on a second lookup is never asked twice); no redirect followed; no environment proxy; a public address inside `WEBHOOK_DENIED_CIDRS` is refused even when `WEBHOOK_ALLOWED_CIDRS` covers it, and a URL with the host and port of `PUBLIC_ORIGIN` is refused (`own_origin`) at save and at attempt.
4. **The emitter (§6.4):** `webhooks::emit` called by the job submit in its transaction: a committed submission has exactly one event and one delivery per subscribed enabled endpoint and an enqueued dispatch; a rolled-back submission has none (test with a forced failure after the emit); no endpoint means no row.
5. **Dispatch (§6.5, §6.7)** through the `WebhookTransport` trait: `HttpWebhookTransport` (the real adapter, `hyper` over `tokio-rustls`, as ADR 0020 B4 decides, with the rules of §6.6) and `RecordingWebhookTransport` (the in-repo double with scripted responses). Tests on the injectable clock: the headers; the signature equals an independent HMAC computed in the test, over the exact body bytes; the same body on every attempt and on a redelivery; a fresh `t` per attempt; success on `2xx`; retries on `5xx`, `408`, `429`, timeouts, and connection errors with the schedule and jitter bounds of §6.7; `Retry-After`; no retry on other `4xx`, redirects, and blocked addresses; `failed` after the eighth attempt; the claim, the fenced write, and the lost-claim retry; disable and delete cancel pending deliveries; **a barrier test** disables, then separately deletes, the endpoint (and changes its URL) at each point between the claim and the admission, including after address validation and after the connection is set up, and finds that nothing is written to the old URL; a test that disables the endpoint after admission finds the request complete and its result discarded; rotation signs the next attempt with the new secret. A local HTTP receiver test exercises `HttpWebhookTransport` end to end over a loopback address allowed by `WEBHOOK_ALLOWED_CIDRS`.
6. `POST …/test` and `…/redeliver`; the delivery log; the 30-day sweep.
7. `docs/integrations/webhooks.md`: the payloads of §7.6, the headers, and how to verify a signature, with a reference snippet; `docs/deployment/` documents `WEBHOOK_ALLOW_HTTP`, `WEBHOOK_ALLOWED_CIDRS`, and `WEBHOOK_DENIED_CIDRS`.
8. **Proptest, zero cross-tenant access:** the harness covers the three tables and every new operation with foreign endpoint and delivery IDs. The parity transcript gains an endpoint creation with the secret normalized.

### S3. The talent pool, dossier, stage move, and job approval tools, and the differential test (backend; full gate)

Depends on: S1, ATS-003 S3, ATS-004 S1, ATS-007 S1 (§11.4). Waits for: the ADR answering B2 and B6. A human-gate decision through a key: its pull request gets the adversarial review.

1. `ats_search_talent_pool` (§7.4): ATS-007's consent filtering, masking, AI audit rows, `talent_pool.searched`, the per-user rate limit (shared with the user's REST calls), and the sealed cursor, as tool results and tool errors; an organization key still gets `403` on the REST route.
2. `ats_get_candidate_dossier` (§7.4) with the parts gated by their permissions, masking through `PiiMasker` in both editions, the `candidate.dossier_read` audit row, and `null` parts for a caller without `applications.read`.
3. `ats_move_application_stage` with every error of the REST move (`409 stage-conflict` with `current_stage_id`, `409 pipeline-conflict`, `422`), the stage-entry automations and the move's audit row exactly as on REST, **except that a destination stage, or a `from_stage_id`, whose `category` is `rejected` or `hired` is refused with `422 validation-failed` (`code: "gate-required"`) for a key principal and for a playground session call** (§6.3, P1): the check reads the stage's category, never its name or default key, so renaming the rejected stage changes nothing. A test moves to the rejected stage, and to the hired stage, through the tool and gets the refusal with no change of state, renames the stage and repeats it with the same result, and shows the same move through the REST route with a session still succeeds; a move out of each of those stages is refused the same way (pointer `/from_stage_id`); moves among `active` stages stay allowed.
4. `ats_submit_human_gate_decision` with `gate: "job_approval"` and the proposals of §6.3a: `mcp_gate_proposals` (§5.5) with its migration and schema test; the tool records a proposal for approve and reject; **a test that a valid approver's MCP key alone leaves the job in `pending_approval`** with no gate audit row; `/v1/me/gate-proposals` (§7.3a) confirms it with the person's session as that person (the gate audit row names the user, `confirmed_proposal_id`, and `via_api_key_id`), and refuses an API key, another user, a second confirmation (`proposal-used`), an expired one, and one made stale by a resubmission (`proposal-stale`); `403 self-approval-not-allowed` already at proposal time; an organization key on the REST route still `403`; a password reset, and each of the two `DELETE` key routes, cancels the key's pending proposals (a revoked key's proposal confirmed afterwards gets `409`, tested).
5. **The differential test (§10):** for arbitrary sequences (1 to 40 steps) of the MCP mutations available (create a draft, move a stage, decide a job approval), with valid and invalid arguments (stage moves to the `rejected` and `hired` categories are left out of the sequences, because the tool refuses them by design and a dedicated test covers that) and two users (one who submits, one who approves), run the sequence once through REST with each user's session and once through MCP with each user's MCP key (a gate decision through MCP is a proposal followed by its confirmation with that user's session, so the compared state is the one after confirmation), on two organizations built identically from the same seed. After every step, the outcome (success, or the Problem Details `type`, `status`, and `code`) is equal, and at the end the rows of `jobs`, `job_openings`, `job_approvals`, `applications`, `stage_transitions`, `stage_automation_runs`, and `audit_logs` of the two organizations are equal over a **declared projection**: the domain rows after normalizing IDs and timestamps, and the audit events of the operations themselves (the gate's own row, the move, the job) with the `via_api_key_id` attribute removed. The MCP-only evidence is outside that projection and is asserted separately: `mcp_gate_proposal.created` and `confirmed_proposal_id` exist exactly once per confirmed MCP gate decision, `candidate.dossier_read` for dossier reads, and the REST path has none of them. 100% of cases must pass.
6. The cross-tenant proptest covers the new tools with foreign candidate, application, stage, job, and approval IDs.

### S4. Shortlist and offer gates: tools and events (backend; full gate)

Depends on: S2, S3, ATS-013 S1, ATS-013 S3, ATS-015 S1 (§11.4). Waits for: the ADR answering B3 and B6. A human-gate decision through a key: its pull request gets the adversarial review.

1. `ats_submit_human_gate_decision` with `gate: "shortlist"` (decisions final, feedback reasons validated, `409 shortlist-decision-made`, `409 autopilot-run-state`, the replacement and calibration effects exactly as on REST) and `gate: "offer_approval"`, each as a proposal confirmed by the person (a key alone changes no state, tested for each gate; `proposal-stale` when the revision, the recipient, or the dossier's decision changed) (`403 not-an-approver`, `403 self-approval-not-allowed`, `409` on a stale `revision`, the offer `approved` after the last approval); the `inputSchema` and `openapi/mcp-tools.json` gain both shapes.
2. `ats_get_candidate_dossier` gains `shortlist_dossiers` (with `shortlist.review` only).
3. `shortlist.ready_for_review` emitted on entering `awaiting_human_judgement` and on a replacement's dossier settling in it (§6.4), with `pending_dossier_ids`; `offer.approval_requested` on every submission, with the revision and the approvers; both atomic with their change (rolled-back tests as in S2).
4. The differential test of S3 gains the shortlist decision and the offer approve and reject, over `shortlist_dossiers`, `autopilot_runs`, `job_offers`, `offer_approvals`, and their `audit_logs` rows.
5. The cross-tenant proptest covers the new gate shapes with foreign dossier and offer IDs.

### S5. `/settings/mcp-and-webhooks` with the MCP playground (frontend; full gate)

Depends on: S1, S2. Builds on the API contract and the generated types S1 and S2 deliver; does not wait for S3 or S4 (the playground renders whatever `tools/list` returns).

1. A settings page `/settings/mcp-and-webhooks` in the settings sub-navigation, shown to users with `mcp_keys.manage_own` or `webhooks.manage`; each section shown only with its permission.
2. **MCP keys:** the caller's keys (name, prefix, created, last used, expires, revoked); create with a name and an expiry (30, 60, or 90 days; default 90), the key shown once with a copy button and a warning; revoke with confirmation; for owners and admins, an "All MCP keys" table with each key's user and revoke. A "Connect a client" panel shows the endpoint URL (`PUBLIC_ORIGIN` + `/mcp`) and a client configuration snippet with the key's placeholder.
3. **Playground:** calls `/mcp` with the session (§6.1). It lists the tools from `tools/list` (title, description, read-only badge), builds a form from the selected tool's `inputSchema` (strings, numbers, enums, booleans, arrays of strings, and `oneOf` by `gate`) with a raw JSON editor as an alternative, runs `tools/call`, and shows the result (`structuredContent` pretty-printed, a tool error as its Problem Details with the translated title) and the JSON-RPC request and response. A non-read-only tool asks for confirmation first, saying the change is real and will be recorded as the signed-in person.
4. **Webhooks:** list, create (URL, description, events as checkboxes), edit, enable and disable, delete with confirmation; the secret shown once after create and rotate, with a copy button; "Send test event"; the delivery log per endpoint (status badge, attempts, last status code or error, next attempt, timestamps) with a status filter and "Redeliver"; `422 webhook-url-rejected` shown on the URL field with its rule translated.
5. Empty, loading, and error states; semantic tokens only; `en-US` and `pt-BR` strings; keyboard reachable; Light and Dark.
6. **Decisions waiting for you:** a section (shown with `mcp_keys.manage_own`) listing the person's pending gate proposals from `GET /v1/me/gate-proposals` (gate, subject, decision, the key that proposed it, expiry) with Confirm and Cancel; stale and expired proposals shown as such. It is empty until S3 delivers the route, and the playground, on a `pending_confirmation` result, links to it.
7. **Playwright E2E** (§10): `frontend/e2e/mcp-playground.spec.ts` and `frontend/e2e/webhooks.spec.ts`.

## 10. Verification gate

Every slice passes the repository gate (`.claude/skills/verify/SKILL.md`) on its final commit, plus `cargo deny check licenses bans sources`. This epic adds no dependency (`hmac`, `sha2`, `reqwest`, `ipnet`, and `jsonschema` are already in the tree); any new crate goes to the CTO before it lands.

Gate mode: every slice runs the full gate. A backend slice without pages still changes `frontend/` through the regenerated API types.

- `proptest`: strict JSON-RPC 2.0 envelope compliance (S1); blocked address ranges (S2); zero cross-tenant access (S1 to S4).
- Differential test: MCP mutations against REST, state and `audit_logs` equal in 100% of cases (S3, extended in S4).
- Integration tests: MCP key authentication and the order of checks (S1); signing, retries, the claim pattern, atomic emission, and outbound safety with `RecordingWebhookTransport` and a loopback receiver (S2); each tool against its REST twin (S1, S3, S4).
- Playwright E2E, each in `en-US` and `pt-BR`, Light and Dark (S5):
  - **Playground execution** (`mcp-playground.spec.ts`): a recruiter creates an MCP key (shown once, then only its prefix), opens the playground, runs `ats_list_open_jobs` and sees the seeded open job, runs `ats_create_job_draft` after confirming and sees the draft in the jobs list, and gets a tool error shown as Problem Details for a draft without a title; once S3 is on `main`, the test also proposes a job approval in the playground, sees it under "Decisions waiting for you" with the job still pending, confirms it, and sees the job approved.
  - **Signed webhook round-trip** (`webhooks.spec.ts`): the test starts a local HTTP receiver on a loopback port (the E2E servers run with `WEBHOOK_ALLOW_HTTP=true` and `WEBHOOK_ALLOWED_CIDRS=127.0.0.1/32`); an admin creates an endpoint for that receiver subscribed to `job.approval_requested` and copies the secret; "Send test event" reaches the receiver, which verifies `X-Veytor-Signature` with its own HMAC-SHA256 implementation (Node `crypto`) and answers `200`, and the delivery log shows `succeeded`; a job submitted for approval by a fixture produces a signed `job.approval_requested` with the job's ID and `approval_id`; the receiver answers `503` to a second test event and the log shows it `pending` with one attempt and a next attempt time; a tampered secret on the receiver's side fails its verification (the receiver's check is real).

| Slice | `FEATURE_MAP.md` row (Feature) | E2E spec or test command | Gate mode |
| :--- | :--- | :--- | :--- |
| ATS-014 S1 | MCP keys (`mcp:invoke`, acting as their user, at most 90 days) and the stateless `/mcp` Streamable HTTP endpoint with the strict JSON-RPC 2.0 envelope, `initialize`, `tools/list`, `tools/call`, and the `ats_list_open_jobs` and `ats_create_job_draft` tools | `cargo test -p ats-core -p ats-api` (envelope proptest, MCP key authentication and order of checks, tool catalog drift, cross-tenant proptest, parity transcript) | Full (existing E2E suite) |
| ATS-014 S2 | Signed HMAC-SHA256 webhooks (`X-Veytor-Signature`): endpoints with encrypted secrets, the transactional outbox, outbound address safety, exponential retry on `5xx`, delivery log and redelivery, and `job.approval_requested` | `cargo test -p ats-core -p ats-api -p ats-workers` (signing, retry schedule, claim and fence, atomic emission, blocked-address proptest, loopback receiver) | Full (existing E2E suite) |
| ATS-014 S3 | MCP tools `ats_search_talent_pool`, `ats_get_candidate_dossier`, `ats_move_application_stage`, and `ats_submit_human_gate_decision` for job approvals, with the MCP-versus-REST differential test | `cargo test -p ats-core -p ats-api` (differential test on state and audit logs, tools against REST, cross-tenant proptest) | Full (existing E2E suite) |
| ATS-014 S4 | Shortlist and offer human gates through MCP, and the `shortlist.ready_for_review` and `offer.approval_requested` webhooks | `cargo test -p ats-core -p ats-api -p ats-workers` (differential test extended, atomic emission, gate tools) | Full (existing E2E suite) |
| ATS-014 S5 | `/settings/mcp-and-webhooks`: MCP keys, the interactive MCP playground, webhook endpoints, test events, and the delivery log | `frontend/e2e/mcp-playground.spec.ts`, `frontend/e2e/webhooks.spec.ts` | Full (UI) |

## 11. Decisions

### 11.1 Board questions

- **Q1. Who decides a human gate through MCP.** Every human gate in Veytor (job approval, the shortlist decision, offer approval) is "users only, never an API key", yet the epic asks for `ats_submit_human_gate_decision` over an API key. **Option A (recommended, what this spec ships):** the tool **proposes** the decision as the key's person, and the person **confirms it in Veytor** with their own session (§6.3a): an orchestrator can bring the decision to the person and complete the loop, but no gate closes, and no candidate is rejected, without the person present. **Option B (not shipped):** the key decides at once as its person, checked against their current permissions and separation of duties: simpler for integrators, but a standing key can approve a job or an offer, or reject a finalist, while the person is away, and the audit row then names a person who never saw the decision. The spec ships A; B needs the Board's decision recorded with its date.
- **Q2. What a webhook payload carries.** **Option A (recommended, what this spec ships):** IDs, statuses, and counts only; the receiver reads details through MCP with a person's key, under that person's permissions and masking. **Option B:** add display fields (job title, candidate name, offer amount) so a receiver can render a message without a second call: simpler for integrators, but candidate PII then leaves Veytor to a third-party URL with no masking, no consent check, and no audit of who read it.

Both are raised with the CEO in the epic report; this spec ships option A of each until the Board decides otherwise. Option A of Q1 is a change from the first revision of this spec, made after the security review.

### 11.2 Architecture decisions for the CTO (ADR)

| ID | Decision needed | What this spec assumes | Tickets it changes |
| :--- | :--- | :--- | :--- |
| B1 | MCP key storage and authentication: columns on `api_keys` (`scopes`, `user_id`, a nullable grant, and the `CHECK`s that keep the two kinds apart) versus a table of their own sharing the `tlv_` namespace; principal resolution on `/mcp` (a user principal re-read at each request, with the deactivated-user `401`); the order of checks and the `Origin` rule of §6.1 as an amendment to ADR 0003 §3; the lock order of issuance and revocation under ADR 0007 §1, including the user row lock shared with password reset and change, which revoke MCP keys in the same transaction as sessions (§5.1). On `main`, `api_keys.grant_role` is `NOT NULL` and a key has `created_by` but no `user_id`; B1 decides how an MCP key (no grant, a user) fits. | §5.1, §6.1, §7.3. | S1 |
| B2 | The MCP layer: one tool registry calling the same `ats-core` functions as the REST handlers (and how handler-held rules move into `ats-core`); JSON Schema 2020-12 for `inputSchema` and `outputSchema` generated from the same Rust types as validation; the committed `openapi/mcp-tools.json` and its drift check; mapping operation errors to tool errors. | §6.2, §6.3, §7.2, §7.4. | S1, S3, S4 |
| B3 | The webhook outbox: `webhooks::emit` called in the three gate operations versus a trigger on their `audit_logs` actions; the dispatch job enqueued on the same transaction; the claim, fence, and lost-claim retry of ADR 0008 §2 for attempts; the retry schedule on the injectable clock; the 30-day sweep. | §5.3, §5.4, §6.4, §6.7. | S2, S4 |
| B4 | Outbound HTTP safety: resolution and the address policy, connecting to the checked address (no second resolution), no redirects, no environment proxy, timeouts, TLS roots, the `WebhookTransport` trait and its placement, and the two settings. | §6.6. | S2 |
| B5 | The webhook secret: AES-256-GCM under `SECRETS_ENCRYPTION_KEYS` with the associated data of ADR 0003 §6 (organization, endpoint ID, table, column), key rotation of `SECRETS_ENCRYPTION_KEYS`, and the plaintext's lifetime in memory. | §5.2. | S2 |
| B6 | Audit attribution of a key acting as a user: `actor: { kind: "user", id }` with `via_api_key_id` (or `via: "mcp"` for a session call) and its effect on every `audit_logs` reader and on the differential test's normalization. | §6.3. | S1, S3, S4 |

### 11.3 Made in this spec (product)

| ID | Decision |
| :--- | :--- |
| P1 | A human gate is decided only by a person's own session. An organization key never decides; an MCP key can only propose a decision, which the person confirms in Veytor (§6.3a). |
| P2 | MCP never widens what anyone can do: a tool does exactly what its REST twin does, as the calling user, with the same checks and audit rows. |
| P3 | Webhooks carry IDs only. No candidate field, name, or free text leaves Veytor in an event. |
| P4 | MCP keys are personal, scoped to `/mcp`, expire within 90 days, are at most 5 per person, and stop when the person is deactivated or recovers the account with a password change or reset. |
| P5 | Webhook endpoints are an organization setting for owners and admins, at most 10 per organization, with URLs that cannot reach private, loopback, link-local, and reserved addresses, the deployment's own origin, or the operator's denied ranges (§6.6); the operator can allow intranet ranges, and keeps the denylist for services on public addresses. |
| P6 | Retries cover temporary failures only (`5xx`, `408`, `429`, network errors), at most 8 attempts within about 18 hours; a person can redeliver any event for 30 days. |
| P7 | Handing a candidate's record to an external agent is audited (`candidate.dossier_read`). |

### 11.4 Assumptions on unmerged contracts

| Contract | Delivered by | Used by |
| :--- | :--- | :--- |
| The approval gate: submit, approve, reject, `job_approvals`, `approval_id`, `jobs.approve`, separation of duties | ATS-003 S3 | S2, S3 |
| `applications`, stages, the single move with `from_stage_id` and its errors, the Underway transactional enqueue (ADR 0008 §2) | ATS-004 S1 | S3 |
| `POST …/talent-pool/search`, `TalentSearchResult`, its consent filtering, audit rows, and per-user rate limit | ATS-007 S1 (spec merged, code not yet) | S3 |
| `shortlist_dossiers`, the decision route and its errors, `shortlist.decide`, `shortlist.review`, the run statuses | ATS-013 S1 (spec pull request #84) | S4 |
| Dossiers settling (`ready` or `failed`), replacements, and the run's transition to `awaiting_human_judgement` | ATS-013 S3 (and S2, on which it builds) | S4 |
| `job_offers`, `offer_approvals`, submit, approve, reject, `revision`, `offers.approve`, separation of duties | ATS-015 S1 (spec merged, code not yet) | S4 |

Already on `main`: `api_keys`, the key format and verification, `POST`/`GET`/`DELETE /v1/api-keys`, the guarded `TenantTx` and `DbError::LockTimeout` (ADR 0007 §1) (ATS-001 S8a1, #113); Bearer authentication in `AuthContext`, the order of checks and the `Origin` exemption, `last_used_at` (ATS-001 S8a2, #141); `candidates`, `PiiMasker`, `audit_logs`, the consent guard (ATS-002); jobs, job drafts, and the legal guardrail (ATS-003 S1, S2); tenancy, roles, `BusinessUnitScope`, the secrets module with `SECRETS_ENCRYPTION_KEYS` (ATS-001); the OpenAPI document and its drift check, the generated API types, the Underway worker, and the injectable clock (ATS-000); ADR 0007, ADR 0008, and ADR 0009.

## 12. Phase 2

Beyond the epic's acceptance criteria; none of these is a slice of this epic.

- OAuth 2.1 authorization for MCP (the MCP authorization specification), so clients sign a person in instead of holding a key.
- Server-sent event streams, server-initiated notifications, `listChanged`, MCP resources, prompts, and sampling.
- More tools: scorecards, interview scheduling, offer drafting, natural-language talent pool search (ATS-007 S2), and rediscovery.
- MCP keys restricted to one business unit or to read-only tools, and an organization setting that turns MCP off.
- Webhooks for every domain event (applications, stage moves, offers accepted, erasure requests), per-endpoint business unit filters, and an outbound event catalog.
- A secret rotation overlap window (two valid signatures for a while), automatic disabling of failing endpoints, and configurable retention.
- Showing "decided through MCP" on job, shortlist, and offer pages.
- Email or chat notifications for human gates without a webhook receiver.

## 13. Glossary additions

Added to `GLOSSARY.md` by this spec's pull request, in a new "MCP server and webhooks" section.

- **MCP (Model Context Protocol)**: the open protocol external AI agents use to call tools. Veytor serves it at `/mcp` over Streamable HTTP with JSON-RPC 2.0.
- **MCP key**: a personal API key with the single scope `mcp:invoke`, accepted only on `/mcp`, that acts as the user who created it with that user's current permissions. Expires within 90 days.
- **Organization key**: an API key with a grant (ATS-001), as opposed to an MCP key.
- **Tool**: one operation an MCP client can call (`tools/call`), mirroring one REST operation.
- **Tool error**: a failed tool call reported as a result with `isError: true` and the operation's Problem Details, as opposed to a JSON-RPC error.
- **MCP playground**: the settings page section that runs tools through `/mcp` with the signed-in person's session.
- **Candidate dossier**: what `ats_get_candidate_dossier` returns: the candidate's record, their applications in the unit, and their shortlist dossiers, each as its REST read returns it.
- **Human gate**: a decision only a person may make: approving a job, deciding a shortlist finalist, or approving an offer.
- **Webhook endpoint**: an organization's HTTPS URL that receives signed gate events.
- **Webhook event**: one gate occurrence sent to endpoints, with IDs only.
- **Webhook delivery**: one event's sending to one endpoint, with up to 8 attempts.
- **Webhook signature**: `X-Veytor-Signature: t=<unix seconds>,v1=<hex HMAC-SHA256 of "<t>.<body>">`, keyed with the endpoint's secret.
