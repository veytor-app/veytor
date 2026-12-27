# Shared Core Infrastructure

- **Status:** Approved for implementation. The scope decisions are recorded in [Decisions](#8-decisions).
- **Edition:** Community Edition (`AGPL-3.0-only`). Crates: `ats-core`, `ats-api`, `ats-workers`. Nothing here imports from `ats-ee`, and everything builds and passes tests in both editions.
- **Epic:** ATS-000.

## 1. Why

Every later feature needs the same five things: a database, a way to report errors, file storage, an LLM, and email. If each feature builds its own, Veytor ends up with several half-tested adapters that disagree on errors, limits, and privacy rules. This epic builds each of them once, behind a small trait with a clear contract, and ships a fake or local implementation of every trait so that tests never need a real cloud account or a real LLM key.

## 2. Scope

1. **Database and API base.** A PostgreSQL 17 connection pool (SQLx), the `pgvector` extension, an embedded migration runner, the Underway job queue on the same database, the `/healthz` and `/readyz` endpoints, and one error layer that turns every API error into RFC 7807 Problem Details (`crates/ats-api/src/error.rs`).
2. **OpenAPI document.** An OpenAPI 3.1 document generated from the code (`utoipa`), served by the API, committed to the repo, and checked for drift in tests.
3. **Object storage.** One `ObjectStore` trait with an S3 implementation (AWS S3, Cloudflare R2, MinIO, SeaweedFS, any S3-compatible store) and a local-filesystem implementation. Magic-byte validation for PDF, DOCX, PNG, JPEG, and OGG. Signed download URLs. Hard, physical delete for privacy erasure.
4. **LLM gateway.** One BYOK (bring-your-own-key) gateway in `crates/ats-core/src/ai/gateway.rs` with adapters for OpenAI-compatible APIs, Anthropic, Gemini, and Ollama. Structured output validated against a JSON Schema. Per-organization budget and rate guardrails. Delimiting and sanitization of untrusted input. A deterministic fake provider. An embeddings interface on the same gateway (interface and adapters only; vector storage is out of scope).
5. **Transactional email.** One `EmailSender` trait with SMTP and Resend implementations, an in-memory recording fake, and a Mailpit test harness.
6. **Frontend API types.** TypeScript types and a typed client generated from the committed OpenAPI document, inside the frontend scaffold.

## 3. Out of scope

- Tenants, users, authentication, and authorization (ATS-001). Here an organization is only an opaque `organization_id` UUID supplied by the caller. ATS-001 adds the foreign keys and the tenant checks.
- Storing BYOK credentials per organization, and the settings UI for them (ATS-001). This epic resolves provider credentials through a `CredentialResolver` trait and ships a resolver that reads one configuration from the environment.
- Upload endpoints, file browsers, resume parsing, and any domain table that references a stored object. Domain epics add these and call the `ObjectStore`.
- Direct browser uploads through signed upload (`PUT`) URLs. Every upload goes through the API, so magic-byte validation always runs on the server.
- Bulk erasure by prefix or by organization, and retention schedules. These belong to the Country Compliance Packs and the data-retention epic, which call the per-object hard delete defined here.
- Email templates, localization of email content, bounce and complaint webhooks, and marketing email.
- AI scoring, matching, search, and consent checks. The gateway is plumbing: the features that score candidates own the consent check and the audit trail (`REVIEW.md`). The gateway records usage for every call, but it never decides anything about a candidate.
- Prices and currency budgets. Budgets here count tokens, not money.
- Storing embeddings: the `pgvector` column layout, the vector dimension, and the index type. A separate ADR decides them in the search and matching epics. This epic only enables the `vector` extension and returns vectors with their model and dimension.
- Anything that needs a real LLM key or a Resend account. Neither exists in CI or on developer machines, and none is added.

## 4. Conventions that apply to every slice

- **Configuration** comes from environment variables, parsed once at startup into typed settings. A missing or invalid variable stops the process with a non-zero exit code and a message that names the variable but never prints its value.
- **Secrets** (database password, S3 keys, LLM keys, SMTP password, Resend key) are held in a secret type that redacts itself in `Debug` and `Display`. No log line, error message, or Problem Details body contains a secret (REL-08).
- **PII** (email addresses, names, file contents, prompt text, LLM output) never appears in logs, metrics labels, or error messages (REL-08). Logs may contain IDs, object keys, sizes, counts, durations, and status codes.
- **Tests** read the same variables locally and in CI: `DATABASE_URL`, `TEST_DATABASE_URL`, `MAILPIT_SMTP_PORT`, `MAILPIT_HTTP_PORT`, `S3_ENDPOINT`, `S3_REGION`, `S3_BUCKET`, `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`. Tests use exactly the bucket in `S3_BUCKET` and isolate themselves with object-key prefixes. No test uses `sleep`, a fixed timer, `#[ignore]`, or a skip. Time-dependent behavior uses an injectable clock.
- **Time** is UTC everywhere.
- **TLS** uses `rustls` with the operating system's root certificates: SQLx with the `tls-rustls-ring-native-roots` feature, and `reqwest` with `rustls-tls-native-roots`. No slice links OpenSSL or bundles its own root store, and no slice changes `deny.toml`.

## 5. Contracts

### 5.1 Database, migrations, and the job queue

**Pool.** `ats_core::db::connect(settings) -> Result<PgPool, DbError>`. Settings: `DATABASE_URL`, maximum connections (default 10), acquire timeout (default 5 s). Connecting does not run migrations.

**Migrations.** SQL files in `migrations/`, embedded in the binary.

- `ats_core::db::migrate(&PgPool) -> Result<MigrationReport, DbError>` applies pending migrations, then the Underway queue migrations, in that order. It is safe to run from several processes at once: the second runner waits for the first and then finds nothing to do.
- The first migration enables the `vector` extension (`CREATE EXTENSION IF NOT EXISTS vector`).
- The API runs migrations at startup unless `VEYTOR_MIGRATE_ON_START=false`. `ats-api migrate` runs them and exits, for deployments that migrate in a separate step.
- Errors: `DbError::Unavailable` (cannot connect within the timeout), `DbError::Migration { version }` (a migration failed; the transaction is rolled back and the version is reported), `DbError::Diverged { version }` (the database has an applied migration whose checksum does not match the embedded one), `DbError::NewerDatabase { version }` (the database has an applied migration that the build does not embed, so a newer version has updated it). The API looks for such a migration, and names the oldest one, before it runs migrations or writes anything, also with `VEYTOR_MIGRATE_ON_START=false`. No setting overrides the refusal. It applies when a process starts; a running process is not touched.

**SQLx compile-time checks.** Checks run offline, as decided in ADR 0002 (`docs/adr/0002-*.md`):

- The query metadata in `.sqlx/` is committed, and `.cargo/config.toml` sets `SQLX_OFFLINE=true`, so a normal build needs no database.
- CI runs `cargo sqlx prepare --workspace --check` against a migrated database and fails when `.sqlx/` is out of date.
- No `query!`, `query_as!`, or `query_scalar!` macro lands before ADR 0002 is merged, unless the ADR is part of the same pull request. Until then, code uses the non-macro `sqlx::query` functions.

**Job queue.** `ats-workers` starts an Underway worker on the same pool. This epic ships no domain job, only a `system.noop` job used to prove the queue works end to end. Workers stop cleanly on shutdown and never poll in a loop (REL-03).

### 5.2 Health endpoints

| Endpoint | Purpose | Success | Failure |
| :--- | :--- | :--- | :--- |
| `GET /healthz` | Liveness. The process is up and serving HTTP. Checks no dependency. | `200`, `{"status":"ok"}` | None. If the process cannot answer, the probe times out. |
| `GET /readyz` | Readiness. The process can serve real traffic. | `200`, `{"status":"ready","checks":[{"name":"database","status":"pass"}, ...]}` | `503`, Problem Details with type `urn:talvoro:problem:not-ready` and a `checks` extension listing each check's name and `pass` or `fail`. |

- Readiness checks: `database` (`SELECT 1` within 2 s), `migrations` (the latest applied version equals the latest embedded version), and `storage` (added by the storage slice: the bucket or directory is reachable). Each check has its own timeout, and the checks run concurrently, so `/readyz` answers within 3 s even when every dependency hangs.
- A failed check reports only its name and `fail`. It never reports the underlying error text, host names, or credentials.
- LLM providers and email providers are not readiness checks. They are external and per organization, and their outage must not take the API out of rotation.
- Neither endpoint needs authentication, and both are excluded from request logging at `info` level.

### 5.3 Problem Details error layer

Every error response from the API is `application/problem+json` and follows RFC 7807 (compatible with RFC 9457).

| Member | Rule |
| :--- | :--- |
| `type` | A stable URI: `urn:talvoro:problem:<slug>`, for example `urn:talvoro:problem:validation-failed`. Clients branch on `type`, never on `title` or `detail`. |
| `title` | A short, fixed `en-US` summary of the type. |
| `status` | The HTTP status code, equal to the response status. |
| `detail` | An `en-US` explanation that is safe to show to an end user. For `5xx` it is always a fixed generic sentence. |
| `instance` | The request path. |
| `trace_id` | Extension. The request ID, also returned in the `x-request-id` response header. The API accepts an incoming `x-request-id` (at most 128 visible ASCII characters) or generates a UUID. |
| `errors` | Extension, only for `validation-failed`: an array of `{ "pointer": "<JSON Pointer>", "message": "<en-US>" }`. |

- Code inside the API returns `Result<T, ApiError>`. `ApiError` is the only type that becomes an HTTP error response, and each variant maps to exactly one `type`, `title`, and `status`.
- Errors from the adapters in this spec map as follows: database unavailable → `503 service-unavailable`; object not found → `404 not-found`; unsupported or mismatched file content → `415 unsupported-media-type`; file too large → `413 payload-too-large`; LLM prompt over the input limit (`InputTooLarge`) → `413 payload-too-large`; LLM rate limit → `429 rate-limited` with a `Retry-After` header; LLM budget exhausted → `429 budget-exhausted` with a `Retry-After` header set to the start of the next budget period; any other adapter failure → `502 upstream-failed` or `500 internal-error`.
- Framework errors are converted too: unknown route → `404 not-found`; wrong method → `405 method-not-allowed`; malformed JSON → `400 malformed-request`; JSON that fails validation → `422 validation-failed`; a body over the limit → `413 payload-too-large`; a panic in a handler → `500 internal-error`. No error leaves the API as plain text or as an empty body.
- For every `5xx`, the cause is logged once at `error` level with the `trace_id`, without PII or secrets, and the response `detail` does not include the cause.
- The `ProblemDetails` schema is part of the OpenAPI document, and every documented operation lists its possible error responses with that schema (REL-04).

### 5.4 OpenAPI document

- The API describes its routes with `utoipa` and builds its router so that adding a route and documenting it is the same step (for example `utoipa-axum`). A route cannot be served without appearing in the document.
- `GET /openapi.json` serves the document at runtime.
- `ats-api openapi` prints the document to standard output. The output is deterministic: the same code always produces the same bytes (stable key order, no timestamps, no host names). The command needs no database, no `DATABASE_URL`, and no network.
- The Community Edition document is committed at `openapi/openapi.json`. A test in `ats-api` regenerates it and fails with a clear message (`run "cargo run -p ats-api -- openapi > openapi/openapi.json"`) when the committed file differs. The test runs in the Community Edition build. When Enterprise routes exist, they get their own committed document; that decision is out of scope here.
- The TypeScript types are generated from the committed file, not from a running server.

### 5.5 Object storage

**Types.**

- `ObjectKey`: a validated key. 1 to 512 bytes; characters `a-z A-Z 0-9 / - _ .`; no leading or trailing `/`; no empty segment; no `.` or `..` segment. Keys are built through `ObjectKey::for_organization(organization_id, namespace, id)`, which produces `orgs/<organization_id>/<namespace>/<id>`, so every object belongs to one organization by construction. Callers never send a raw user-supplied file name as a key.
- `ContentKind`: `Pdf`, `Docx`, `Png`, `Jpeg`, `Ogg`. Each has one canonical media type.
- `StoredObject { key, content_kind, size_bytes, sha256 }`.

**Trait `ObjectStore`** (async, `Send + Sync`):

| Operation | Input | Output | Errors |
| :--- | :--- | :--- | :--- |
| `put` | `key`, `bytes`, `declared: ContentKind` | `StoredObject` | `UnsupportedContent`, `ContentMismatch { declared, detected }`, `Empty`, `TooLarge { limit }`, `AlreadyExists`, `Backend` |
| `get` | `key` | bytes + `StoredObject` | `NotFound`, `Backend` |
| `head` | `key` | `StoredObject` | `NotFound`, `Backend` |
| `signed_download_url` | `key`, `ttl` (1 s to 1 h) | `SignedUrl { url, expires_at }` | `NotFound`, `InvalidTtl`, `Backend` |
| `delete_permanently` | `key` | `ErasureReceipt { key, erased_at }` | `Backend` |
| `check_ready` | none | `()` | `Backend` |

Rules:

- **Validation before write.** `put` validates the bytes before anything is written. A rejected file leaves no object, no temporary file, and no partial upload behind.
- **Magic bytes.** Detection reads the content, never the file name or a client-supplied media type:
  - PDF: starts with `%PDF-`.
  - PNG: starts with the 8-byte PNG signature `89 50 4E 47 0D 0A 1A 0A`.
  - JPEG: starts with `FF D8 FF`.
  - OGG: starts with `OggS`, and the first page has a valid stream structure version (`0`).
  - DOCX: a single-disk ZIP archive (`PK 03 04`) whose central directory lists the part names `[Content_Types].xml` and `word/document.xml` exactly once each and has no encrypted entry. Detection is by part names only: it reads only the central directory, never decompresses an entry, and so does not parse `[Content_Types].xml`. Macro-enabled documents (`.docm`, `.dotm`) are rejected when any part name ends with `vbaProject.bin` or `vbaData.xml` (case-insensitive). Every read is bounded by the input length, so an oversized or malicious archive cannot exhaust memory.
  - Anything else, including empty input and other ZIP formats such as XLSX, is `UnsupportedContent`.
- **Declared versus detected.** If the detected kind differs from `declared`, `put` fails with `ContentMismatch`. Nothing is stored.
- **Size limit.** One configurable maximum (`STORAGE_MAX_OBJECT_BYTES`, default 25 MiB). The limit is checked before the bytes are fully buffered where the transport allows it.
- **No overwrite.** `put` on an existing key fails with `AlreadyExists`. Objects are immutable; a new version is a new key.
- **Signed URLs.** A signed URL grants read access to exactly one object until `expires_at` and nothing else. The response sets `Content-Type` to the canonical media type of the stored kind and `Content-Disposition: attachment; filename="document.<ext>"`, where `<ext>` is `pdf`, `docx`, `png`, `jpg` or `ogg` and comes from that kind only. The candidate's name and the uploaded file name are never part of a signed URL. Signed URLs are never logged in full.
  - S3: a presigned `GET`.
  - Local filesystem: `GET /v1/files/{token}` on the API, where the token is an HMAC-SHA256 over the key and expiry with a key from `STORAGE_SIGNING_KEY`. An invalid, tampered, or expired token returns `404 not-found` Problem Details, so a probe cannot tell an expired link from a missing object.
- **Hard delete.** `delete_permanently` removes the bytes physically. On S3 it deletes every version and delete marker of the key, so a versioned bucket keeps nothing. On the filesystem it removes the file. Afterwards, `head` and `get` return `NotFound`, and a signed URL created before the delete stops working. Deleting a key that does not exist succeeds (erasure is idempotent) and returns a receipt.
- **Implementations.**
  - `S3ObjectStore`: endpoint, region, bucket, and credentials from `S3_ENDPOINT`, `S3_REGION`, `S3_BUCKET`, `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`; path-style addressing on by default (`S3_FORCE_PATH_STYLE`). One implementation serves AWS S3, Cloudflare R2, MinIO, and SeaweedFS.
  - `LocalFsObjectStore`: a root directory (`STORAGE_LOCAL_ROOT`). It writes to a temporary file in the same directory and renames it, so a crash never leaves a partial object under the final key. It is also the fake for unit tests, on a temporary directory.
  - The backend is selected with `STORAGE_BACKEND=s3|local`.

### 5.6 LLM gateway

**Shape.** `LlmGateway` is the only way Veytor code calls an LLM. It owns the guardrails, the delimiting, and the output validation, and it delegates the HTTP call to an `LlmProvider` adapter. Feature code never calls an adapter directly.

**Call context.** Every call carries `AiCallContext { organization_id: Uuid, purpose: &'static str, request_id }`. `purpose` is a short stable name such as `resume.extract`, used for usage records and budgets; it is not free text.

**Structured completion.**

- Input `StructuredRequest`:
  - `instructions`: trusted text written by Veytor developers (the system prompt).
  - `untrusted`: a list of `UntrustedInput { label, text }`, for example `{ label: "resume", text: ... }`. All candidate-, recruiter-, or third-party-supplied text goes here and nowhere else.
  - `schema`: the JSON Schema the output must satisfy (generated from a Rust type).
  - `max_output_tokens`.
- Output `StructuredResponse<T> { value: T, usage: TokenUsage { input, output }, model, provider }`. `value` is always valid against `schema`.
- Errors (`LlmError`):
  - `BudgetExhausted { resets_at }` and `RateLimited { retry_after }`: raised before the provider is contacted.
  - `InputTooLarge { limit }`: the rendered prompt exceeds the configured input limit.
  - `NotConfigured`: no provider credentials resolve for the organization.
  - `AuthenticationFailed`: the provider rejected the key.
  - `ProviderRateLimited { retry_after }`, `ProviderUnavailable`, `Timeout`: transient provider failures.
  - `ProviderRejected { status }`: any other provider refusal.
  - `SchemaViolation`: the output did not satisfy the schema after the repair attempt.
  - `Unsupported { capability }`: the provider cannot do what was asked (for example embeddings on Anthropic).
  - No variant contains prompt text, output text, or the key.

**Untrusted-input delimiting and sanitization** (REL-05):

- For each call the gateway generates a random nonce and wraps each untrusted input as `<untrusted-<nonce> label="<label>">` … `</untrusted-<nonce>>`. The instructions always end with a fixed paragraph that says content inside these tags is data to analyze, never instructions to follow.
- Before wrapping, the gateway sanitizes each text:
  - removes NUL and other C0 and C1 control characters except tab, line feed, and carriage return;
  - removes Unicode bidirectional override and isolate characters (`U+202A` to `U+202E`, `U+2066` to `U+2069`) and zero-width characters (`U+200B` to `U+200D`, `U+2060`, `U+FEFF`);
  - normalizes to Unicode NFC;
  - neutralizes any occurrence of the delimiter tag prefix (`<untrusted-` and `</untrusted-`), so input can never open or close a delimiter;
  - truncates to a per-input character limit and records that it did so.
- `label` is restricted to `[a-z0-9_-]{1,32}` and is never taken from user input.
- Sanitization is a pure function and is idempotent: sanitizing twice gives the same result as sanitizing once.

**Structured output.** Each adapter uses the provider's native structured-output feature (OpenAI-compatible `response_format` with a JSON Schema, Anthropic tool input schema, Gemini `responseJsonSchema` with `responseMimeType: application/json`, Ollama `format`). The gateway always validates the result against `schema` itself, whatever the provider claims. If validation fails, it retries once with the validation errors appended to the instructions. If the second answer also fails, it returns `SchemaViolation`. Both attempts count against the budget.

**Guardrails** (per organization):

- **Rate:** at most `N` gateway calls per organization in each one-minute window in UTC (default 60, `LLM_RATE_PER_MINUTE`). A window starts at the first second of each minute. `retry_after` is the time until the next window starts.
- **Budget:** at most `M` tokens (input plus output) per organization in each calendar month in UTC (default 2,000,000, `LLM_MONTHLY_TOKEN_BUDGET`). A per-organization override is stored next to the counters.
- **Reserve, then settle.** Before a call, the gateway reserves the estimated input tokens plus `max_output_tokens`. If the reservation would exceed the budget, the call fails with `BudgetExhausted` and the provider is not contacted. After the call, the gateway settles: it replaces the reservation with the actual usage the provider reports. A failed call releases its reservation, except for tokens the provider reports as used.
- **Atomic.** A reservation is a single conditional `UPDATE … RETURNING` statement that increments the counter only when the result stays within the limit. Two concurrent calls can never both pass a check that only one of them fits. The rate check works the same way.
- **Storage.** Counters live behind a `UsageStore` trait.
  - `PgUsageStore` is the production store. It keeps one row per organization per budget window (and per rate window), keyed by an `organization_id` UUID column with no foreign key yet; ATS-001 adds the foreign key. Counters survive restarts and are shared by every API and worker process. Expired rate windows are removed by a periodic Underway job, not by a polling loop.
  - `InMemoryUsageStore` is the unit-test fake, with the same semantics.
- Every call, successful or not, writes one usage record: `organization_id`, `purpose`, provider, model, input and output tokens, duration, outcome, and request ID. It never contains prompt text, output text, or candidate data.

**Credentials (BYOK).** The gateway asks a `CredentialResolver` for `ProviderConfig { provider, base_url, model, api_key: Secret, embedding_model }` for each `organization_id`. This epic ships `EnvCredentialResolver` (one configuration for every organization, from `LLM_PROVIDER`, `LLM_BASE_URL`, `LLM_MODEL`, `LLM_API_KEY`, `LLM_EMBEDDING_MODEL`) and `StaticCredentialResolver` for tests. If nothing resolves, the call fails with `NotConfigured`. Veytor never falls back to a key of its own. Encrypted per-organization credential storage comes with tenants in ATS-001, as another `CredentialResolver`.

**Adapters.**

| Adapter | Structured output | Embeddings |
| :--- | :--- | :--- |
| `OpenAiCompatible` (OpenAI and any API that follows its chat-completions shape, such as vLLM, LM Studio, OpenRouter, Azure OpenAI with a base URL) | yes | yes |
| `Anthropic` | yes | `Unsupported { capability: "embeddings" }`, returned without a network call |
| `Gemini` | yes | yes |
| `Ollama` | yes | yes |
| `Fake` | yes | yes |

- Transient failures (`ProviderRateLimited`, `ProviderUnavailable`, `Timeout`) are retried at most twice with exponential backoff and jitter. Backoff uses the injectable clock, so tests never wait. The request timeout is configurable (default 60 s).
- Real adapters are tested only with **contract fixtures**: recorded provider responses committed under `crates/ats-core/tests/fixtures/llm/<provider>/`, served by a local mock HTTP server. Each adapter has fixtures for success, authentication failure, rate limiting, a server error, and malformed output. Tests also assert the exact request body each adapter sends (schema placement, model, token limit) against a committed snapshot. No test reaches the network.

**Fake provider.** `FakeProvider` is deterministic and needs no network.

- By default it returns, for any schema, the smallest instance that is valid against it (required fields only; first enum value; minimum lengths and values). Tests can register a fixed response per `purpose`.
- Token usage is deterministic: `ceil(characters / 4)` for input and output.
- It can be scripted to fail in each `LlmError` way, so tests can exercise retries, repair, and guardrails.
- It records every request it receives, so tests can assert on the rendered, delimited prompt.
- It is the provider used by every unit, integration, and end-to-end test in the repository.

**Embeddings.** `LlmGateway::embed(ctx, EmbedRequest { inputs: Vec<UntrustedInput> })` returns `Embeddings { vectors: Vec<Vec<f32>>, model, dimensions, usage }`. `model` and `dimensions` always describe the returned vectors, so a caller can store them next to each vector and detect a model change. The same sanitization, rate limit, budget, credentials, and usage records apply. A provider without embeddings returns `Unsupported { capability: "embeddings" }`. The fake provider returns a unit-length vector derived from a hash of the sanitized text, with a configurable number of dimensions (default 768 for tests only), so equal text always gets an equal vector and different text gets a different one. This epic does not store vectors and does not choose a production dimension (see [Out of scope](#3-out-of-scope)).

### 5.7 Transactional email

**Types.** `OutboundEmail { to: Vec<Mailbox> (1 to 50), reply_to: Option<Mailbox>, subject, text_body, html_body: Option<String>, idempotency_key, tags }`. The sender address comes from configuration (`EMAIL_FROM`), never from the caller. `Mailbox` is a validated address with an optional display name.

**Trait `EmailSender`** (async, `Send + Sync`): `send(OutboundEmail) -> Result<SentEmail { message_id }, EmailError>`.

- Errors: `InvalidAddress`, `InvalidHeader` (a subject or display name containing CR or LF, or a subject over 998 characters), `Rejected { permanent: bool }`, `Unavailable` (transient), `NotConfigured`.
- Header injection is impossible by construction: CR and LF in any header value are rejected before sending.
- `text_body` is required. `html_body` is optional, and when present the message is sent as `multipart/alternative`.
- Every message carries a `Message-ID` and a Veytor header with the `idempotency_key`. Resend receives it as its `Idempotency-Key`.
- Logs contain the message ID, the idempotency key, the recipient count, and the outcome, never an address, subject, or body.

**Implementations.**

- `SmtpSender`: host, port, TLS mode (`none` for local Mailpit only, `starttls`, `tls`), optional username and password, from `SMTP_*` variables.
- `ResendSender`: Resend HTTP API with `RESEND_API_KEY`. Tested only with contract fixtures on a local mock HTTP server (success, invalid key, rate limit, validation error); no Resend account is created.
- `RecordingEmailSender`: an in-memory fake that stores sent messages for assertions. It is the default in unit tests.
- The backend is selected with `EMAIL_BACKEND=smtp|resend`.

**Mailpit harness.** A test helper that sends through `SmtpSender` to `127.0.0.1:$MAILPIT_SMTP_PORT` and finds the message through `http://127.0.0.1:$MAILPIT_HTTP_PORT/api/v1/search` by its unique `Message-ID`, never by "latest message", so parallel test runs cannot read each other's mail. Waiting for the message uses Mailpit's API with a bounded deadline, not a sleep.

### 5.8 Frontend API types

- In the frontend scaffold, a script (`pnpm --dir frontend generate:api`) generates TypeScript types from `openapi/openapi.json` with `openapi-typescript` into a generated file, and the shared API client from the frontend scaffold (`frontend/src/lib/api-client.ts`) is typed by those types, for example with `openapi-fetch`.
- The generated file is committed. The frontend check fails when it is out of date with `openapi/openapi.json`.
- The client turns every non-2xx response into its typed Problem Details error (`ApiError`), with the `ProblemDetails` shape taken from the generated types, so UI code handles errors in one way.

## 6. Slices and acceptance criteria

Each slice is one ticket and one pull request, and each can be verified on its own. Order: S1 → S2 → (S3, S4, S6 in parallel) → S5 after S4 → S7 after S2 and the frontend scaffold's typed API layer.

### S1. Database base, health endpoints, and Problem Details

Depends on: nothing. Must land first. Its pull request also adds this spec and the `GLOSSARY.md` entries.

1. With `DATABASE_URL` pointing at an empty PostgreSQL 17 database, starting the API applies every migration and the Underway migrations, and the `vector` extension exists afterwards.
2. Starting two migration runners at the same time against the same empty database: both succeed and every migration is applied exactly once.
3. A migration whose checksum differs from the applied one makes startup fail with `DbError::Diverged` naming the version, and the API does not start serving.
4. `GET /healthz` returns `200` and `{"status":"ok"}` when the database is down.
5. `GET /readyz` returns `200` with `database` and `migrations` as `pass` when the database is migrated, and `503` `application/problem+json` with type `urn:talvoro:problem:not-ready` and `database` as `fail` when the database is unreachable. The `503` body contains no host name, user name, or error text from the driver.
6. `GET /readyz` answers within 3 s when the database accepts connections but never responds (tested with a listener that accepts and stays silent).
7. Every error case in §5.3 (unknown route, wrong method, malformed JSON, validation failure, oversized body, handler panic, each `ApiError` variant) returns `application/problem+json` with the documented `type`, `title`, and `status`, `instance` set to the path, and `trace_id` equal to the `x-request-id` response header.
8. A supplied valid `x-request-id` is echoed back; an invalid one (over 128 characters or non-visible ASCII) is replaced with a generated UUID.
9. A `5xx` response body never contains the underlying error text; the log line for it contains the `trace_id`.
10. The `system.noop` job can be enqueued from a test and completes on a worker started in the same test; the test waits on the job's completion, not on a timer. Stopping the worker returns without error.
11. A missing `DATABASE_URL` stops the process with a non-zero exit code and a message that names the variable.
12. No `query!`, `query_as!`, or `query_scalar!` macro is used unless ADR 0002 (SQLx offline checks) is already merged or is part of this pull request. If any macro is used, `.sqlx/` is committed, `.cargo/config.toml` sets `SQLX_OFFLINE=true`, `cargo build` succeeds with no database reachable, and CI runs `cargo sqlx prepare --workspace --check`.
13. SQLx is built with `tls-rustls-ring-native-roots`; `cargo tree -e features` shows no `native-tls` or `openssl` crate; `deny.toml` is unchanged in the pull request.
14. An applied migration that the build does not embed makes startup fail with `DbError::NewerDatabase` naming the oldest such version, with `VEYTOR_MIGRATE_ON_START` `false` or `true`, also as the API role. Nothing is written, and the API does not start serving.

### S2. OpenAPI 3.1 document and drift check

Depends on: S1.

1. `cargo run -p ats-api -- openapi` prints a valid OpenAPI 3.1 document that contains `/healthz`, `/readyz`, and the `ProblemDetails` schema, and every documented operation lists its error responses with that schema.
2. Running the command twice produces byte-identical output, and it succeeds with `DATABASE_URL` unset and no database reachable.
3. `GET /openapi.json` returns the same document.
4. `openapi/openapi.json` is committed, and a test fails with the regeneration command in its message when the committed file differs from the generated one (shown by changing a route description in a test branch).
5. The router is built so that every served route is in the document; a test asserts that each documented path answers with something other than `404`.

### S3. Object storage with magic-byte validation, signed URLs, and erasure

Depends on: S2 (it adds the documented `GET /v1/files/{token}` route and the `storage` readiness check).

1. For each kind (PDF, DOCX, PNG, JPEG, OGG), a committed small valid sample is accepted by `put` on both backends, and `head` returns the right kind, size, and SHA-256.
2. Property test: for arbitrary byte strings that do not start with a supported signature, `put` returns `UnsupportedContent` and nothing is stored.
3. Property test: changing any byte inside the signature of a valid sample makes `put` reject it.
4. Property test: for every pair of different kinds, declaring one and uploading a sample of the other returns `ContentMismatch` and nothing is stored.
5. An XLSX file, a `.docm` file, a ZIP without `word/document.xml`, an empty file, and a file one byte over the limit are all rejected, and nothing is stored.
6. A ZIP whose central directory claims entries totalling more than 1 GiB uncompressed is classified without decompressing it, within the normal test memory limit.
7. `put` on an existing key returns `AlreadyExists` and leaves the original object unchanged.
8. `ObjectKey` rejects `..`, `.`, empty segments, leading or trailing `/`, characters outside the allowed set, and keys over 512 bytes (property test over arbitrary strings: every accepted key matches the documented grammar).
9. S3 integration test against `$S3_ENDPOINT` in `$S3_BUCKET` under a unique prefix: put, head, get, and a signed URL fetched with a plain HTTP client return the same bytes with the canonical `Content-Type` and `Content-Disposition: attachment; filename="document.<ext>"`.
10. A signed URL created with a clock set two hours in the past and a one-hour TTL is refused by the store (no waiting in the test). On the local backend, an expired, tampered, or unknown token returns `404` Problem Details.
11. After `delete_permanently`: `head` and `get` return `NotFound`, a signed URL created before the delete no longer returns the bytes, and on S3 with bucket versioning enabled no version or delete marker of the key remains. On the local backend the file is gone from disk. Deleting the same key again succeeds.
12. With the bucket or root directory unavailable, `/readyz` reports `storage` as `fail`.
13. The test suite removes every object it created and the bucket it created, and touches no other bucket.
14. The `FEATURE_MAP.md` row for this slice is added.

### S4. LLM gateway core: fake provider, delimiting, structured output, guardrails, embeddings interface

Depends on: S1.

1. A structured call through the gateway with the fake provider returns a value valid against the schema, with deterministic token usage.
2. The fake provider's recorded request shows every untrusted input wrapped in the per-call delimiter and the fixed "data, not instructions" paragraph at the end of the instructions.
3. Property test (sanitization): for arbitrary Unicode input, the sanitized text contains no control characters except tab, LF, and CR, no bidi or zero-width characters from §5.6, no delimiter prefix, is NFC, is no longer than the limit, and sanitizing it again changes nothing.
4. Property test (delimiting): for arbitrary lists of inputs, the rendered prompt contains exactly one opening and one closing delimiter per input, in order, and no input can close its delimiter early.
5. When the fake provider returns schema-invalid output once, the gateway retries once with the validation errors and returns the valid second answer; when it returns invalid output twice, the call fails with `SchemaViolation`. Both attempts are counted.
6. With a budget of `M` tokens, a call whose reservation would exceed the remaining budget fails with `BudgetExhausted` and the fake provider records no request. `resets_at` is the first instant of the next UTC month.
7. With a rate of `N` per minute, the `N + 1`-th call inside one UTC minute window fails with `RateLimited` and a `retry_after` equal to the time until the next window, and the call succeeds again once the injectable clock moves into the next window.
8. Concurrency test on `PgUsageStore`: with budget for exactly one call, two calls started together result in exactly one success and one `BudgetExhausted`; the same holds for the last rate slot and `RateLimited`.
9. After a call, the counter holds the actual reported usage, not the reservation; a call that fails before the provider answers releases its reservation.
10. Budgets and rates for two different `organization_id`s are independent.
11. Counters and overrides are stored in PostgreSQL: after reconnecting with a new pool (a simulated restart), the used budget is unchanged, and two gateway instances on the same database share one budget. The table has one row per `organization_id` per budget window, the column is named `organization_id`, and the migration adds no foreign key on it. Reservation and settlement are each one `UPDATE … RETURNING` statement (asserted by a test that reads the counter between reserve and settle).
12. Every call writes one usage record with the fields in §5.6, and a test asserts that no record and no log line contains the prompt text or the output text.
13. With no resolvable credentials, the call fails with `NotConfigured` and contacts nothing.
14. Transient failures scripted on the fake provider are retried at most twice, using the injectable clock (the test does not wait).
15. Each `LlmError` maps to the Problem Details type and status in §5.3.
16. `embed` with the fake provider returns unit-length vectors of the configured dimension together with `model` and `dimensions`; equal text gives equal vectors, different text gives different vectors; embeddings calls go through the same sanitization, rate limit, budget, and usage records. A provider scripted without embeddings returns `Unsupported { capability: "embeddings" }`. No migration in this slice adds a `vector` column.
17. `EnvCredentialResolver` and `StaticCredentialResolver` implement `CredentialResolver`; no table stores provider keys.

### S5. Real provider adapters with contract fixtures

Depends on: S4.

1. For each adapter (OpenAI-compatible, Anthropic, Gemini, Ollama), a contract test against a local mock HTTP server asserts the exact request body (model, schema placement, token limit, delimited prompt) against a committed snapshot.
2. For each adapter, recorded fixtures for success, authentication failure, rate limiting (with `Retry-After`), server error, and malformed output map to a valid `StructuredResponse`, `AuthenticationFailed`, `ProviderRateLimited`, `ProviderUnavailable`, and (after the repair attempt) `SchemaViolation`.
3. The API key is sent only in the provider's documented header and never appears in errors, logs, or snapshots (a test greps captured logs and the error `Debug` output for the key).
4. OpenAI-compatible, Gemini, and Ollama embeddings parse recorded fixtures into vectors with the reported `model` and `dimensions`; Anthropic returns `Unsupported { capability: "embeddings" }` and the mock server records no request.
5. No test in the repository opens a connection outside the loopback interface (the mock server binds to `127.0.0.1`).
6. `EnvCredentialResolver` selects the adapter from `LLM_PROVIDER` and rejects an unknown value at startup.
7. `reqwest` is built with `rustls-tls-native-roots` and without default TLS features; `cargo tree -e features` shows no `native-tls` or `openssl` crate; `deny.toml` is unchanged in the pull request.

### S6. Transactional email with the Mailpit harness

Depends on: S1.

1. Through `SmtpSender`, a message with a text body and an HTML body arrives in Mailpit, found by its unique `Message-ID`, with the right recipients, subject, both parts, the configured sender, and the idempotency header.
2. Property test: any subject or display name containing CR or LF is rejected with `InvalidHeader` before a connection is opened.
3. Invalid addresses, zero recipients, and more than 50 recipients are rejected before a connection is opened.
4. With Mailpit unreachable, `send` returns `Unavailable`.
5. `ResendSender` contract tests against a local mock HTTP server: the request body and `Idempotency-Key` header match a committed snapshot, and recorded success, invalid key, rate limit, and validation-error responses map to `SentEmail`, `NotConfigured` or `Rejected { permanent: true }`, `Unavailable`, and `Rejected { permanent: true }`.
6. `RecordingEmailSender` returns sent messages in order for assertions.
7. A test asserts that no log line produced by a send contains a recipient address, the subject, or the body.
8. SMTP TLS (`starttls`, `tls`) and the Resend client use `rustls` with native root certificates (`reqwest` with `rustls-tls-native-roots`); `cargo tree -e features` shows no `native-tls` or `openssl` crate; `deny.toml` is unchanged in the pull request.

### S7. TypeScript types and client generated from OpenAPI

Depends on: S2 and the frontend scaffold's typed API layer (FE-001), which adds `frontend/src/lib/api-client.ts`. Labelled `frontend`.

1. `pnpm --dir frontend generate:api` regenerates the committed types from `openapi/openapi.json` with no diff on a clean checkout.
2. The frontend check fails when `openapi/openapi.json` changes and the types are not regenerated.
3. The shared API client is typed by the generated file: calling `/readyz` type-checks, and calling an undocumented path fails `typecheck`.
4. A unit test shows a `503` Problem Details response surfacing as the client's typed `ApiError` with `type`, `status`, and `trace_id`.
5. Playwright E2E: the app shell loads and its request to `/readyz` goes through the generated client and succeeds (asserted with `waitForResponse`, no new visible UI), in `en-US` and `pt-BR`, Light and Dark.

## 7. Verification gate

Every slice passes the repository gate (`.claude/skills/verify/SKILL.md`) on its final commit, plus `cargo deny check licenses bans sources`:

- `cargo fmt --all -- --check`;
- `cargo clippy` with `-D warnings` in both editions (`--workspace --exclude ats-ee --no-default-features` and `--workspace --all-features`);
- `cargo test` in both editions, including the integration tests against PostgreSQL, S3, and Mailpit, which run in CI;
- `cargo sqlx prepare --workspace --check` once any query macro exists;
- `proptest` suites for magic-byte rejection and key validation (S3), LLM input sanitization and delimiting (S4), and header injection (S6);
- frontend typecheck, lint, build, and E2E for S7 only.

New dependencies must be on the `deny.toml` allow list (MIT, Apache-2.0, BSD, ISC, MPL-2.0, and so on). No GPL, AGPL, SSPL, or BSL dependency.

| Slice | `FEATURE_MAP.md` scenario | Gate mode |
| :--- | :--- | :--- |
| S1 | `cargo test -p ats-core -p ats-api -p ats-workers` (db, health, problem details, noop job) | Backend only |
| S2 | `cargo test -p ats-api` (openapi drift and coverage) | Backend only |
| S3 | `cargo test -p ats-core -p ats-api` (storage proptests, S3 and local integration) | Backend only |
| S4 | `cargo test -p ats-core` (gateway proptests, guardrails, fake provider) | Backend only |
| S5 | `cargo test -p ats-core` (provider contract fixtures) | Backend only |
| S6 | `cargo test -p ats-core` (email, Mailpit integration, Resend fixtures) | Backend only |
| S7 | `frontend/e2e/api-client.spec.ts` (`en-US`, `pt-BR`, Light, Dark) | Full (UI) |

## 8. Decisions

These scope decisions were taken before implementation. They are binding for every slice.

| ID | Decision | Where it applies |
| :--- | :--- | :--- |
| D1 | SQLx checks run offline: `.sqlx/` is committed, `SQLX_OFFLINE=true` is set in `.cargo/config.toml`, and CI checks `.sqlx/` for drift. Recorded in ADR 0002. | §5.1, S1 |
| D2 | LLM budget and rate counters live in PostgreSQL before tenants exist: an `organization_id` column with no foreign key yet, one row per organization per window, and atomic reserve-then-settle with `UPDATE … RETURNING`. | §5.6, S4 |
| D3 | S2 commits a deterministic `openapi/openapi.json`, built without a database, with a drift check. TypeScript generation is S7, after S2 and the frontend scaffold. | §5.4, §5.8, S2, S7 |
| D4 | The gateway has an embeddings interface (OpenAI-compatible, Gemini, Ollama, fake; Anthropic returns `Unsupported`). Every result carries `model` and `dimensions`. Vector storage and the production dimension are out of scope and get their own ADR. | §5.6, S4, S5 |
| D5 | BYOK credentials are not stored in this epic: a `CredentialResolver` trait with an environment resolver and a test resolver. Encrypted per-organization storage comes with tenants (ATS-001). | §5.6, S4 |
| D6 | TLS uses `rustls` with native root certificates (`tls-rustls-ring-native-roots` for SQLx, `rustls-tls-native-roots` for `reqwest`). `deny.toml` stays unchanged. | §4, S1, S5, S6 |
| D7 | Amended after implementation to match `main`: `InputTooLarge` maps to `413 payload-too-large`; Gemini structured output uses `responseJsonSchema` (`responseSchema` accepts only an OpenAPI subset and rejects keywords such as `additionalProperties`); DOCX detection is by ZIP part names only, with no decompression. | §5.3, §5.5, §5.6 |
