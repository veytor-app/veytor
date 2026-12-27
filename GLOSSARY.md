# Veytor Glossary

The shared vocabulary for code, specs, ADRs, and UI copy. Terms are listed alphabetically.

- **App shell:** the persistent frame around every signed-in page: sidebar, header, breadcrumb, theme toggle, locale switcher, and command palette.
- **Auth shell:** a `/auth/*` page (sign in, sign up, forgot password) that renders the auth layout and a validated form, but sends nothing yet.
- **Empty state:** the translated message a page shows when it has no data to display.
- **Legacy template string:** any name, logo, or copy from the upstream admin template that is not Veytor content. The frontend allows zero.
- **Generated API types:** the TypeScript types in `frontend/src/lib/api-types.gen.ts`, generated from the OpenAPI document by `pnpm --dir frontend generate:api`. Committed, never edited by hand; the frontend check fails when they drift from the document.
- **Locale:** a BCP 47 language tag (`en-US`, `pt-BR`) that selects the UI language bundle and `Intl` formatting. `en-US` is the default and fallback.
- **Locale bundle:** the JSON file of translated UI strings for one locale, under `frontend/src/locales/`.
- **Readiness probe:** the app shell's one background API call, `GET /readyz` through the API client. It renders nothing.
- **Route shell:** a route that renders the app shell, its page heading, and an empty state, but no feature logic yet.
- **Theme:** Light (`:root`) or Dark (`.dark`) rendering of the semantic tokens in `frontend/src/styles/tokens.css`.

## Shared core infrastructure

- **Organization (`organization_id`)**: the tenant. Every customer record belongs to exactly one organization, and no request can read or change another organization's data. Replaces the ATS-000 opaque ID.
- **Community Edition / Enterprise Edition**: the AGPL-3.0 build (`--no-default-features`) and the commercial build (`--features enterprise`). Community crates never import Enterprise code.
- **Liveness (`/healthz`)**: the process is up and answers HTTP. It checks no dependency.
- **Readiness (`/readyz`)**: the process can serve real traffic. It checks the database, migrations, and storage.
- **Problem Details**: the RFC 7807 JSON error format (`application/problem+json`) that every API error uses. Clients branch on its `type` URI (`urn:talvoro:problem:<slug>`).
- **Trace ID**: the request ID returned in `x-request-id` and in every Problem Details body. It links a user-visible error to the server log line.
- **OpenAPI document**: the OpenAPI 3.1 description generated from the API code and committed at `openapi/openapi.json`. Frontend types are generated from it.
- **Object store**: the storage trait for files (S3-compatible or local filesystem). Callers never pick a backend directly.
- **Object key**: the validated path of a stored object, always `orgs/<organization_id>/<namespace>/<id>`. Never built from a user-supplied file name.
- **Content kind**: one of the supported file types (PDF, DOCX, PNG, JPEG, OGG), detected from the file's magic bytes, never from its name or declared media type.
- **Magic bytes**: the signature at the start of a file (or, for DOCX, its ZIP directory) that identifies its real type.
- **Signed URL**: a time-limited link that grants read access to exactly one stored object.
- **Hard delete (erasure)**: physical removal of an object's bytes and every stored version, used to honor privacy erasure requests. Idempotent.
- **BYOK (bring your own key)**: each organization uses its own LLM provider account and key. Veytor never supplies or falls back to a key of its own.
- **LLM gateway**: the single entry point for every LLM call. It owns guardrails, untrusted-input delimiting, output validation, and usage records.
- **Provider adapter**: the gateway component that talks to one LLM API (OpenAI-compatible, Anthropic, Gemini, Ollama).
- **Fake provider**: the deterministic, offline provider used by every test. It returns schema-valid output and predictable token usage.
- **Contract fixture**: a recorded provider response, committed to the repo and served by a local mock server, used to test a real adapter without network access or a key.
- **Structured output**: an LLM answer that must validate against a JSON Schema. The gateway always validates it, whatever the provider claims.
- **Untrusted input**: any text not written by Veytor developers (resumes, cover letters, recruiter notes, web content). It is sanitized and wrapped in per-call delimiters so it is treated as data, never as instructions.
- **Purpose**: the short stable name of why an LLM call is made (for example `resume.extract`). Used for usage records and budgets.
- **Budget**: the maximum tokens an organization may use per calendar month (UTC). Checked before the provider is contacted.
- **Rate limit**: the maximum LLM calls an organization may make in one UTC minute window.
- **Reserve, then settle**: the budget protocol. Before an LLM call the gateway atomically reserves the estimated tokens; after it, the reservation is replaced by the tokens the provider reports.
- **Credential resolver**: the trait that returns an organization's LLM provider configuration and key. ATS-000 ships an environment resolver and a test resolver; stored per-organization credentials come with tenants.
- **SQLx offline mode**: compile-time query checks that read the committed `.sqlx/` metadata instead of a live database (`SQLX_OFFLINE=true`).
- **Usage record**: one row per LLM call with `organization_id`, purpose, provider, model, tokens, duration, and outcome. Never contains prompt or output text.
- **Embedding**: a numeric vector for a piece of text, produced through the gateway and always returned with its `model` and `dimensions`. How embeddings are stored (`pgvector` column, dimension, index) is decided in a later ADR.
- **Email sender**: the trait for transactional email (SMTP or Resend). Tests use Mailpit or the in-memory recording sender.
- **Idempotency key**: a caller-supplied key that makes a retried send or job safe to repeat.
- **Reservation**: the tokens the gateway holds for one LLM call before contacting the provider: the estimated input tokens plus `max_output_tokens`. It is taken atomically, only when it fits the remaining budget, and settled after the call (released when the provider never answered).
- **Budget window**: one UTC calendar month. Each organization has one budget counter row per budget window; a new month starts a fresh budget.
- **Rate window**: one UTC minute, starting at its first second. Each organization has one rate counter row per rate window; a periodic job deletes past windows.
- **Budget override**: a per-organization monthly token budget stored next to the counters. It replaces the configured default for that organization.
- **Delimiter nonce**: the random value generated for each LLM call and placed in its `<untrusted-<nonce>>` tags, so untrusted input cannot guess, open, or close a delimiter.
- **Repair attempt**: the single retry the gateway makes when an answer fails schema validation. The validation problems (schema locations only, never answer text) are added to the instructions; both attempts count against the budget.
- **Transient failure**: a provider rate limit, outage, or timeout. The gateway retries it at most twice with exponential backoff and jitter on the injectable clock.
- **Request snapshot**: the committed JSON body a provider adapter must send for a fixed test request, with the delimiter nonce replaced by `NONCE`. A contract test fails when the body changes.
- **Billed usage**: the tokens a provider reports for one request, including a request that then failed. The gateway caps each report and settles it against the budget, so a failure never hides spent tokens.
- **Mailbox**: a validated email address with an optional display name. Its `Debug` output is redacted, and it never appears in a log line.
- **Sender address (`EMAIL_FROM`)**: the configured `From` mailbox of every message. Callers never choose it.
- **Message-ID**: the unique `<random>@<sender domain>` header that every outgoing message carries. Tests find a message by it, and logs record it.
- **Veytor idempotency header**: `X-Talvoro-Idempotency-Key`, the header that carries a message's idempotency key. Resend also receives the key as its `Idempotency-Key` request header.
- **Header injection**: smuggling extra headers into a message through a CR or LF in a header value. Veytor rejects such values when they are constructed, before any connection.
- **Mailpit harness**: the test helper that sends through the SMTP sender to a local Mailpit (`127.0.0.1:$MAILPIT_SMTP_PORT`) and finds the message through Mailpit's search API by its unique Message-ID, waiting with a bounded deadline instead of a sleep.
- **Recording email sender**: the in-memory fake email sender. It keeps sent messages in order for assertions and is the default in unit tests.
- **Download token**: the signed part of a local-backend signed URL (`/v1/files/{token}`): the object key and the expiry, signed with HMAC-SHA256 under `STORAGE_SIGNING_KEY`. A malformed, tampered, expired, or unknown token gets the same `404`.
- **Conditional write**: an S3 `PUT` with `If-None-Match: *`. The server creates the object only if the key is free, so two racing uploads to one key can never both succeed.
- **Delete marker**: what a plain `DELETE` leaves on a versioned S3 bucket: it hides the object but keeps every version. A hard delete removes every version and every delete marker of the key.

## Tenancy and authentication

- **Organization slug**: the globally unique, lowercase name of an organization (`[a-z0-9-]`, 3 to 63 characters). Sign-in takes it with the email and password, because email is unique only within an organization.
- **Tenant transaction (`TenantTx`)**: a database transaction bound to one organization. It sets the transaction-local `talvoro.organization_id` setting that row-level security policies read.
- **System scope (`SystemTx`)**: a transaction that may cross tenants, used only by named functions in `ats-core` (credential lookups, organization bootstrap, cleanup jobs).
- **Row-level security (RLS)**: the PostgreSQL policies that hide every row of another organization, a backstop for a missing `organization_id` filter.
- **Extensions**: the set of edition-specific implementations (`SsoProvider`, `PiiMasker`, `LicenseGate`) and the edition name that a binary passes to `ats-api` at startup: the Community defaults in `ats-api`, or the Enterprise implementations in `veytor-ee`.
- **Enterprise binary (`veytor-ee`)**: the Enterprise Edition server, a binary target of `crates/ats-ee` that runs `ats-api` with the Enterprise `Extensions`. No Community crate depends on it.
- **Business unit**: a part of an organization with its own country, currency, distance unit, and optional tax ID: a subsidiary, a country office, or an RPO agency's external client.
- **External client business unit**: a business unit with `is_external_client = true`, run by an RPO agency for another company.
- **Active business unit**: the unit chosen in the business unit switcher. A UI choice; the API always takes the unit from the path.
- **Organization role**: `owner`, `admin`, or `member`, one per user.
- **Business unit role**: `recruiter`, `hiring_manager`, `interviewer`, or `client_reviewer` (Enterprise), one per membership.
- **Membership**: a member user's role in one business unit.
- **Permission**: a named right (for example `candidates.read`), organization-wide or checked in one business unit.
- **Role matrix**: the fixed mapping from roles to permissions, exposed by `GET /v1/roles`.
- **Principal**: who makes a request: a user (session) or an API key.
- **AuthContext**: the extractor that authenticates a request and answers permission checks for one organization.
- **Business unit scope**: the extractor for `/v1/business-units/{business_unit_id}/…` routes that checks the unit belongs to the caller's organization and is readable.
- **Session**: a server-side sign-in record referenced by the `__Host-talvoro_session` cookie; it ends on sign-out, deactivation, password change or reset, idle timeout, or absolute timeout.
- **API key**: an organization credential (`tlv_<key_id>_<secret>`) with one grant, used as a Bearer token. Shown once.
- **Grant**: what an API key may do: organization-wide `admin`, or one business unit role in one unit.
- **Organization lock**: the row lock on the caller's organization that team writes take so that a role or pending-invitation check and the write it guards are atomic. No email is sent while it is held.
- **Login throttling**: the per-(slug, email) and per-IP limits on failed sign-in attempts.
- **Edition**: Community (the `ats-api` binary) or Enterprise (the `veytor-ee` binary of `crates/ats-ee`), reported as `edition` in `Me` and, before sign-in, by `GET /v1/edition`. Since ATS-022, `Me.edition` reports the organization's effective edition (see Enterprise licensing).
- **Invitation**: a single-use, 7-day link that lets a person create their account with a preset role and memberships.
- **Password reset link**: a single-use, 1-hour link that sets a new password and ends every session.
- **Bootstrap command**: `ats-api bootstrap`, the operator command that creates an organization, its first business unit, and its owner; with `--if-absent` it is safe to re-run.
- **Country Pack**: the module in `country_packs/<id>/` that holds one region's rules: tax ID kinds and validation, currency default, distance unit.
- **Generic pack**: the fallback pack for countries without a dedicated pack: free-text tax ID, ISO 4217 currency, km unless the country uses miles.
- **Tax ID**: a validated, normalized national identifier for an organization (EIN, VAT number, CNPJ) or a person (SSN, CPF). Person tax IDs are PII and are redacted in `Debug`.
- **Client reviewer**: the Enterprise business unit role for an external client's staff, who see candidates with PII masked.
- **PII masking**: replacing a person's contact and identity fields for a masked viewer before the response leaves the server.
- **BYOK credentials**: an organization's stored LLM provider configuration and encrypted key, read by the `DbCredentialResolver`.
- **Member directory**: `GET /v1/business-units/{id}/members`, the people who can act in one business unit; the first response that applies PII masking.
- **Edition parity transcript**: the committed request and response record that the Community and Enterprise builds must both reproduce.
- **SSO configuration**: an organization's one OIDC identity provider: issuer, client ID, encrypted client secret, allowed email domains, and whether it is enabled. Enterprise only.
- **Identity provider (IdP)**: the organization's OIDC server that authenticates its people, for example its workforce directory.
- **Issuer**: the identity provider's URL, which must equal the `issuer` of its discovery document and the `iss` of every ID token it signs.
- **Allowed email domain**: an email domain whose people may sign in to the organization with SSO. Matched exactly, without subdomains.
- **SSO sign-in flow**: one started SSO sign-in, bound to the browser by the `__Host-talvoro_sso` cookie, single-use, valid for 10 minutes. The cookie value is its only secret; the server stores only a hash of it and derives `state`, `nonce`, and the PKCE verifier from it.
- **Redirect URI**: `<PUBLIC_ORIGIN>/v1/auth/sso/callback`, the one address the owner registers at the identity provider.
- **Local test identity provider**: the OIDC provider that the E2E suite runs on the loopback interface (`oidc-provider`); it needs no network and no account.

## Privacy and AI audit

- **Candidate**: a person being considered for a role, owned by one business unit; the data subject of every privacy operation.
- **Consent purpose**: one of `ai_scoring`, `interview_recording`, `talent_pool`, or `identity_verification`; each needs the candidate's own opt-in.
- **Consent ledger (`privacy_consents`)**: the append-only record of every consent grant, withdrawal, and expiry, with the notice the candidate saw.
- **Active consent**: a grant that is the latest ledger entry for its candidate and purpose, not expired, for a notice version still valid, on a candidate not anonymized.
- **Consent receipt**: the record a candidate can keep of one consent action, including the exact notice text.
- **Notice**: a versioned, hashed, candidate-facing text in a Country Pack: the privacy notice or a purpose notice.
- **Privacy profile**: a Country Pack's privacy rules: notices, rights deadlines, retention rule, legal hold, and talent pool validity.
- **Effective privacy profile**: the combination of the business unit's and the candidate's country's privacy profiles that governs one candidate.
- **Consent guard**: `require_active_consent`, the check every AI path passes before it uses a candidate's data.
- **Consent proof**: the value the consent guard returns, bound to its transaction, which an AI path must hold to read candidate data for AI and to store an AI result.
- **Consent ticket**: an owned copy of a consent proof's identity that authorizes one AI gateway call with candidate data, between the read and the commit.
- **AI audit log (`ai_scoring_audit_logs`)**: the append-only, hash-chained record of every AI operation on a candidate's data, without PII.
- **AI audit payload**: the erasable outcome of one AI evaluation, kept next to its AI audit log row and deleted by erasure.
- **Hash chain**: the link from each AI audit row to the previous one of its organization by hash, so a changed, removed, or inserted row is detectable.
- **Candidate data provider**: a module's registered export and erase functions for the tables where it stores candidate data.
- **Compliance audit trail (`audit_logs`)**: the append-only record of privacy-relevant actions by staff, candidates, and the system.
- **Privacy portal**: the candidate's self-service pages at `/privacy/{organization_slug}`, reached by magic link or by one-time code.
- **Magic link**: a single-use, 24-hour email link that opens a portal session for one candidate.
- **Identity key**: one of a candidate's email, phone, person tax ID, or LinkedIn profile URL; a live candidate has at least one, and each is unique per business unit among non-anonymized candidates. The email is optional.
- **Proof of control**: evidence that a person controls an identity key: the magic link for an email, the one-time code for a phone. Only a proven key opens the portal.
- **One-time code**: a single-use, 10-minute, 6-digit code sent to a candidate's phone that opens a portal session or confirms a submission.
- **Code channel**: the organization's messaging account that sends one-time codes and phone messages; without it, phone sign-in is unavailable.
- **Privacy notice outcome**: whether the notice owed on staff, API, or import creation was sent (by email or phone), deferred to a later day, possibly delivered (an unresolved phone send that staff give another way), not delivered (no address, or no code channel), or recorded as given another way.
- **Recorded request**: a data subject request that reached staff outside the portal, recorded with how it arrived and a statement that the person's identity was checked.
- **Phone session**: a portal session opened by a one-time code or a recovery code. It may read the overview without AI evaluations and the status (not the text) of privacy requests, withdraw consent, and file requests, and grant consent only on an enrolled phone that no other record of the organization holds, and only when its code was requested after the enrollment; it cannot export or erase.
- **Shared number**: a phone number that non-anonymized candidates of several business units of one organization hold. A phone session on it reads and withdraws but never grants consent, and when the share ends the remaining record grants by phone only after a new staff identity check.
- **Enrolled phone**: a candidate's phone that the candidate proved by confirming the public submission that created the candidate, or that a `privacy.manage` user checked; it lapses 12 months after its last phone sign-in, and a change of the phone clears it.
- **Identity check**: a `privacy.manage` user's statement that they checked a person's identity, or the same candidate's confirmation in an email-link session; it releases an export or erasure filed in a phone session (`awaiting_identity_check`).
- **Key change notice**: a message, with no key value, token, or code and with only the link to the unit's public privacy page, sent to a candidate's other email or phone when an email or phone is added, changed, or cleared, or when consent changes in a phone session; it is never deferred to a later day.
- **Daily code ceiling**: the most billable code messages an organization sends in a UTC day (default 200), split into a recovery reserve, a quarter for career site confirmations, a quarter for candidate messages (notices), and the public allowance; once the public allowance is spent, public code requests send nothing more until the next day, and only staff can see that.
- **Recovery code**: a one-time code that a `privacy.manage` user sends to a candidate's phone with the person's identity check recorded in the same step, from a reserve that public requests cannot spend. Its message links to the portal's recovery page with a handle; it opens a phone session for that one candidate, also when the public allowance is spent, and a newer one replaces it once the newer one may have been delivered.
- **Portal session**: a candidate's sign-in to the privacy portal, separate from staff sessions.
- **Portal session reference**: an opaque, non-secret value that identifies the portal session that supplied a page's candidate overview.
- **Privacy request**: an export, erasure, human review, or dispute request, with a due date from the effective profile.
- **Human review request**: a candidate's request that a person review an AI evaluation about them.
- **Dispute**: a candidate's statement that data held about them is wrong.
- **Anonymization (erasure)**: removing every piece of a candidate's PII while keeping the rows that counts depend on.
- **Legal hold**: the period a Country Pack requires records to be kept; erasure requested during it is scheduled for its end, which is re-checked at the first daily sweep after it and can move later.
- **Retention sweeper**: the daily job that expires consents, runs scheduled erasures, and anonymizes candidates past their retention date.
- **PII canary**: a unique marker string placed in every PII field in tests, to prove that erasure leaves no copy behind.
- **Compliance export pack**: an Enterprise export for a data protection officer or a regulation (the EU AI Act now; FCRA with the background check epic).

## Jobs and requisitions

- **Job (requisition)**: a role a business unit wants to hire for, with its content, pay, criteria, and openings. It is public only while `open`.
- **Job opening**: one approved head of a job; `open`, `filled`, or `cancelled`.
- **Headcount**: the number of a job's openings that are not cancelled.
- **Job status**: `draft`, `pending_approval`, `open`, `closed`, or `filled`.
- **Approval gate**: the rule that a job reaches the public, and can accept applications, only after a user with `jobs.approve` approved its latest submission.
- **Job approval**: one submission of a job and its decision (`approved`, `rejected`, `withdrawn`), with the headcount and pay it covered.
- **Self-approval**: an owner approving a job they submitted themselves; allowed only for owners and recorded.
- **Minor units**: an amount in the smallest unit of its currency (cents, or whole yen), per the ISO 4217 exponent. Every salary is stored this way.
- **Contract type**: a kind of engagement a Country Pack knows (for example `clt` in Brazil or `contractor` in the US).
- **Criterion**: a weighted requirement of a job; the weights of a job's criteria sum to 100.
- **Weight normalization**: turning any list of weights into integers of at least 1 that sum to exactly 100, never ranking a smaller weight above a larger one.
- **Knockout question**: a yes-or-no question about a hard requirement, with the answer that does not meet it. What a failed answer does is decided with applications.
- **Scorecard template**: the attributes interviewers rate for a job, each optionally linked to a criterion.
- **Legal guardrail**: the deterministic check of a job against its Country Pack's phrase rules and pay transparency rule.
- **Knockout rule**: a legal guardrail rule that applies only to knockout questions and flags a question that asks a candidate about a protected characteristic (for example "Are you pregnant?"), whichever answer disqualifies.
- **Compliance finding**: one result of the legal guardrail: a rule, its severity (`block` or `warn`), its legal reference, and where it matched.
- **Pay transparency rule**: a Country Pack's rule on when a job must state its pay range.
- **AI Job Architect**: the AI feature that drafts a job's description, weighted criteria, knockout questions, and scorecard template as a proposal a person reviews.
- **Public job page**: the unauthenticated page of an `open` job at `/careers/{organization_slug}/jobs/{job_id}`.

## Pipeline and scorecards

- **Pipeline**: the ordered stages of one job that its applications move through.
- **Pipeline stage**: one column of a pipeline; its category is `active`, `hired`, or `rejected`.
- **Fractional index**: a string key that orders stages, chosen between its neighbours so that a reorder writes one row.
- **Application**: one candidate in one job's pipeline, with its current stage.
- **Stage move**: changing an application's stage, recorded as a stage transition in the same transaction as its automations.
- **Stage transition**: the append-only record of one stage move: from, to, who, and when.
- **Bulk move**: one all-or-nothing stage move of up to 100 applications of one job.
- **Stage-entry automation**: an action a stage runs once for each application that enters it: an email to the candidate or a notification to team members.
- **Automation run**: one execution of one automation for one stage transition, with its status.
- **Stage scorecard template**: the attributes interviewers rate at one pipeline stage, often copied from the job's scorecard template. A stage without one collects no scorecards.
- **Panel**: the people asked to submit a scorecard for one application at one stage.
- **Scorecard**: one panelist's ratings, recommendation, and notes for one application at one stage; final once submitted.
- **Blind review**: the rule that a panelist cannot read the other scorecards of a stage until they have submitted their own, enforced by the API.
- **Held automations**: stage-entry automations deferred by the pipeline's Hold dispatch until release. Moves while held send no notifications. Fast Apply creates applications with Enqueue after proof of the contact key.
- **Keyset cursor**: a page position given by the last row's sort key (`stage_entered_at`, `id`), so a page at any depth reads only its own rows.
- **Live board event**: an IDs-only notice that a committed change touched a job's board, after which each open board refetches what it shows.
- **Volume run**: the shared scheduled and on-demand load test (`ats-load`) that runs each epic's scenarios on a seeded dataset and compares them with their p95 budgets; for the pipeline board, 120,000 applications on one job. A green run is a release criterion.

## Interviews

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

## Analytics and spam clusters

- **Dashboard**: one of the six analytics pages (Executive; Jobs & Funnel Conversion; Sourcing & Channel Attribution; Interviews & SLA; Offers; Talent Pool & Privacy Health), computed from live data for a period and a set of business units.
- **Widget**: one typed block of a dashboard (a KPI, a duration, a funnel, a breakdown, or a series), identified by a stable key.
- **Period**: the inclusive UTC date range a dashboard covers, at most 366 days.
- **Cohort**: the applications created in a period, over which funnels and source conversion are counted.
- **Hire time**: when an application first entered a `hired`-category stage.
- **Time to hire**: from an application's creation to its hire time, in days.
- **Time to fill**: from the later of an opening's creation and its job's first approval to the opening's fill, in days.
- **Furthest position**: the latest stage, in current board order, that an application ever entered; a hire is past every stage.
- **Stage passthrough rate**: the share of the applications that reached a stage that also reached the next one.
- **Offer acceptance rate**: accepted offers as a share of offers accepted, declined, or expired in the period.
- **Drill-down**: the list of applications behind a funnel bar or a drillable number.
- **Reference analytics fold** (`ReferenceNaiveAnalyticsFold`): the plain Rust computation of every metric that the differential test compares with PostgreSQL.
- **Synthetic detector**: the module that fingerprints resumes and finds near-duplicates and bursts to form suspected spam clusters; it never rejects.
- **Resume fingerprint**: the 64-bit SimHash of a resume's normalized source text.
- **Near-duplicate resume**: two resumes of different candidates whose fingerprints differ in at most 3 bits.
- **Network bucket**: a keyed, per-day digest of the network prefix a public submission came from, kept 72 hours.
- **Network burst**: at least 5 candidates applying from one network bucket within 10 minutes.
- **Application burst**: one candidate applying to at least 10 jobs of a unit within 60 minutes.
- **Suspected spam cluster**: a group of applications linked by near-duplicate resumes or bursts, waiting for a person's review.
- **Spam review**: a person's one decision on a cluster: reject the selected members as spam through the bulk move, or dismiss it as not spam.

## MCP server and webhooks

- **MCP (Model Context Protocol)**: the open protocol external AI agents use to call tools. Veytor serves it at `/mcp` over Streamable HTTP with JSON-RPC 2.0.
- **MCP key**: a personal API key with the single scope `mcp:invoke`, accepted only on `/mcp`, that acts as the user who created it with that user's current permissions. Expires within 90 days, and stops when the user recovers the account with a password change or reset.
- **Organization key**: an API key with a grant (ATS-001), as opposed to an MCP key.
- **Tool**: one operation an MCP client can call (`tools/call`), mirroring one REST operation.
- **Tool error**: a failed tool call reported as a result with `isError: true` and the operation's Problem Details, as opposed to a JSON-RPC error.
- **MCP playground**: the settings page section that runs tools through `/mcp` with the signed-in person's session.
- **Candidate dossier**: what `ats_get_candidate_dossier` returns: the candidate's record, their applications in the unit, and their shortlist dossiers, each as its REST read returns it.
- **Human gate**: a decision only a person may make: approving a job, deciding a shortlist finalist, or approving an offer.
- **Gate decision proposal**: a decision an MCP tool records for a person, which changes nothing until that person confirms it in Veytor with their own session. Expires after 1 hour.
- **Webhook endpoint**: an organization's HTTPS URL that receives signed gate events.
- **Webhook event**: one gate occurrence sent to endpoints, with IDs only.
- **Webhook delivery**: one event's sending to one endpoint, with up to 8 attempts.
- **Webhook signature**: `X-Veytor-Signature: t=<unix seconds>,v1=<hex HMAC-SHA256 of "<t>.<body>">`, keyed with the endpoint's secret.

## Messaging and screening

- **Messaging channel**: a way to exchange messages with a candidate outside Veytor: WhatsApp, SMS, or email with an answer page.
- **Channel account**: an organization's account at a messaging provider, with its sender and encrypted secrets.
- **Screening session**: one asynchronous screening of one application over one channel, from the opening message to `completed`, `opted_out`, or `expired`.
- **Screening question**: a question the hiring team wrote for a job's screening, with the criteria a good answer meets and an optional follow-up.
- **Turn**: one prompt of a screening session and the candidate's reply to it.
- **AI review choice**: the candidate's choice, in the session, that lets AI transcribe and score their answers or keeps the session to human review: the digit `1` or `2` in a WhatsApp chat, as a button of the opening or a reply to it, or the choice on the session's page (email and SMS). No other reply is a choice, an SMS reply never grants AI review, and a choice proven by a phone grants only through the grant gate of ADR 0010 (an enrolled number held by the candidate alone); otherwise the session runs with human review.
- **Follow-up**: the one extra prompt sent when an answer is too vague; at most one per question.
- **Answer score**: the share of a question's criteria an answer meets, with the quotes that show it.
- **Service window**: the 24 hours after a candidate's last WhatsApp message during which a business may send free-form messages; outside it, only an approved template.
- **Message template (HSM)**: a WhatsApp message whose text Meta approved in advance, the only kind a business may send outside the service window.
- **Suppression**: the record that an address opted out of a channel; nothing is sent to it again.
- **Resume reply**: the candidate's first message after a WhatsApp `resume` template; it reopens the service window and is never taken as an answer or a choice.
- **Recipient-unverified session**: a screening session that ran on a contact staff later corrected; the correction stores the mark, its content and AI outcomes are hidden from staff and left out of exports, and only an audited staff confirmation that the person who answered was the candidate lifts it.
- **Contact attestation**: a staff member's statement, stored with the session, that the candidate agreed to be contacted by messages on the number a WhatsApp or SMS screening uses.
- **Channel inspector**: the local stand-in for the messaging providers used by tests.

## Resume parsing and matching

- **Resume parse**: one run of extraction and profile building on one candidate document, `pending`, `awaiting_consent`, `succeeded`, or `failed`.
- **Source text**: the visible text of a resume after hidden text is removed; every citation offset points into it.
- **Hidden text**: text in a resume that a reader of the rendered page cannot see (invisible, transparent, too low in contrast with what is under it, tiny, squeezed, covered, clipped, or zero-width) and that Veytor removes before any AI reads the resume.
- **Authenticity warning**: a flag for a person that a resume contains hidden text, an instruction aimed at an AI, or a fake delimiter. It never changes a score or a stage.
- **Parsed profile (`parsed_profile_json`)**: the structured positions, skills with time windows, location, and languages extracted from a resume.
- **Skill window**: a period, in months, during which a candidate used a skill.
- **Postal geocoder**: the trait that turns a country and postal code into coordinates for distance.
- **Inbound email**: a resume sent to a jobs address and posted to Veytor by the operator's mail relay, accepted from the relay only when it reports a DMARC-aligned sender.
- **Inbound relay key**: the one API key of a business unit created with `inbound_email_relay`, the only caller whose `Authentication-Results` header Veytor reads. A message posted by anyone else has no sender authentication.
- **Eligible document**: a resume document that may be parsed, scored, and read by AI: accepted, for Fast Apply sent by a confirmed submission, and not under a previous address.
- **Resume document (of an application)**: the document an application is scored and explained from: the one a staff member selected, else the newest eligible resume that came with the application.
- **Current evaluation**: a stored score whose scoring parse, match settings version, and criteria digest all equal the application's and the job's now. Any other stored score is read as pending.
- **Scoring parse**: the latest succeeded parse of an application's resume document.
- **Document review**: a staff member's accept or reject of a document mailed in or uploaded by an API key, which waits as `pending_review` until then; for a message sent to a job, the accept also creates the application.
- **Match settings**: a job's weights of the three score components, its recency window, and its seniority level.
- **Hybrid match score**: the deterministic 0.0 to 5.0 score of an application, in steps of 0.5, computed from three subscores and the match settings, with a 0 to 100 value and a tier (`high`, `medium`, `low`).
- **Subscores**: `overall_skill_sim` (how well the skills fit the criteria), `recent_skill_sim` (the same, weighted toward recently used skills), and `seniority_fit` (experience against the job's level).
- **Recency window**: the number of months within which a skill counts fully toward `recent_skill_sim`.
- **Re-ranking preview**: a ranking computed with proposed weights from stored subscores, without storing anything.
- **Fit explanation**: the AI-written explanation of up to ten criteria of an application's fit, in two dimensions (Skill Relevance, Experience Relevance), each with a polarity and an optional citation. It never changes the score.
- **Citation**: a quote with its place in the source (page and offsets, or a transcript timestamp) that backs one criterion of an explanation.
- **Anti-hallucination verifier**: `verify_quote_exists_in_source`, which accepts a citation only when its quote is found verbatim in the source and downgrades it otherwise.
- **Downgraded citation**: a citation the verifier could not find; its quote is dropped and the criterion is shown as "Not found in the resume".
- **Input hash**: the digest of everything an explanation depends on (job content, calibration, resume); a change makes the cached explanation stale.
- **Candidate visibility**: the per-job setting that lets candidates see the criteria of their evaluation in the privacy portal.

## Assessments

- **Assessment template**: a business unit's reusable assessment: a questionnaire, a timed technical test, or the DISC instrument.
- **Knockout questionnaire**: an assessment whose knockout questions flag an answer that disqualifies under the job's rules; the flag never rejects.
- **Assessment submission**: one assessment sent to one application: the invitation, the candidate's answers, and the result.
- **Server-side deadline**: the end of a timed assessment, fixed by the server at the start (`started_at + time_limit_minutes`) and enforced with a 30-second network tolerance, whatever the candidate's clock says.
- **Passing score**: the percentage of points, set when sending, at or above which a submission without a knockout flag moves its application forward automatically.
- **Automatic progression**: the stage move an assessment makes when its passing score is reached; forward only, never to `hired` or `rejected`.
- **DISC profile**: four shares, Dominance, Influence, Steadiness, and Conscientiousness, that sum to exactly 100.00, computed by a fixed formula from a forced-choice questionnaire; it informs and never decides.
- **Ideal DISC profile**: the DISC profile a hiring team sets for a job, against which each candidate's profile is compared by Euclidean distance.
- **Assessment runner**: the public page where a candidate takes an assessment from the link emailed to them or shared by a staff user.
- **Voided submission**: a finalized assessment submission whose result staff withdrew, for example after the candidate's email was corrected; its answers and result are withheld from every read until erasure clears them, the application stays where it is, and the template can be sent again.

## Career site and applications

- **Career site**: a business unit's public site at `/careers/{organization_slug}/{career_site_slug}`, built from a block document.
- **Career site revision**: one immutable version of a career site's block document, `draft`, `published`, or `archived`; publishing an earlier one is a rollback.
- **Block document**: the typed JSON of a career site: theme tokens and an ordered list of blocks. It holds no HTML, script, or link.
- **Block**: one section of a career site, of one of eight types (`hero`, `stats_strip`, `culture_values`, `benefits_grid`, `team_testimonials`, `open_roles_board`, `faq_accordion`, `cta_banner`).
- **Theme tokens**: a career site's `theme_mode`, `brand_primary_color`, `font_pair`, and `logo_url`.
- **Contrast resolver**: the function that adjusts a brand color until it meets WCAG AA (4.5:1) against the site's surface.
- **Open roles board**: the block that lists the unit's open jobs, with country and department filters.
- **Fast Apply**: the public application form: name, contact, resume, knockout answers, and the consent bar, with no account.
- **Consent bar**: the part of the form that shows the controller's privacy notice and offers each consent purpose, unticked.
- **Contact key**: the one key a public submission must prove: the email when given, else the phone.
- **Identity resolution**: at a submission's confirmation, attaching it to the unit's candidate that holds the proven contact key, or creating a candidate that holds only that key, without overwriting stored fields.
- **Identity mismatch**: the fields a confirmed submission sent that differ from the attached candidate's stored values, shown to staff field by field.
- **Duplicate hint**: another candidate of the unit that holds a submission's tax ID, profile URL, or second contact key, found on read and shown per key to staff who see that key unmasked; never merged or changed automatically.
- **Application submission**: one public submission of the application form: its contact key, resume, answers, other keys, and pending consent choices. It holds no candidate until it is confirmed.
- **Confirming a submission**: proving its contact key, by an explicit confirm in a session opened by the emailed link or by the one-time code; it attaches the submission to the unit's holder of the key or creates a candidate, creates or extends the application, and records the consent choices.
- **Confirmation session**: the 30-minute session that a confirmation link opens, bound to one unit and one email, in which the person confirms the submissions made under that email.
- **Submission reference**: the short random code a public application shows on its confirmation page and repeats in its confirmation email, so the person can recognize their own submission, never a lookup key or credential. Only the Phase 2 privacy-case binding may use it, and only after independent verification. The staff erasure route does not accept a phone number or a reference: phone submissions go to manual privacy fulfilment.
- **Dropped submission**: a public submission that stores nothing because it went over an intake limit, or that is deleted because its confirmation would give an application a sixth submission; staff see only a count per job.
- **Expired submission**: an unconfirmed submission older than 48 hours; it can no longer be confirmed and is deleted within a day.
- **Candidate document**: a stored file about a candidate, such as a resume, kept per confirmed submission.
- **Knockout flag**: the mark on an application with a disqualifying knockout answer in one of its submissions; it never moves or rejects the application.
- **Partial export**: an export that leaves out submissions confirmed under a previous address (an email or phone the candidate no longer holds), and the AI-derived data of documents that came under such an address by Fast Apply or inbound email (parsed profile, evaluation, explanation, AI audit entries, and human review requests on those entries), and says how many and why, with none of their content.
- **Form revision**: a keyed digest of a job's knockout questions, wording and polarity included, that a submission must match so no answer is recorded against a question that changed.
- **Application source**: how an application arrived: `staff`, `career_site`, `job_board`, `referral`, or `email`.
- **Job feed**: the XML list of an organization's open jobs that job boards read.
- **`JobPosting` JSON-LD**: the structured data on a public job page that search engines read.
- **Referral link**: an employee's personal link to an open job that attributes applications to them.

## Scheduling

- **Availability solver**: the pure function that computes the free slots of interviewers from their working hours, busy times, bookings, buffers, and caps.
- **Buffer**: the minimum free time, in minutes, kept between an interview and any other busy time of the interviewer. Default 15.
- **Calendar connection**: a user's link to their Google Calendar or Microsoft 365 calendar, through which Veytor reads free/busy time and writes interview events; its refresh token is stored encrypted.
- **Daily cap**: the maximum number of Veytor interviews an interviewer takes on one day of their own time zone. Default 3.
- **Delivery rule (scheduling)**: the order in which a scheduling message reaches a candidate: email, else WhatsApp, else SMS, else no channel, with the outcome shown to staff. An invitation by WhatsApp or SMS requires an enrolled phone.
- **Double-booking**: two interviews of one interviewer that overlap or leave less than the buffer between them; Veytor never creates one within an organization.
- **Eligible interviewer**: an active pool member with interview feedback permission, an active calendar connection, and saved scheduling preferences.
- **Interviewer lock**: the per-interviewer transaction lock that a booking, and every change of that interviewer's scheduling preferences or calendar connection, takes, so a booking re-checks eligibility on settled data.
- **Interviewer pool**: a business unit's ordered list of interviewers among whom Veytor chooses one for each booking, by round robin or least busy.
- **Least busy**: allocation that picks the free pool member with the fewest interviews around the slot's date.
- **Read cutoff**: the moment a booked scheduling link stops working, 24 hours after its interview ends.
- **Round robin**: allocation that rotates through a pool's members in order.
- **Scheduled event**: one booked interview at one time with one interviewer.
- **Scheduling link**: the link a candidate receives, by email, by message, or from a staff user, to book, reschedule, or cancel one interview.
- **Scheduling preferences**: a user's time zone, weekly working hours, buffer, and daily cap.
- **Shared scheduling link**: a scheduling link that a staff user obtained once from Veytor to give to the candidate by any means; sharing ends every earlier link of that scheduling link.

## Job calibration

- **Job calibration**: anchoring a job's match score to 1 to 3 anonymized reference profiles, through criteria one person submits and a second person approves.
- **Reference profile**: a resume of a current high performer (`internal`) or a profile written for the job (`model`), attached to a job to calibrate it. It is never a candidate.
- **Anonymization pipeline**: the deterministic rules that remove a reference profile's personal data before it is stored, embedded, or read by an AI.
- **Applicant resume bar**: the upload check that refuses a reference profile whose bytes are an exact copy of a resume the organization stores for a candidate; a deterrent, backed by the uploader's attestation.
- **Redaction term**: a word the uploader gives to be removed from a reference profile, such as the person's name. Required for every profile except a model profile attested to describe no real person. It is never stored.
- **Anonymized text**: a reference profile's text after the anonymization pipeline and any manual redactions; the only form of a reference profile Veytor keeps or sends to a provider.
- **Placeholder**: the marker (`[name]`, `[contact]`, `[education]`, and so on) that replaces a removed span in anonymized text.
- **Reference embeddings**: the embeddings of the skills and domains extracted from a reference profile.
- **Inferred criterion**: a skill or domain criterion proposed from the reference profiles, with its support.
- **Support**: the number of reference profiles that show an inferred criterion.
- **Calibration criterion**: an inferred criterion that was submitted with its weight and approved by a second person.
- **Calibration submission**: the selection, weights, and share a user submits for approval; a different user with `jobs.approve` approves or rejects exactly that submission.
- **Calibration share**: the part of the target weight that calibration criteria carry against the job's own criteria.
- **Effective share**: the part of the target weight the calibration criteria really carry after weight normalization; it can be lower than the calibration share when the job has many criteria of its own.
- **Target criteria**: the criteria the match score uses: the job's own and its approved calibration criteria. With their embeddings they form the job's **target vector**.
- **Calibration version**: a counter on the job that changes on every approval or removal of a calibration; it invalidates the job's explanations.
- **Ranking diff**: the job's ranking just before an approval compared with the ranking after the re-score.
- **Re-score run**: the re-scoring of a job's applications under one pair of calibration and settings versions, with a state staff can read: `running`, `complete`, or `incomplete` (an application has no current score after three recovery attempts for its current evidence, or three recovery passes never settled).
- **Privacy correction**: a preview and one-time confirmation that remove an affected approved calibration, scrub the affected calibration artifacts, and delete the reference profiles selected by text, provenance, or refusal by the stored-profile reader. Candidate exports carry no calibration-derived prose. Stored audit outcomes remain subject to candidate erasure.

## Talent pool search and rediscovery

- **Talent pool**: the candidates of a business unit whose `talent_pool` and `ai_scoring` consents are both active; the only candidates search and rediscovery can return.
- **Talent profile**: the searchable, derived record of a candidate in the talent pool: a full-text document, skill keys, experience, location, and a profile embedding, rebuilt from the latest parse.
- **Hybrid search**: one ranking of the talent pool that fuses a semantic (vector) ranking and a full-text ranking with Reciprocal Rank Fusion, under deterministic filters.
- **Reciprocal Rank Fusion (RRF)**: the fusion of several rankings by the sum of `1 / (k + rank)` over the rankings that contain a candidate, with `k = 60`.
- **Natural-language search**: a recruiter's question translated by AI into a structured filter and a semantic text.
- **Structured search filter**: the skills, experience, location and radius, pay ceiling, and contract types a search applies; shown as removable chips.
- **Semantic text**: the part of a query compared by meaning, through its embedding.
- **Skill key**: a normalized run of one to four words of a skill name, matched exactly by a skill filter.
- **Job preferences**: the pay and contract types staff recorded that a candidate wants; they filter only on a known mismatch.
- **Match justification**: the reasons, computed by Veytor, that a candidate appears in a search or a rediscovery: branch ranks, matched skills, experience, distance, and preferences.
- **Talent rediscovery**: the automatic search for consenting past candidates that runs when a job opens.
- **Rediscovery suggestion**: a candidate placed in a job's Sourced / Rediscovered column by talent rediscovery, until a person adds or dismisses it. It is not an application.
- **Sourced / Rediscovered column**: the column before the first stage of a job's board that lists its rediscovery suggestions.

## Offers and onboarding

- **Offer**: a proposal of employment or engagement to the candidate of one application, with pay, a start date, a contract type, and a letter; `draft`, `pending_approver`, `approved`, `sent_to_candidate`, `accepted`, `declined`, or `withdrawn`.
- **Live offer**: an offer that is not `declined` or `withdrawn`; an application has at most one.
- **Offer revision**: one submitted version of an offer; approvals belong to a revision, and any change after a submission makes a new one.
- **Offer approver**: a user named on an offer who holds `offers.approve` and must approve its current revision before it can be sent.
- **Dispatch lock**: the rule that an offer reaches the candidate only from `approved`, after every approver of its current revision has approved it, enforced in code and by database constraints.
- **Offer letter**: the plain-text letter of an offer, rendered from placeholders and frozen at submission; the candidate signs its hash.
- **Offer snapshot**: the rendered offer letter and every displayed term of an offer (pay and its period, bonus, variable pay, start date, contract type, additional terms), frozen at submission; its canonical digest is what approvers approve and the candidate signs.
- **Pay finding**: a non-blocking note on an offer's pay against the job's salary range, shown to approvers.
- **Offer link**: the private link that lets a candidate read and answer one offer; derived from a key, never stored.
- **Phone-bound offer** (after v1; the server refuses it until then): an offer dispatched to the enrolled, solely held phone of a candidate without an email: a staff user hands over the entry credential and the candidate proves the number with a fresh code before any read or answer.
- **Entry credential** (after v1): the offer link a staff user hands to the candidate of a phone-bound offer; alone it opens the code prompt and no offer content.
- **Offer proof grant** (after v1): the derived, never stored credential a redeemed offer code mints for one offer version and contact binding; the entry credential reads and answers only with it.
- **Contact binding**: what an offer or onboarding link and the records made through it are bound to: the digest of the candidate's email, or, for a candidate without an email, a keyed digest of their other identity keys; a change of it ends the links.
- **Active provenance set**: the provenances a checklist's current link holder sees (the contact binding for an emailed link, the share grant and the grants it carries for a shared one); only records in it count for applicability, staff review, and completion.
- **Scheduled deletion intent**: an `object_deletions` row with a due time and a reason, with or without an erasure request, which the deletion worker consumes once due.
- **Share grant**: the record of one staff share of an offer or onboarding link, naming the user and the contact binding; records made through the shared link carry its ID, so two shares never see each other's records unless staff carry one forward.
- **E-signature evidence**: what Veytor records when a candidate accepts: the typed name, the agreement to sign electronically, the offer snapshot digest, the version, locale, and hash of the disclosure, the time, the address, and the user agent.
- **Atomic accept**: the one transaction that accepts an offer, fills its opening, moves the application to `hired`, and launches onboarding.
- **Onboarding checklist**: the documents and questions a new hire completes for the job's Country Pack and contract type (Enterprise).
- **Onboarding item**: one document of a checklist, with its status from `missing` to `accepted`.
- **Onboarding room**: the new hire's private page to answer the checklist's questions, declare a tax ID, and upload documents.
- **Legal minimum**: the items a Country Pack's vectors say the law requires for a contract type, against which the checklist completeness test checks the checklist.
- **Declared tax ID**: the person tax ID a new hire gives in the onboarding room, stored only as a keyed digest and compared with the tax IDs found on documents.
- **Document check**: the automatic reading of an upload for readability, document type, and the declared tax ID; it alerts, never rejects.
- **OCR engine**: the pluggable reader that turns a document image into text for the document check: a deterministic fixture engine in tests and a local engine in production.
- **Document marker**: a word or phrase that identifies a document type when it appears on the document.

## Outbound sourcing

- **Sourced list**: a job's list of prospects: people the team intends to contact about the job who have not applied. It is the epic's "Sourced stage", and it is not a pipeline stage.
- **Prospect**: one candidate on one job's Sourced list, `sourced`, `added` to the pipeline, or `dismissed`.
- **Sourcing profile**: the facts a sourcer captured about a candidate (headline, current title and company, skills, profile URL, time zone, source), used to personalize messages.
- **Profile import**: capturing a passive candidate into a job's Sourced list in one request, matched inside the unit by any candidate key the request carries (email, phone, tax ID, or LinkedIn URL).
- **Outreach sequence**: up to five timed steps of email, WhatsApp, or SMS messages written for one job.
- **Enrollment**: one run of one sequence for one prospect, `active` until it is `replied`, `bounced`, `unsubscribed`, or `completed`.
- **Fact placeholder**: a named slot in a step's text, such as `{current_company}`, filled only from a stored fact, with an optional fallback text.
- **Business window**: 09:00 to 17:00 on a business day (no weekend, no public holiday) in the recipient's time zone and country; no step is sent outside it.
- **Business calendar**: a Country Pack's weekend days and public holiday rules for a country.
- **Daily cap**: the most messages one sender may send in any 24 hours; 40 by default.
- **Sender**: the user in whose name an email step goes, or the channel account a WhatsApp or SMS step uses.
- **Dispatch**: the claim of one outbound message for sending; the decision that commits before the provider call.
- **CandidateReplied**: the event that ends an enrollment as `replied` because the person replied on any channel or applied on the career site; it cancels every pending step.
- **Cross-channel stop**: the rule that a reply on any channel, or an application, stops every channel of the sequence at once.
- **One-click opt-out**: the link and the `List-Unsubscribe-Post` header that stop all outreach of the organization to the person in one action.
- **Outreach opt-out**: the record, kept after erasure, that an address asked the organization to stop recruiting outreach. On a live candidate the stop is also kept on the candidate itself, so a later change of their email or phone never lifts it; erasure deletes that part.
- **Hard bounce**: a permanent rejection of an email by the recipient's server, at send or in a delivery status notification; it ends the enrollment as `bounced`.
- **Notice gate**: the one check that says whether a person has had the privacy notice before a WhatsApp step or a candidate-facing stage email goes to them: given, pending, or not given.

## Enterprise licensing

- **License key**: the signed, offline-verifiable `vtylic1.<payload>.<signature>` string an operator sets in `VEYTOR_LICENSE_KEY` (several keys are comma-separated). It needs no network call.
- **License**: the verified payload of a license key: `license_id`, `licensee`, `org_id`, `tier`, `max_seats`, `enabled_modules`, `issued_at`, `expires_at`. It applies to its `org_id` only.
- **Rejected key**: a configured license key that fails verification (`malformed`, `bad_signature`, or `invalid_payload`). It changes nothing and is reported by position only.
- **License state**: an organization's `community_build`, `absent`, `valid`, or `expired`, computed on every request from the injectable clock.
- **Effective edition**: `enterprise` for an organization whose license state is `valid`, `community` otherwise. A `community` organization behaves exactly as on the Community binary.
- **Enterprise module**: one of `sso_saml`, `white_label_rpo`, `outcome_ledger`, `enterprise_country_packs`, `advanced_compliance_exports`; a license's `enabled_modules` unlock them. Every Enterprise feature belongs to one module or to the base, which needs only a valid license.
- **Inert membership**: a `client_reviewer` membership kept in the database while `white_label_rpo` is not allowed. It gives no role and no access, and becomes active again with a valid license.
- **Trusted keys**: the Ed25519 public keys a build accepts license signatures from: the production list in `veytor-ee`, the committed test key in `veytor-ee-test`. Never configurable at run time.
- **Test license**: a license signed with the committed test key; only `veytor-ee-test` accepts it, and the License Status page marks it.

## Migration importer

- **Import batch**: one uploaded CSV or JSON file and everything done with it, from inspection through mapping, preview, and commit.
- **Inspection**: the reading of an uploaded file that detects its format, encoding, delimiter, columns, and row count, and suggests a mapping.
- **Column mapping**: the choice of the Talvoro field each column of a file fills.
- **Value mapping**: the choice of the job, or the stage of a job, that each distinct value of the job or stage column stands for.
- **Header synonym**: a column header that a Country Pack recognizes as a Talvoro field, used to suggest a column mapping.
- **Import planner**: the pure function that decides, for each row and against the unit's existing records, whether the row creates, merges, skips, or is refused.
- **Dry-run preview**: the planner's result for every row of a batch, with counts and line-level errors, computed before anything is written.
- **Merge (import)**: an application or missing identity key added to one candidate when the import row shares a non-phone identity key with that candidate, contradicts none of their keys, and independently verified evidence binds the exact source record to that candidate as its subject. Historical attribution must establish who the record described at collection. Current-intake attribution applies even when the merge adds only an application and reserves no contact.
- **Contact binding (import)**: current, independently verified evidence that an email address or phone number belongs to the subject of the exact source record. Historical and current intake need this evidence for each email address or phone number reserved for a creation or missing-key addition. For current intake it is separate from verification of the intake event. Eligibility to use a historical contact ends at the key’s effective historical deadline, including for proofs and sessions issued earlier.
- **Tax ID and profile attribution (import)**: independently verified evidence that a normalized person tax ID or LinkedIn profile URL reserved by a creation or missing-key addition belongs to the subject of the exact source record. The approved preview binds the verification revision for each key.
- **Unconfirmed phone match (import)**: a row whose only shared identity key with a candidate is their phone number. The import reports a line-level error and leaves both candidate keys and applications untouched.
- **Key mismatch (import)**: a row whose keys point to one candidate but disagree with one of that candidate's stored keys; it is refused, never merged.
- **Commit (import)**: the background run that writes a previewed batch, row by row, through the same core functions as the REST API, deciding each row again.
- **Changed since preview**: a processed row whose outcome differs from its preview, including a row withheld because its subject or write effects changed.
- **Unchanged replay (import)**: re-importing the same bytes in the same business unit with the same effective parsing and mapping. While its original evidence remains eligible, it skips previously applied rows and preserves specified identity refusals.
- **Import purge**: clearing stored source and row data and queuing permanent file deletion after access has been revoked. Non-PII history remains.
- **Staging reservation (import)**: durable organization and deployment capacity charged by object count and bytes before an upload accepts file bytes. Admission reserves peak simultaneous staging and destination capacity when promotion makes a physical copy. In-place promotion transfers the existing charge to retained source ownership. Copy-based promotion uses the pre-reserved destination capacity and keeps the staging charge until permanent absence. The charge follows ownership through revocation and deletion work and is released once permanent absence is confirmed. Workflow slots can be reclaimed independently.

- **Source reconciliation (import)**: the source custodian verifies that an exact, minimized export reflects completed erasures before an authorized user approves it for upload. An approval binds the file and source snapshot, verified effective parser configuration and covered record inventory to the unit and its current erasure checkpoint. The importer checks the staged source before it retains an approved version. A different effective interpretation needs renewed approval.
- **Mixed-age record (import)**: a source record with both independently verified current intake fields and historical-only fields. Current-intake writes use only the verified current fields. Retained historical-only data in import artifacts keeps its historical deadline.
- **Verified new collection (import)**: independently checked evidence that data was collected for the subject after erasure. It binds the exact parsed source record, its permitted fields, and the approved purpose and any destination. Withdrawing the verification revokes approvals derived from it.
- **Replay evidence (import)**: eligible, retained evidence of applied effects tied to a verified source record in the same unit and generation. It suppresses duplicate effects across mapping edits and verified parser interpretations of the same source snapshot. A regenerated export requires independently verified record lineage and prior-write coverage to reconcile its effects with an earlier import. Unchanged parsing and mapping also preserve specified refusals from completed, unstopped batches. Applied outcomes from user-stopped batches stay eligible through the original expiry or revocation. Once source access ends, a replacement requires independently verified reconciliation of any prior effects that may have been applied. Unprocessed rows supply no replay evidence.

## Application integrity

- **Integrity signal**: a deterministic fact about a candidate or an application that may point to fraud, stored with its evidence for a person to review; never a score and never a decision.
- **Signal collector**: a pure, versioned function that computes one family of integrity signals from its inputs and committed reference lists.
- **Signal fingerprint**: the hash of a signal's kind, subject, canonical evidence, and collector version; required and unique per candidate among current signals. PDF template reuse hashes subject-side evidence only. Purging the evidence used by the fingerprint clears it.
- **Superseded signal**: a signal whose evidence no longer holds, kept and still awaiting review when it was never reviewed.
- **Integrity review**: a person's final "Mark reviewed" or "Dismiss with note" on one signal, kept in an append-only record.
- **Interview statement**: a fact about a past position or a skill that a candidate stated in an interview, as a person recorded it.
- **Profile consistency check**: the comparison of interview statements with the application's parsed resume, field by field, logging each exact mismatch.
- **Network country**: the country inferred from the network used for a Fast Apply submission.
- **Identity verifier**: the pluggable adapter of a regional identity verification provider, chosen per Country Pack and used only when the candidate opts in.
- **Mailbox revision**: the per-candidate version of the normalized email address. Changing, clearing, or restoring the address advances the revision and invalidates unfinished identity verifications bound to the previous revision.
- **Zero auto-rejection**: the guarantee, proven by a source test and a property test, that no integrity signal, review, or verification ever changes an application's stage.
