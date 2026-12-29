# Migration Importer: CSV and JSON Bulk Import with Dry-Run Preview and Deterministic Deduplication

- **Status:** Draft (revision 63, the v1 cut for 1.1.0). It replaces revision 62. The four slices keep their codes and order.
- **Edition:** Community Edition (`AGPL-3.0-only`: `ats-core`, `ats-api`, `ats-workers`, `frontend/`). Every slice builds and passes tests in both editions, and both editions serve one OpenAPI contract. The Enterprise items of the epic's license scope are in §12.
- **Epic:** ATS-023. It uses only what is on `main`: candidates and their identity keys (ADR 0010), pipeline and applications (ADR 0008), privacy notice, retention, erasure and `audit_logs` (`docs/specs/consent-privacy-and-ai-audit.md`), the bounded upload path (ADR 0014 A5), object storage and the Underway worker.
- **The rule of this version:** an import does what a staff user would do who types each row into Veytor. ADR 0010 §3 already allows that: staff, API and import writes need no proof of control, and a collision is reported and never merged silently. The one addition to another spec is the permission `imports.manage` (multi-tenant spec §6.2, §7.2 here); this spec changes no other ADR. Where this spec is silent, an imported record behaves as a staff-entered one.

## 1. Why

A company that moves to Veytor brings its candidates with it: a spreadsheet of a talent pool, an export of the previous applicant tracking system, the open pipeline of today's jobs. Retyping them is out of the question, and a blind bulk insert creates the same person twice and stores invalid data. A user uploads a CSV or JSON file, maps its columns and its job and stage values, reads a dry-run preview that says row by row what the import would do, confirms, and lets it run in the background.

## 2. Scope

1. An Underway worker that inspects, previews and commits uploaded files (§7.5, §7.7).
2. CSV and JSON uploads (§6.1).
3. Visual column and value mapping with header suggestions (§6.2, S3).
4. Country Pack validation of each row (§6.3).
5. Deterministic candidate deduplication across the file and the existing records (§6.4).
6. A dry-run preview with create, merge, skip and refuse per row, reasons, an error CSV and the number of privacy notices (§7.4).
7. The verification gate: the differential test against individual REST API submissions, and the re-import test (§10).
8. The import pages in `en-US` and `pt-BR`, Light and Dark (S3, S4).

## 3. Out of scope

- Guided connectors to legacy applicant tracking systems and historical stage timelines (§12). A legacy system's CSV or JSON export is imported like any other file.
- Creating jobs. An import attaches applications to jobs that are already `open`.
- Importing consents, resumes or other files.
- Changing anything that is stored about an existing candidate, and merging two candidates.
- Stage-entry automations for imported applications.
- Deduplication across business units.
- Any AI reading of the file. No data goes to the LLM gateway.

## 4. Conventions for every slice

The conventions of the shared core, multi-tenant, consent and pipeline specs apply: typed configuration, no PII in logs, the injectable clock, no `sleep`, tenant-owned tables under forced row-level security with the schema test, `TenantTx` only through `AuthContext` (or the commit worker's principal, A1), the guarded `TenantTx` for every write, the cross-tenant proptest extended for every new tenant table and operation, `404` for another organization's IDs and `403` inside the caller's organization. In addition:

- `ImportBatchId` and `ImportRowId` are distinct newtypes over UUID.
- Batches belong to one business unit and live under `/v1/business-units/{business_unit_id}/imports` (`…` below). Repository functions take the business unit and filter on it.
- **One path to the data.** The commit creates candidates, adds missing keys, creates applications and moves stages only through `ats-core` functions that the staff REST routes also use. Where a step lives in a route handler today (for example candidate creation with its audit rows and privacy notice), S2 moves it into `ats-core` and the route calls it. The importer has no SQL of its own on `candidates`, `applications` or `stage_transitions`.
- **One planner.** The preview and the commit decide every row with the same pure function (§6.4).
- **File content is candidate PII.** The file, cells, headers, mapped values and job or stage value strings never appear in logs, metric labels, Problem Details, `audit_logs`, job payloads or object keys. Job payloads carry IDs and revision numbers. The browser's file name is discarded at upload.
- Country rules live in the packs. Header synonyms and default date formats live in `crates/ats-core/src/country_packs/<id>/imports/`.
- JSON columns are typed in Rust, with `#[serde(default)]` on every optional member and unknown members rejected on write.
- **Problem types added:**

| Type slug | Status | When |
| :--- | :--- | :--- |
| `import-state-conflict` | 409 | The operation is not allowed in the batch's status, or an expected revision is stale. `detail` names the status. |
| `import-in-progress` | 409 | A commit while another batch of the unit is committing. The body names that batch ID. |
| `import-limit` | 409 | An upload while the unit has 10 non-terminal batches. |
| `import-purged` | 410 | Reading column values or row values after they were deleted (§7.8). |

Existing types reused: `validation-failed`, `forbidden`, `not-found`, `payload-too-large`, `unsupported-file`, `rate-limited`, `csrf-rejected`.

## 5. Data model

Column lists are the product contract. The ADR may add technical columns.

### 5.1 `import_batches` (CE, S1; commit columns used from S2)

| Column | Rules |
| :--- | :--- |
| `id`, `organization_id`, `business_unit_id` | Composite foreign key to `business_units`; row-level security. |
| `status` | `inspecting`, `needs_mapping`, `validating`, `previewed`, `committing`, `completed`, `cancelled`, `failed`, `expired` (§7.1). |
| `format`, `encoding`, `delimiter` | Detected (§6.1), may be overridden in the mapping. Null when not applicable or after purge. |
| `object_key`, `size_bytes` | The stored file. No PII in the key. Null after purge. |
| `file_digest`, `mapping_digest` | Keyed digests (existing digest keys) of the file bytes and of the canonical mapping, for the re-import rule (§6.4). Kept after purge. |
| `row_count`, `processed_rows` | Data records, and rows with a commit outcome. |
| `columns`, `suggested_mapping`, `mapping` | Column headers with up to 5 samples each, the suggestion, and the current mapping (§6.2). PII; null after purge. |
| `mapping_revision`, `preview_revision` | The mapping revision starts at 0 and grows with every accepted mapping `PUT`. The preview revision is the mapping revision the current preview was computed for. |
| `summary` | Preview and commit counts (§7.4). Holds no file content; kept after purge. |
| `stop_requested_at`, `failure_code` | Stop request; codes of §6.1, plus `permission_revoked` and `job_failed`. |
| `confirmation_version` | The version of the confirmed text (§7.6). |
| `created_by`, `committed_by`, `created_at`, `updated_at`, `committed_at`, `finished_at` | Users and times. |
| `expires_at`, `purged_at` | `created_at` plus 14 days; when file content was deleted (§7.8). |

### 5.2 `import_rows` (CE, S1; commit columns from S2)

| Column | Rules |
| :--- | :--- |
| `id`, `organization_id`, `business_unit_id`, `batch_id` | Composite foreign key to `import_batches`; row-level security. |
| `line` | CSV: the physical line where the record starts (the header is line 1). JSON: position in the array, from 1. Unique per batch. |
| `values` | The mapped, normalized values (§6.3). PII. Null after purge. |
| `preview_action`, `preview_errors`, `preview_warnings` | `create`, `merge`, `skip` or `error`, with codes, fields and candidate IDs (§6.4). No values. |
| `matched_on`, `skip_reason` | The key kinds a merge matched on; `already_imported` or `no_change`. |
| `target_candidate_id`, `target_line` | The existing candidate, or the earlier line, that the preview joined the row to. |
| `committed_action`, `committed_errors`, `committed_warnings` | `created`, `merged`, `skipped` or `error`, decided at commit. |
| `candidate_id`, `application_id` | What the row created or joined. Composite foreign keys; never cascade. |

### 5.3 `import_batch_candidates` (CE, S1)

One row for each batch and candidate that a row of the batch names as target, result or conflict, with the composite foreign keys and row-level security of §5.2. The erasure and the export find a candidate's batches through it. The end of a batch deletes its rows here.

## 6. The file, the mapping, and the planner

### 6.1 Formats and limits (S1)

- **Upload size:** at most 25 MiB of file bytes, enforced while reading the multipart upload. Return `413 payload-too-large` for transport-size overflow and discard staging (§7.9.1). Decoded parser limits have the separate `422 unsupported-file` response below.
- **Format detection:** after any leading UTF-8 byte order marks, a first non-whitespace byte `[` means JSON; anything else is CSV.
- **CSV:** RFC 4180 quoting, the first record is the header, records may span lines inside quotes. The delimiter is the candidate among `,`, `;`, `\t`, `|` that splits the first 20 records into the same number of fields most often (ties in that order). The encoding is UTF-8 when the bytes are valid UTF-8, otherwise Windows-1252. A record with another number of fields than the header is a row error `row.cell_count`. Empty headers become `column_<n>`; duplicate headers get ` (2)`, ` (3)` appended.
- **JSON:** a top-level array of objects. A column's identity is the ordered list of its decoded member names from the record root to the value, at most 8 levels. Preserve exact names, including case, dots, empty names and whitespace. Compare paths segment by segment. For example, `["contact.email"]` and `["contact","email"]` identify different columns. Assign column indexes from the union of distinct paths in document order of first appearance. Persist the internal index-to-path table for the inspected source and parser revision. The mapping API uses those indexes, and readers extract values by that table. Header labels and normalized suggestion text are display inputs and cannot select a column. Project safe, distinct labels under §7.3 even when path names cannot be shown. A string, number, boolean or null is a value (numbers keep their JSON text). An array value is a row error `value.array_not_supported`.
- **Duplicate JSON members:** fail the whole file with `file.duplicate_member` when any object contains the same decoded member name twice, including escaped spellings that decode identically, unmapped objects and objects inside array values. Detect duplicates before a parser or map can discard either member. For every object, track at most 200 decoded names and 64 KiB of their UTF-8 bytes. Limit each decoded name to 1,024 UTF-8 bytes while decoding it. Count empty names toward the member limit. Enforce the limits before allocating or inserting excess state, including in unmapped objects and unsupported arrays. With the ten-container limit, live name payload is at most 640 KiB plus one name being decoded. Release tracking state when its object closes. Use one exact membership lookup per admitted name with worst-case logarithmic comparisons over at most 200 entries. The transport cap bounds the number of input tokens. Return `file.json_member_limit` on overflow without disclosing the name. Inspection validates the entire source before publishing the column table, samples or suggestions. Mapping-value reads and dry run use the same bounded decoder and inspected path table. A rejected source yields no mapping, preview or commit effects. Commit uses the persisted normalized preview rows and checks their batch, source, parser, mapping and approved preview revision binding. Any source re-read uses the same decoder and table. If the binding is missing or does not match, fail the batch before any row writes with `job_failed`.
- **Parser limits:** at most 50,000 records, 200 columns, 10,000 characters per value and eight JSON path levels. Independently cap syntactic JSON depth at ten open containers, counting the top-level array as depth one and each nested object or array as one more. Enforce the depth limit on each opening token before descending or allocating state for that container. Count every container, including unmapped values and descendants of unsupported arrays. The staged admission decoder validates the whole file before a batch can exist. For each file-level failure below, the upload returns `422 unsupported-file` with the listed safe `code` in Problem Details. For a still-current inspection of an already admitted source, the same failure sets `failed` with the listed `failure_code` instead (§7.5). Individual row findings such as `row.cell_count` and `value.array_not_supported` remain row findings.

| File-level parser failure | Safe code |
| :--- | :--- |
| Unreadable syntax, including malformed JSON or malformed CSV quoting, or a non-object record in a JSON array | `file.unreadable` |
| Valid JSON outside a top-level array when using the approved JSON interpretation | `file.not_an_array` |
| Duplicate decoded JSON member within the tracking limits | `file.duplicate_member` |
| JSON member tracking limit exceeded for an object or decoded name | `file.json_member_limit` |
| No CSV header record, including an empty or byte-order-mark-only file | `file.no_header` |
| More than 50,000 records | `file.too_many_rows` |
| More than 200 columns | `file.too_many_columns` |
| More than 10,000 characters in a value | `file.cell_too_long` |
| More than eight JSON path levels or more than ten open JSON containers | `file.nested_too_deep` |

Binary content, including a NUL byte in the first 8 KiB or a known binary signature, returns `422 unsupported-file` with `file.unreadable`. Codes and messages expose no source content. For additional staging and cleanup guarantees see §7.9.1.
- Inspection and subsequent reads use bounded streaming parsers. Enforce limits while decoding and flattening records, before retaining a value. The parser keeps bounded buffers and never loads the whole source object (§11.2 A4).


### 6.2 Mapping (S1)

The mapping is `{ format?, encoding?, delimiter?, fields, defaults, values }`:

When the format that takes effect (`mapping.format`, else the batch's) is JSON, `encoding` and `delimiter` are ignored: they are neither compared nor stored.

- **`fields`**: target → column index. Targets: `full_name`, `first_name`, `last_name`, `email`, `phone`, `country_code`, `locale`, `tax_id`, `linkedin_url`, `last_activity_on`, `job`, `stage`. Each target at most once; each column at most once (`mapping.column_reused`), and only a column the file has (`mapping.unknown_column`). A wrong default country is `country_code.unknown` and a wrong default locale `locale.unsupported`. Rules (`422 validation-failed`, one `errors` entry per problem):
  - at least one identity key is mapped: `email`, `phone`, `tax_id`, or `linkedin_url` (`mapping.identity_key_required`); none of them is required on its own, so a file without an email column imports;
  - `full_name`, or at least one of `first_name` and `last_name` (joined with one space), is required, never both forms (`mapping.name_required`, `mapping.name_conflict`);
  - `stage` requires `job` (`mapping.stage_without_job`);
  - `tax_id` requires that the default country's pack has a person tax ID kind, or that `country_code` is mapped (`mapping.tax_id_unsupported`).
- **`defaults`**: `country_code` (default: the unit's country) used to normalize phones and pick the tax ID kind when a row has no country, never stored on the candidate; `locale` (`en-US` or `pt-BR`; default: the unit's pack default) stored on candidates whose row has no locale; `date_format` (`YYYY-MM-DD`, `DD/MM/YYYY`, or `MM/DD/YYYY`; default from the unit's pack) for `last_activity_on`.
- **Stored `values`**: `job`: `{ "<file value>": job_id | null }`, where null means "import the candidate without an application"; `stage`: `{ "<job_id>": { "<file value>": stage_id } }`. A job must belong to the unit (`mapping.unknown_job`), a stage to its job (`mapping.unknown_stage`). Reject mappings to either terminal category (`hired` or `rejected`) with `mapping.stage_not_active` before saving the mapping or scheduling a preview. Recheck category in row validation for a stored mapping and under the commit locks (§6.3, §7.7). Values are compared after trimming, so a key of `values.job`, or a stage key of `values.stage`, that differs from its trimmed form is refused, not trimmed (`422 validation-failed` at the map, never the value). The empty key stays allowed: `values.job` uses it for an empty cell. A job that is not `open` may be mapped; eligible rows mapped to it are refused at the row level (`job.not_open`), subject to the row decision order in §6.4.
- **Suggestions:** inspection matches each header, trimmed, case-insensitively and without accents, against the header synonyms of the generic pack and of the unit's pack (`imports/header_synonyms.tsv` in each pack), and stores the result as `suggested_mapping`. A header that matches two targets is not suggested. Keep Portuguese examples in the Brazil Country Pack's import fixtures under `crates/ats-core/src/country_packs/br/imports/`.

### 6.3 Row validation and normalization (S1, Country Packs)

Each row is validated with the same rules that the REST API applies, and normalized as the REST API stores it: the identity keys by the normalizers of `ats_core::candidates::identity` (ADR 0010 §2, ATS-002 I1), the only normalizers there are. Error codes per field:

| Field | Rule | Codes |
| :--- | :--- | :--- |
| identity keys | at least one of `email`, `phone`, `tax_id`, and `linkedin_url` is non-empty in the row (consent spec §7.1, "Identity keys"); a row with an invalid key and no valid one gets both codes | `candidate.identity_required` |
| `email` | `normalize_email` of the multi-tenant spec (the stored and matched form); empty is allowed | `email.invalid` |
| name | 1 to 200 characters after trimming, no control character | `full_name.invalid_length`, `full_name.control_characters` |
| `phone` | `normalize_phone(value, row country or default country)` (ADR 0010 §2) to E.164; empty is allowed. The default country always exists (§6.2), so a national number is never without one | `phone.invalid_format` |
| `linkedin_url` | the canonical profile URL of ADR 0010 §2 (`https://www.linkedin.com/in/<slug>`); Veytor never requests it; empty is allowed | `linkedin_url.invalid` |
| `country_code` | ISO 3166-1 alpha-2 or alpha-3, case-insensitive, from the committed country list; empty is allowed | `country_code.unknown` |
| `locale` | `en-US` or `pt-BR`, case-insensitive, `_` accepted for `-`; empty takes the default | `locale.unsupported` |
| `tax_id` | the person tax ID rule of the row's country pack, or the default country's (checksum included), then the keyed digest (ADR 0010 §2); empty is allowed. The row's country, else the default country, decides this also when the row joins a candidate with another country or none. The candidate's country does not change | `tax_id.unsupported_kind`, `tax_id.invalid_format`, `tax_id.invalid_checksum`, `tax_id.invalid_value` |
| `last_activity_on` | a date in `date_format`, not after today at UTC+14 (the latest "today" anywhere); empty is allowed | `last_activity_on.invalid`, `last_activity_on.in_future` |
| `job` | the value is mapped | `job.unmapped_value`, `job.not_open` |
| `stage` | the value is mapped for the row's job; empty means the job's first active stage; the resolved stage has category `active` and is unarchived | `stage.unmapped_value`, `stage.archived`, `stage.not_active` |

A record with another number of fields than the header has shifted cells, so none of them is read: `row.cell_count` is its only error, and it stores no values.

A row with an error from its applicable validation steps is an `error` row and is never written. The retention rule of §6.4 applies before the destination is checked. `values` stores the normalized values (the tax ID as its kind and digest, never the value itself).

### 6.4 The planner: deduplication, retention and actions (S1)

`ats_core::imports::plan(rows, existing, rules) -> Vec<RowPlan>` is a pure function. `existing` holds, for the normalized keys of the file, the non-anonymized candidates of the unit that hold them, their stored keys, their privacy notice status, their applications by job with the current stage, and the applied lines of earlier imports (rule 1). A row's **keys** are its non-empty identity keys (§6.3). A key's **holder** is the candidate that holds it, or that an earlier row of the file creates with it. Rows are decided in line order, and the first rule that ends the row wins:

1. **Same file again.** If an earlier batch of the unit with the same `file_digest` and `mapping_digest` applied this line (`created`, `merged` or `skipped`), the row is `skip` `already_imported`. If it refused this line as `candidate.phone_match_unconfirmed`, the refusal repeats. This covers completed batches and the processed rows of a stopped or failed commit. Other refused lines are decided again, so a user can fix the cause (for example, open the job) and import again.
2. **Row errors.** Any error of §6.3 except the destination codes (`job.*`, `stage.*`) refuses the row.
3. **Retention.** When `last_activity_on` is present, the row's last activity is the start of that date in UTC, or the import time when that start is not before the import time or the date is today in UTC (units have no time zone). The retention period is the one the candidate would have: the existing `retention_days_for` and `retention_until` functions, for the unit and the row's `country_code` (for a row that joins a candidate, that candidate's country). If that date plus the period is not in the future, the row is refused with `last_activity_on.past_retention`. Without a date, the last activity is the import time.
4. **Destination errors** of §6.3 refuse the row.
5. **No holder:** `create`.
6. **Two or more holders:** `error` `candidate.key_held`, with `conflicts` of `{ key, candidate_id }`, or `{ key, holder_line }` when an earlier line of the file holds the key, for every colliding key, as `409 candidate-key-held` answers a staff write. Candidates are never merged.
7. **One holder, phone only:** when the only held key is the phone, `error` `candidate.phone_match_unconfirmed`, with the holder's ID or line.
8. **One holder, with a held email, tax ID or LinkedIn URL:** the row joins that candidate. It adds each key the candidate lacks and an application, and changes nothing stored. A row value that differs from a stored name, key, country or locale is not written and gives a warning (`full_name_differs`, `email_differs`, `phone_differs`, `tax_id_differs`, `linkedin_url_differs`, `country_code_differs`, `locale_differs`). Action: `merge` when it adds a key or an application, otherwise `skip` (`already_imported` when the application for the named job exists, `no_change` when the row names no job).

**Applications.** With a job, the row creates an application in the mapped stage, unless the candidate already has an application for that job (also one created by an earlier row). Then no application is written, and a different current stage gives the warning `stage_differs`.

**Activity of a joined candidate.** A merge leaves `last_activity_at` and `retention_until` of the existing candidate as they are, also when it adds a key. An old file must not extend retention. A created candidate takes the row's last activity (rule 3) as `last_activity_at`, and `created_at` is the import time, so the privacy notice is due 30 days after the import.

**Properties (proptest, S1):** the plan is deterministic and independent of the order of `existing`; no two candidates it creates share a key, and none takes a held key; a merge always has a held non-phone key and exactly one holder; a row with two holders lists every colliding key; planning the same file and mapping again after applying the plan gives no `create` and no `merge`.

### 6.5 Warnings and errors shown to staff

Each error and warning code, including `row.preview_changed` (§7.7), has an `en-US` and a `pt-BR` message in the locale bundles that says what to do. The API returns codes, the field, candidate IDs and line numbers, never compared values.

## 7. Contracts

### 7.1 Status machine

```
upload ─► inspecting ─► needs_mapping ─► validating ─► previewed ─► committing ─► completed
               │              ▲                             │             ├─► cancelled (stop)
               ▼              └──────── PUT mapping ────────┘             └─► failed (permission_revoked, job_failed)
             failed
before committing: cancel ─► cancelled;  14 days after upload ─► expired
```

A mapping `PUT` that changes format, encoding or delimiter returns the batch to `inspecting`. Every transition is a conditional update on the expected status and revision, so two racing requests leave exactly one winner (test with two connections).

### 7.2 Permissions (amends the multi-tenant spec §6.2)

`imports.manage`: owner, admin and `recruiter` (in the unit). Users only, never API keys or MCP keys. Every import operation needs it. Commit also needs `candidates.manage` and `applications.manage`, checked at the request and again for every row (§7.7). Conflict entries shown to a caller pass through the same visibility filter as `409 candidate-key-held`. Every import response, successful or not, sends `Cache-Control: private, no-store`, declared in OpenAPI.

### 7.3 Batches and mapping (CE, S1)

| Operation | Request | Success | Errors |
| :--- | :--- | :--- | :--- |
| `POST …/imports` | multipart `file` | `201` batch in `inspecting`; `imports.inspect` queued in the same transaction | `403`, `413`, `422 unsupported-file` (§6.1), `409 import-limit`, `503` (storage unavailable) |
| `GET …/imports` | `?cursor&limit` (1 to 100, default 20) | `200 { items, next_cursor }`, newest first | |
| `GET …/imports/{import_id}` | | `200` batch | `404` |
| `GET …/imports/{import_id}/values` | `?column=<index>&within_column=<index>` | `200 { items: [ { value, within_value?, rows, first_line } ], truncated }`: distinct trimmed values, most frequent first, at most 500 | `409`, `410`, `422` |
| `PUT …/imports/{import_id}/mapping` | `{ expected_mapping_revision, mapping }` (§6.2) | `202` batch in `validating` (`imports.dry_run` queued), or `inspecting` for a parser override | `409`, `410`, `422 validation-failed` (also for more than 500 entries in `values.job`, more than 500 stage entries in `values.stage` in all, a job with an empty map counting as one, a file value above 10,000 characters, or a file value with a leading or trailing space; the pointer is the map, never the value) |
| `POST …/imports/{import_id}/cancel` | | `200` batch: `cancelled` and file content deleted; during `committing`, sets `stop_requested_at` | `409` (terminal) |

The batch response is `{ id, status, format, encoding, delimiter, size_bytes, row_count, processed_rows, columns, suggested_mapping, mapping, mapping_revision, preview_revision, summary, failure_code, created_by, committed_by, confirmation_version, created_at, committed_at, finished_at, expires_at, purged_at, available_actions }`. `available_actions` is any of `edit_mapping`, `download_errors`, `cancel`, `commit`, `stop`. The pages show the batch ID as the file's identifier. Each column has a safe label (its header) and up to 5 samples; all are shown only to `imports.manage`.

### 7.4 Dry-run preview (CE, S1)

`imports.dry_run` reads the file, applies the mapping, validates (§6.3) and plans (§6.4) from one tenant- and unit-scoped read snapshot, looking up only the file's keys, in groups of at most 1,000. It never loads the unit's whole candidate population. In one transaction it replaces the batch's rows, writes `summary` and `preview_revision` and moves the batch to `previewed`, only if the batch is still `validating` at that mapping revision. It writes nothing else and sends nothing.

`summary.preview` is `{ rows, create, merge, skip, error, with_warnings, candidates_to_create, applications_to_create, keys_to_add, notices: { email, phone, undelivered }, key_change_notices, by_skip_reason, by_error_code, by_warning_code }`. `notices` counts each privacy notice the import would cause, once per candidate, by its final channel under the ordinary delivery rule (consent spec §7.12): email first, else phone where the unit has a code channel, else undelivered. It covers:

- every candidate to create, with the keys it holds after the whole file, so a later row that adds a key can change its channel;
- every existing candidate whose notice is `pending`, `ambiguous` or `undelivered` and that a merge gives an email, or a phone where the unit has a code channel (consent spec §7.12, "A key added later delivers a pending notice", with its exception for a notice that an outreach import deferred).

`key_change_notices` counts the merged rows that add an email or a phone.

| Operation | Request | Success | Errors |
| :--- | :--- | :--- | :--- |
| `GET …/imports/{import_id}/rows` | `?action=create\|merge\|skip\|error&has_warnings&changed_since_preview&cursor&limit` (1 to 200, default 100) | `200 { items: [ { line, action, skip_reason, errors, warnings, matched_on, values, candidate_id, application_id, job_id, committed_action, changed_since_preview } ], next_cursor }`, by line. `values` is null after purge | `404`, `409` (no preview yet) |
| `GET …/imports/{import_id}/errors.csv` | | `200 text/csv; charset=utf-8` with a byte order mark: `line, field, column, code, message`, then the row's values (empty after purge), one record per error, in the caller's locale. Commit errors once processed, preview errors before | `404`, `409` (no preview yet) |

- `job_id` is the job of the row's `application_id`, `null` without one. It stays after the file content is deleted.
- `values` carries `full_name, email, phone, linkedin_url, country_code, locale, last_activity_on, job_id, stage_id, tax_id_present`. A tax ID value or digest is never returned.
- **Formula-inert CSV.** A cell whose first significant character (after leading whitespace, control and format characters, with equivalent characters normalized) is `=`, `+`, `-` or `@`, or that starts with tab, carriage return or line feed, is prefixed with `Text: `. Then RFC 4180 quoting applies (tests).

### 7.5 Inspection (CE, S1)

The upload validates the whole file (§6.1) before a batch exists. `imports.inspect` then detects encoding and delimiter, counts records, reads headers and samples, computes `suggested_mapping` and moves the batch to `needs_mapping`, or `failed` with its `failure_code`. It publishes only if the batch is still `inspecting` at the revision that queued it.

### 7.6 Confirmation, commit and stop (CE, S2)

| Operation | Request | Success | Errors |
| :--- | :--- | :--- | :--- |
| `POST …/imports/{import_id}/commit` | `{ expected_preview_revision, confirmation_version }` | `202` batch in `committing`; `imports.commit` queued in the same transaction | `403`, `409 import-state-conflict`, `409 import-in-progress`, `422 validation-failed` (`import.confirmation_required`, `import.nothing_to_commit`) |
| `POST …/imports/{import_id}/cancel` | | Stop: sets `stop_requested_at` | `409` |

**The confirmation text, version `1`.** The page shows it with an unchecked checkbox, and Import stays disabled until it is checked:

- `en-US`: "I confirm that we may use this data, and that I removed every person who asked for erasure since this file was exported."
- `pt-BR`: "Confirmo que podemos usar estes dados e que removi todas as pessoas que pediram a exclusão desde que este arquivo foi exportado."

The commit transaction stores `committed_by`, `committed_at` and `confirmation_version`, and writes `import.confirmed` to `audit_logs` with the actor, the time, the batch ID and the text version. A change of the text in either language takes a new version number. A missing or old version is refused.

### 7.7 The commit worker (CE, S2)

`imports.commit` processes rows in file order, one small transaction per row, at most 200 rows per job run, then queues its continuation (A1).

1. **Before it commits, each row checks under the batch lock** that the batch is still `committing` with no stop request, and that `committed_by` is still active and holds the three permissions. An archived unit counts as a lost permission. The batch is locked last, in the order the ADR sets (A1), because an erasure locks the candidate and then the batch (§7.9). A lost permission ends the batch as `failed` `permission_revoked`; rows already written stay.
2. **Decide again** with the planner against current data. The row is written only if its action and its target (candidate, or earlier line's candidate) are those of the preview. If it now writes nothing, it is `skipped`. Any other difference is `error` `row.preview_changed` with no write. A write that loses a race on a unique key is decided again the same way.
3. **Write** through the `ats-core` functions of §4, with the committing user as actor: candidate or missing keys, their audit rows, the application with source `staff`, the stage move, the privacy notice for a created candidate or one that an added key delivers (consent spec §7.12), and the key change notice for an added email or phone (ADR 0010 §5). An added phone is never enrolled. No consent is written. The row's outcome is written in the same transaction, so a restart or a duplicate delivery writes each row exactly once.
4. **No stage automations.** Imported applications and moves record no stage automation run and queue none, and nothing releases them later.
5. **Board events.** Each row records the ordinary pipeline events in its own transaction (ADR 0009 §2).
6. **End.** `completed` when every row has an outcome; `cancelled` on stop, after the current row; `failed` `job_failed` after the worker's retries are spent. Each writes the commit counts to `summary.commit` (`{ created, merged, skipped, error, applications, keys_added }`), sets `finished_at`, deletes the file content (§7.8) and writes `import.finished` to `audit_logs`.

### 7.8 Deleting the file and its rows (CE, S1; commit in S2)

When a commit ends, on cancel, on a `failed` inspection, or at `expires_at` (14 days, also during a commit), the batch's file object is queued for permanent deletion through `object_deletions`, and `columns`, `suggested_mapping`, `mapping` and every row's `values` are set to null, in the same transaction as the status change; `purged_at` is set. What remains holds no file content: counts, lines, actions, codes, record IDs, the digests and the audit rows. So the history, the result and an error CSV without values stay available. A daily job expires due batches. A commit that reaches `expires_at` ends as `failed` `job_failed`.

### 7.9 Candidate export and erasure (CE, S1)

`import_rows` references candidates, so it has a `CandidateDataProvider`. A candidate's export lists the retained values of rows joined to them. Their erasure deletes the content (§7.8) of every batch of the unit that still holds content and has a row that names them (as target, result or conflict), and ends that batch: `cancelled`, or, if it is committing, stopped after the current row. No other import data needs a special rule.

### 7.9.1 Staging and cleanup of an upload

The upload reuses the bounded multipart path, orphan ownership and cleanup of ATS-005 (ADR 0014 A5). Cleanup intent is recorded before any byte is written. The server generates the object key. A rejected, interrupted or uncertain upload leaves no batch, and its object is deleted by orphan cleanup.

### 7.10 Privacy notices and consent (CE, S2)

A created candidate gets the ordinary privacy notice (consent spec §7.12), with its ordinary due date, outcomes and staff follow-up. A row without an email is accepted when it has another key. An import writes no consent. Portal, Fast Apply, screening, exports and other notices treat the candidate as staff-entered.

## 8. Edition split

Everything in this spec is Community Edition. The Enterprise items are in §12.

## 9. Slices and acceptance criteria

One ticket per slice, full gate each. S1 and S3 are blocked only by the importer ADR and their order.

### S1. Batches, mapping, the planner and the dry-run preview (backend)

Depends on: the importer ADR (§11.2). The file reader of §6.1 is built first as its own ticket.

1. The tables of §5 with row-level security, the schema test and the cross-tenant proptest.
2. `imports.manage` (§7.2): owner, admin and recruiter succeed; other roles, API keys and MCP keys get `403`.
3. Upload, list, detail, values, mapping and cancel as §7.3, with the OpenAPI contract and generated types. The 11th non-terminal batch gets `409 import-limit`. Two concurrent mapping writes leave one winner.
4. Header suggestions for `en-US` and `pt-BR` headers; a header matching two targets is not suggested. Mapping rules of §6.2 with one test per code.
5. Row validation of §6.3, one test per code.
6. The planner of §6.4: one test per rule and the properties.
7. Preview, rows and `errors.csv` as §7.4. The dry run writes only batch and row data and sends nothing. The notice counts match the delivery rule for email, phone with and without a code channel, and no contact. One test counts a merge that adds a key to a candidate with an undelivered notice, and one counts a later row that adds a key to a candidate the file creates.
8. Retention boundary: with a fixed clock, a date one day inside the period is planned and a date at the period's end is refused; no date is accepted.
9. Deletion on cancel, failed inspection and 14 days (§7.8); rows, values and samples are null and the object is queued.
10. Export and erasure (§7.9).
11. No file content in logs, Problem Details, audit rows or job payloads (canary test).

### S2. Commit worker, stop and the verification gate (backend)

Depends on: S1.

1. Commit requires the current confirmation version and preview revision; `import.confirmed` records who, when and the version. Only one batch per unit commits at a time.
2. The writes of §7.7 go through the same `ats-core` functions as the staff routes, and existing route tests stay green.
3. Created candidates get the privacy notice; `retention_until` counts from the row's date, or from the import. Joined candidates keep every stored value, `last_activity_at` and `retention_until`.
4. No stage automation run is recorded or queued, and no consent is written.
5. Restart test: killing the job between rows and delivering it twice writes each row once.
6. Stop ends after the current row; written rows stay. A revoked permission ends the batch.
7. A change between preview and commit (key taken, candidate erased or corrected) gives `row.preview_changed` or a skip, and never writes to another candidate. Two connections racing on a key leave one candidate.
8. An application's event exists exactly when its row committed.
9. File content is deleted when the commit ends in each of the three ways.
10. The differential and re-import tests of §10.
11. A file of 50,000 rows commits into an empty unit within the time budget of the ADR (volume run).

### S3. Upload, mapping and preview pages (frontend)

Depends on: S1.

1. "Import candidates" on the candidates list (with `imports.manage`) opens `/candidates/import/new`: drop zone and file picker for `.csv` and `.json`, 25 MiB stated, upload progress, plain-language errors.
2. `/candidates/import/$importId` is a stepper (Upload, Map columns, Map values, Preview, Import) that follows the batch status.
3. Map columns: header, samples, target select with "Suggested" marks, parser override, defaults (country, locale, date format), rule messages next to their controls.
4. Map values: each job value with its row count and a unit job select (open first) or "Import without an application"; each stage value with the job's active stages. Terminal stages are not offered.
5. Preview: tiles (new, merged, new applications, keys added, skipped, refused, privacy notices by email, phone and without a route, key change notices), tabs by action, a warnings filter, a virtualized table with line, name, keys ("Tax ID" as presence only), action, matched keys and reasons with links to colliding candidates, the error CSV download, and cancel with confirmation.
6. `frontend/e2e/import-preview.spec.ts`, `en-US` and `pt-BR`, Light and Dark: a semicolon-separated Windows-1252 file with Portuguese headers gets its suggestion; the preview shows one create (a row with a phone and no email), one merge, one skip, a key collision, a phone-only refusal and a past-retention refusal; the error CSV downloads.

### S4. Commit, result and history pages, and the journey (frontend)

Depends on: S2, S3.

1. Import confirmation: counts, notice totals, and the fixed text of §7.6 with its checkbox.
2. Progress from `processed_rows`, polled while `committing`, with "Stop import" and a note that written rows stay.
3. Result: commit counts, rows changed since preview, links to candidates and job boards, the error CSV, and a note that the file was deleted.
4. History `/candidates/import`: batch ID, status, counts, creator and dates, actions from `available_actions`.
5. `frontend/e2e/import-commit.spec.ts`, `en-US` and `pt-BR`, Light and Dark: Import is disabled until the box is checked; commit, watch completion, find the new candidate and its application in the mapped stage, see the merged candidate's new application; upload the same file with the same mapping and see nothing to create or merge.

## 10. Verification gate

- **Differential test (S2).** A proptest generates a unit with open jobs and stages (automations disabled), existing candidates with random key subsets, and a file whose rows mix case and format variants, key collisions, phone-only matches, invalid values, and jobs and stages. Run A imports and commits it. Run B starts from the same database and calls the REST API as a person would, row by row: `POST …/candidates`; on `201` use that candidate; on `409 candidate-key-held` naming exactly one candidate with at least one colliding key other than the phone, use that candidate and `PATCH` only the keys it lacks; otherwise skip the row. Then `POST …/applications` and `move-stage` when the row names them, skipping an existing application. When the row's country (else the mapping default) differs from the country the API would use (the candidate's, else the unit's), the person enters the tax ID with that country set, then puts the country back: on a create, `POST` with that country, then on `201` `PATCH` `country_code` to the row's value, or `null` when it has none; on a join, `PATCH` `tax_id` and `country_code` together, then `PATCH` `country_code` back to the stored value or `null`. The candidate graphs (names, keys, country, locale) and application graphs (job, stage) are equal. IDs, timestamps and activity dates are not compared, and rows the planner refuses for validation, destination or retention reasons are left out of run B.
- **Re-import test (S2).** Import and commit a CSV, then upload the same bytes with the same mapping: the preview has no `create` and no `merge`, and no candidate or application row changes. The same after a stopped commit: only unprocessed rows are planned. The same after one created candidate is erased: that line is not recreated.

## 11. Decisions

### 11.1 Board questions

None in this spec. The cut to this version is the Board's decision, asked on the epic.

### 11.2 Architecture decisions for the CTO (ADR)

- **A1.** The commit worker's principal and tenant scope, the row transaction and its lock order, the claim that makes redelivery safe, the job queue of `imports.*` under ADR 0008, and the time budget of the volume run.
- **A2.** How the existing intake and move functions run without stage automations.
- **A4.** The staged upload and the streaming parser within the limits of §6.1.

A3, A5 and A6 of revision 62 are removed with the evidence rules. No ADR needs an amendment, and the one addition to another spec is the permission `imports.manage`.

### 11.3 Made in this spec (product)

- A row that joins a candidate through a non-phone key does so even when another of its keys differs from a stored one; the difference is a warning and is not written.
- A merge never extends retention.
- The commit refuses a row whose action or target changed since the preview.
- The same file and mapping skips the lines already applied, also when the candidate was erased since.
- After a commit, the history keeps lines, codes and record IDs, and no file content.
- Erasing a candidate ends a pending import that names them.

### 11.4 Assumptions on unmerged contracts

None. Every contract used is on `main`.

## 12. Phase 2

No ticket in this version.

- **Source reconciliation and identity evidence** (revision 62 §7.9.1): independent evidence that a record and its keys belong to a subject, custodian approval of an export against completed erasures, and replay across mappings or regenerated exports.
- **A difference between historical and current intake**, with per-field retention caps.
- **Special rules for imported contacts** in the portal, Fast Apply, screening, exports and notices.
- **Grouped board events.**
- An erasure suppression list that warns before re-importing an erased person.
- Guided legacy connectors (EE) and historical stage timelines (EE).
- Saved mapping templates; resumes and documents; jobs as drafts; filling empty country or locale on merge; asking imported candidates for talent pool consent; JSON Lines, XLSX and more encodings; undoing an import.

## 13. Glossary

The "Migration importer" section of `GLOSSARY.md`.
