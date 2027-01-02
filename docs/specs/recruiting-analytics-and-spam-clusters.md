# Recruiting Analytics Dashboards and Suspected Spam Clusters

- **Status:** Draft (revision 2). Slices S1 to S5 are ready to file once this spec is merged. S1 builds on ATS-004 S1 (`applications`, `stage_transitions`, the stage categories) and ATS-003 S3 (`job_approvals`), neither on `main` yet; S2 builds on ATS-004 S3, ATS-005 S3, ATS-012 S3, and ATS-015 S2; S3 builds on ATS-004 S1 (the bulk move), ATS-005 S2 (the public intake and its confirmation), and ATS-006 S1 (the resume source text); S5 builds on the board page of ATS-004 S4 (§11.4). The slices build on the architecture decisions A1 to A6 (§11.2), which the CTO answers in an ADR before S1's own code starts; S1 needs A1 and A2 only.
- **Edition:** Community Edition (`AGPL-3.0-only`: `ats-core`, `ats-api`, `ats-workers`, `frontend/`). Nothing of this spec is in `crates/ats-ee`; the custom report builder and the RPO client SLAs named in the epic's license scope are Phase 2 (§3, §12).
- **Epic:** ATS-016. Depends on ATS-004 (`docs/specs/pipeline-and-scorecards.md`, ADR 0008: stages, applications, transitions, scorecard statuses, the bulk move), ATS-003 (`docs/specs/job-requisitions.md`, ADR 0005: jobs, openings, approvals), ATS-002 + ATS-017 (`docs/specs/consent-privacy-and-ai-audit.md`, ADR 0004: the consent ledger, privacy requests, erasure, retention), ATS-001 (`docs/specs/multi-tenant-workspaces.md`, ADR 0003: tenancy, roles, `PiiMasker`), and the specs of ATS-005 (application sources and the public intake), ATS-006 (resume source text), ATS-012 (scheduled interviews), and ATS-015 (offers), all on `main`; their code is not.

## 1. Why

Recruiting teams answer the same questions every week: how long does it take us to hire, where do candidates drop out, which channels bring the people we hire, are interviewers sending feedback on time, are offers accepted, and is our candidate data handled the way the law says. Most teams answer them by exporting to a spreadsheet, so the answer is a day old, nobody agrees on the formula, and nobody can click a number to see the people behind it.

Veytor answers them in the product:

- **six dashboards** read the live data at the moment the page asks, with one exact, written definition per metric (`time_to_hire`, `time_to_fill`, `stage_passthrough_rate`, `offer_acceptance_rate`) that is the same in SQL and in a plain Rust reference the tests compare it with;
- **every funnel bar opens a drill-down** with the applications behind it, so a number is never a dead end.

Public job pages also attract **mass-apply spam**: bots and auto-apply tools that send the same resume under many names, or hundreds of applications from one network in minutes. A recruiter who meets them one card at a time loses hours. Veytor groups them:

- the **synthetic detector** fingerprints each resume with SimHash and finds near-duplicates across candidates, and notes bursts of applications from one network or one candidate;
- it groups them into **suspected spam clusters** and shows a banner on the job's board;
- a person reviews a cluster on one page and, with one confirmed click, rejects the applications they selected or dismisses the cluster. **The detector never rejects, hides, moves, or re-ranks anything by itself.**

## 2. Scope

1. **Analytics engine (CE).** One `ats-core` module that computes every metric of §6 in PostgreSQL at request time, under the caller's tenancy and permissions, for a period and a set of business units; no cache and no precomputed table, so a dashboard shows every change committed before the request (§6.1).
2. **Six dashboards (CE).** Executive; Jobs & Funnel Conversion; Sourcing & Channel Attribution; Interviews & SLA; Offers; Talent Pool & Privacy Health (§7.3 to §7.8).
3. **Exact metrics (CE).** `time_to_hire`, `time_to_fill`, `stage_passthrough_rate`, and `offer_acceptance_rate` defined in §6.3 to §6.6, with decimal arithmetic and one rounding rule (§6.2).
4. **Drill-down (CE).** Every funnel bar on every dashboard opens a modal with the applications behind it, paged, with the same visibility and masking as the board (§7.9).
5. **`ReferenceNaiveAnalyticsFold` (CE, tests).** A plain Rust fold over the same rows that computes every metric; a differential property test asserts that PostgreSQL and the fold agree to 2 decimal places (§10).
6. **Synthetic detector (CE).** `crates/ats-core/src/spam/synthetic_detector.rs`: a 64-bit SimHash of each eligible resume's source text, near-duplicate search across candidates of a business unit by Hamming distance, and two velocity heuristics, a network burst and an application burst (§8).
7. **Suspected spam clusters and bulk human review (CE).** Clusters, a banner on the job's board, a review page, and one review action that rejects the selected applications through the pipeline's bulk move, or dismisses the cluster (§8.5 to §8.7).
8. **Frontend (CE).** The six dashboards with filters and drill-down, the spam banner and the review pages, in `en-US` and `pt-BR`, Light and Dark.

## 3. Out of scope

- **Custom report builder and RPO client SLAs (EE).** Named in the epic's license scope but not in its deliverables or verification gate: Phase 2 (§12).
- **Exports of dashboards** (CSV, PDF, scheduled email reports) and dashboards shared outside the app.
- **An organization time zone.** Periods and weekly series are in UTC (§6.1); a time zone per organization is Phase 2.
- **Per-person performance reports** (interviewer load, a recruiter's or an interviewer's feedback times by name). The Interviews & SLA dashboard counts per business unit and job only (§7.6); ATS-012 lists interviewer load reports as its own Phase 2.
- **Rejection reasons and dispositions.** No epic records them yet (§11.3, P9).
- **Pay and offer amounts on dashboards**, and exchange rates (ATS-015 Phase 2).
- **Spam signals on the board's cards, in search, or in ranking.** A cluster is shown in the banner and on the review page only (P13).
- **Showing clusters in the integrity signals panel of ATS-021**, a unit-wide integrity queue, and integrity signal analytics (ATS-021 Phase 2). The two features share no table (§8.8).
- **Unconfirmed applications in clusters.** The public intake already holds them, sends them nothing, and never processes their documents (ATS-005 §7.6); bulk cleanup of unconfirmed applications is Phase 2.
- **CAPTCHA, proof-of-work, and anonymizing network lists** (ATS-005 and ATS-021 Phase 2).

## 4. Conventions for every slice

Everything in §4 of the shared core, multi-tenant, consent and privacy, job requisitions, and pipeline specs applies: typed configuration, no PII in logs, the injectable clock, no `sleep`, tenant-owned tables under forced row-level security with the schema test, `TenantTx` only through `AuthContext`, the guarded `TenantTx` of ADR 0007 §1 for every write, the cross-tenant proptest extended in every slice that adds a tenant table or an operation, `404` for another organization's IDs, and `403` inside the caller's organization. In addition:

- **Typed IDs.** `SpamClusterId` and `ResumeFingerprintId` are distinct newtypes over UUID.
- **Read-only analytics.** The analytics module writes nothing. Its reads run in one `READ ONLY`, `REPEATABLE READ` transaction per request, so every widget of a response sees one snapshot, and its `as_of` is that transaction's `now()` (A1).
- **Business units.** Analytics routes are organization-level (`/v1/analytics/…`) and take the business units to include as a filter (§7.1); every query filters on `organization_id` and on the resolved unit list (REL-01). Spam routes are unit-level, under `/v1/business-units/{business_unit_id}/…` (`…` below), and repository functions take `(&mut TenantTx, BusinessUnitId, …)`.
- **No content reads.** Analytics reads statuses, timestamps, stage categories, and keys. It never reads scorecard content (it uses the counts-and-statuses repository of the pipeline spec §7.7), resume text, offer pay, letters, free text, or integrity tables (ATS-021 A3). The synthetic detector reads resume source text through `candidate_documents::for_processing` and the ATS-006 parse result only, and stores only the 64-bit fingerprint (§8.2).
- **Sensitive data.** Network buckets (§8.3) never appear in logs, metric labels, Problem Details, `audit_logs` details, responses, or job payloads; job payloads carry IDs only. No IP address, and no digest of a full IP address, is stored anywhere (§8.3, P11).
- **Decimals.** Every rate and duration in a response is a JSON string with exactly 2 decimals (for example `"42.86"`), or `null` when its denominator is zero; counts are integers. No floating point on either side (§6.2).
- **Problem types added by this epic** (RFC 7807, as in shared core §5.3):

| Type slug | Status | When |
| :--- | :--- | :--- |
| `analytics-period-invalid` | 422 | `from` after `to`, a period longer than 366 days, or a date before 2000-01-01 or more than one day after today (UTC). |
| `spam-cluster-changed` | 409 | A review names a `revision` that is no longer the cluster's, because members joined or left, or a review was recorded, after the reviewer loaded it. The body carries the current `revision`. |
| `spam-cluster-reviewed` | 409 | A review of a cluster that is not `open`. |

- **Existing types reused:** `validation-failed`, `forbidden`, `not-found`, `malformed-request` (a cursor that does not decode), `stage-conflict` and `offer-live` (from the bulk move a review runs, §8.6), `candidate-anonymized`, `csrf-rejected`.

## 5. Data model

Column lists are the product contract. The ADR may add technical columns. Every table below is tenant-owned under forced row-level security. The dashboards add no table: they read the tables of ATS-002 to ATS-015 (§6).

### 5.1 `resume_fingerprints` (CE, S3)

One row per application and resume document the detector has fingerprinted.

| Column | Type | Notes |
| :--- | :--- | :--- |
| `id` | uuid | `ResumeFingerprintId`. |
| `organization_id`, `business_unit_id` | uuid | Of the application. |
| `application_id` | uuid | Composite foreign key to the application in its unit. |
| `candidate_id` | uuid | The application's candidate. |
| `document_id` | uuid | The application's eligible resume under ATS-006 §5.1a. Use the staff selection while eligible, otherwise the newest eligible linked resume by `created_at`, then `id`, both descending. |
| `simhash` | bigint | The 64-bit SimHash of §8.2, as a signed 64-bit integer. |
| `band_0` to `band_3` | integer | The four 16-bit bands of `simhash` (bits 0–15, 16–31, 32–47, 48–63), each indexed with `business_unit_id` (§8.4). |
| `detector_version` | smallint | The version of §8.2's normalization and hashing; a change of either increments it. |
| `created_at` | timestamptz | |

Unique on `(application_id, document_id)`. A document that yields fewer than 50 shingles gets no row (§8.2).

### 5.2 `intake_network_marks` (CE, S3)

One row per public intake submission, written in the intake transaction (ATS-005 §7.6), a child of the submission: it is deleted with the submission on every path that deletes it (candidate erasure, `POST /v1/privacy/application-submission-erasures`, the expiry purge of unconfirmed submissions), and, by the hourly sweep, once it is older than 72 hours. Every read of a mark ignores a row whose `created_at` is more than 72 hours before the read (§8.3), so a late sweep never lets an old mark match. At intake the submission has no candidate or application yet (ATS-005 P12), so the mark carries neither.

| Column | Type | Notes |
| :--- | :--- | :--- |
| `submission_id` | uuid | Primary key; foreign key to `application_submissions` with `ON DELETE CASCADE`. |
| `organization_id`, `business_unit_id` | uuid | |
| `network_bucket` | bytea | 32 bytes: the keyed digest of the organization, the unit, the request's network prefix, and its UTC date (§8.3). Never returned, logged, or put in a job payload. |
| `created_at` | timestamptz | The submission's time. |

### 5.3 `spam_clusters` (CE, S3)

| Column | Type | Notes |
| :--- | :--- | :--- |
| `id` | uuid | `SpamClusterId`. |
| `organization_id`, `business_unit_id` | uuid | One cluster belongs to one unit. |
| `status` | text | `open`, `confirmed_spam`, `dismissed`, or `merged`. |
| `merged_into_id` | uuid, nullable | Set exactly when `status = 'merged'` (`CHECK`). |
| `reasons` | text[] | Non-empty subset of `near_duplicate_resume`, `network_burst`, `application_burst`, `matches_confirmed_spam` (§8.4). |
| `revision` | integer | Starts at 1; incremented whenever a member joins or leaves, and by the review. |
| `member_count`, `candidate_count`, `job_count` | integer | Current members, distinct candidates, distinct jobs. |
| `first_member_at`, `last_member_at` | timestamptz | The earliest and latest `added_at` of its members. |
| `reviewed_by` | uuid, nullable | The user who reviewed it. |
| `reviewed_at` | timestamptz, nullable | Set exactly when `status` is `confirmed_spam` or `dismissed` (`CHECK`). |
| `created_at`, `updated_at` | timestamptz | |

### 5.4 `spam_cluster_members` (CE, S3)

| Column | Type | Notes |
| :--- | :--- | :--- |
| `cluster_id` | uuid | |
| `organization_id`, `business_unit_id` | uuid | Equal to the cluster's (composite foreign key). |
| `application_id`, `candidate_id`, `job_id` | uuid | Composite foreign key to the application in its unit. |
| `reasons` | text[] | The reasons that linked this application (§8.4). |
| `similarity` | smallint, nullable | For `near_duplicate_resume`: `64 − d`, where `d` is the smallest Hamming distance to another member; null otherwise. |
| `added_at` | timestamptz | |
| `outcome` | text, nullable | Set by the review: `rejected` (the review moved it to `rejected`, or it was already in a `rejected`-category stage), `kept` (the reviewer left it unselected, or the cluster was dismissed). |
| `confirmed_spam_evidence` | boolean | Default false. Set true only for a member that the review itself moved to `rejected` (its own bulk move, §8.6). Kept apart from `outcome`: it is the only evidence that seeds `matches_confirmed_spam` (§8.4 rule 4). |

Primary key `(cluster_id, application_id)`. A partial unique index on `application_id` where the cluster is `open` (through a `cluster_open` boolean copied from the cluster, A3) keeps each application in at most one open cluster. A cluster holds at most 500 members (§8.4).

### 5.5 `spam_cluster_reviews` (CE, S3)

Append-only (`talvoro_append_only()`), one row per review.

| Column | Type | Notes |
| :--- | :--- | :--- |
| `cluster_id` | uuid | Unique. |
| `organization_id`, `business_unit_id` | uuid | |
| `decision` | text | `confirm_spam` or `dismiss`. |
| `revision` | integer | The cluster revision the reviewer saw. |
| `reviewed_by` | uuid | A user; never an API key. |
| `rejected_count`, `kept_count` | integer | |
| `bulk_move_ids` | uuid[] | The bulk moves the review ran, one per job (§8.6). |
| `reviewed_at` | timestamptz | |

## 6. Metric definitions (CE; S1, S2)

### 6.1 Period, units, and freshness

- **Period.** `from` and `to` are dates (`YYYY-MM-DD`), inclusive, in UTC: the period is `[from 00:00:00Z, (to + 1 day) 00:00:00Z)`. Default: the last 90 days ending today. At most 366 days (`422 analytics-period-invalid`). Weekly series use ISO weeks (Monday start, UTC); a partial first or last week is shown as partial.
- **Units.** `business_unit_id` may be repeated. Without it, the dashboard covers every unit where the caller holds `analytics.read`; naming a unit where the caller does not hold it answers `403`, except for an API key bound to one unit that names another, which answers `404` (multi-tenant spec §7.2). An organization without such a unit answers `403`. An archived unit is covered only for a caller who holds `business_units.manage`: for anyone else the default leaves it out, and naming it answers `404`. `talent_privacy` covers the whole organization, archived units included.
- **Freshness.** Every response carries `as_of`, the database time of its snapshot. There is no cache, materialized view, or precomputed table: a dashboard request reads the live tables (A1). The pages refetch every 60 seconds while visible and when the window regains focus (§9, S4). This is what "real-time" means in this epic.
- **Anonymized candidates count.** Erasure keeps the rows every count depends on (consent spec §5.8, ATS-015 §7.13); dashboards count them like any other and never show their names (§7.9).
- **Current stage positions.** Funnels order stages by their current `position`. A stage reordered later changes how earlier history reads; an archived stage keeps its position and counts where it stands.

### 6.2 Arithmetic and rounding

- Durations are computed in whole seconds (`floor` of the `timestamptz` difference) and converted to days (÷ 86,400) or hours (÷ 3,600) only at the end.
- A **mean** is the exact quotient of the sum and the count. A **median** of an even count is the mean of the two middle values, taken exactly from the sorted values (not `percentile_cont`, which computes in floating point; ADR 0021 A2).
- A **rate** is `numerator × 100 ÷ denominator`.
- Every result is rounded **once**, to 2 decimals, **half away from zero**. PostgreSQL computes in `numeric`; the reference fold computes in integers (`i128`) and rational halves; neither side uses floating point (A2). A value with a zero denominator or an empty set is `null`, never `0`.

### 6.3 `time_to_hire`

For each application whose **hire time** falls in the period: `hire time − application created_at`, in days.

- **Hire time** of an application: the `moved_at` of its first `stage_transitions` row into a stage whose `category` is `hired` (pipeline spec §5.3). An application created directly in a `hired` stage has a hire time equal to its `created_at`.
- An application moved out of `hired` later keeps its first hire time and still counts.
- Reported as `median_days`, `mean_days`, and `count`.

### 6.4 `time_to_fill`

For each job opening whose `filled_at` falls in the period and whose `status` is `filled` now: `filled_at − start`, in days, where `start` is the later of the opening's `created_at` and the job's **first approval** (the earliest `job_approvals.decided_at` with `decision = 'approved'`; ATS-003 §5.4). When a job has no approval row (approved before ATS-003 S3 recorded approvals), `start` uses `jobs.opened_at`.

- An opening reopened after it was filled has no `filled_at` and does not count until it is filled again.
- Reported as `median_days`, `mean_days`, and `count`.

### 6.5 `stage_passthrough_rate`

Computed over a **cohort**: the applications created in the period, in the units and (where given) the job.

- **Furthest position** of an application: the highest current `position` among the `active` stages it ever entered (its creation transition included); an application that ever entered a `hired`-category stage is past every active stage. Entering a `rejected`-category stage changes nothing.
- **Reached** a stage `S`: the application's furthest position is at or after `S`'s position, or it was hired.
- **Job funnel** (one job): the bars are the job's active stages that are not archived, in board order, then `hired`. Bar `S` counts the cohort applications that reached `S`. `stage_passthrough_rate(S) = reached(next bar) × 100 ÷ reached(S)`; the rate of the last active stage uses `hired` as the next bar.
- **Organization funnel** (several jobs): the bars are the default keys `applied`, `screening`, `interview`, `offer`, `hired` (pipeline spec §5.1). Each active stage of a job maps to the default-keyed active stage at or before its position on that job's board (a custom stage counts as the default stage before it); a stage before every default-keyed stage maps to `applied`. Reached and passthrough are then computed as for one job, over the mapped keys.
- By construction every bar counts no more than the bar before it, so every rate is between 0 and 100 (the funnel proptest, §10).

### 6.6 `offer_acceptance_rate`

Over the offers whose **outcome** falls in the period (ATS-015 §5.1):

- **accepted**: `status = 'accepted'`, outcome time `answered_at`;
- **declined**: `status = 'declined'`, outcome time `answered_at`;
- **expired**: `status = 'sent_to_candidate'` and `expires_at ≤ as_of`, outcome time `expires_at` (expiry is derived, ATS-015 P5).

`offer_acceptance_rate = accepted × 100 ÷ (accepted + declined + expired)`. Withdrawn offers are not candidate answers and are excluded; the Offers dashboard counts them separately. An expired offer that a resend revives leaves the expired count once its new `expires_at` is in the future.

### 6.7 Other metrics

Every other number on a dashboard is a count, a share (a rate of §6.2), or a median or mean duration of §6.2, defined next to its dashboard in §7. Each has a stable `key` in the response (snake case), and the reference fold computes each one.

## 7. Contracts

### 7.1 Permissions (amends the multi-tenant spec §6.2)

| Permission | Scope | Granted to |
| :--- | :--- | :--- |
| `analytics.read` | unit | **new:** owner, admin, recruiter, hiring_manager. Reads the dashboards of §7.3 to §7.7 for the unit. An organization-wide `admin` API key holds it. |
| `spam.review` | unit | **new:** owner, admin, recruiter. Lists and reads the unit's spam clusters and reviews them. Users only, never an API key, so a person always decides. |

- The Talent Pool & Privacy Health dashboard (§7.8) needs the existing organization permission `privacy.read` instead of `analytics.read`.
- The drill-down (§7.9) needs `analytics.read` and the existing `applications.read` in each unit it lists.
- The spam banner summary (§8.7) needs `applications.manage`, so a `client_reviewer` never sees it. A review that rejects needs `applications.manage` as well as `spam.review` (§8.6).
- S1 adds `analytics.read` and S3 adds `spam.review`, each to the role matrix in `ats-core`, the multi-tenant spec's §6.2 table, `GET /v1/roles`, and its snapshot; the permission-matrix property test asserts that no API key gets `spam.review`. `interviewer` and `client_reviewer` get neither.

### 7.2 Dashboard API (CE; S1, S2)

| Operation | Permission | Request | Success | Errors |
| :--- | :--- | :--- | :--- | :--- |
| `GET /v1/analytics/dashboards/{dashboard}` | `analytics.read` (`privacy.read` for `talent_privacy`) | `from`, `to`, `business_unit_id` (repeatable), `job_id` (optional; `jobs_funnel` only), `feedback_sla_hours` (`interviews` only, 1 to 336, default 48) | `200 { dashboard, as_of, period: { from, to }, business_unit_ids, widgets: [ Widget ] }` | `400`, `403`, `404` (an unknown dashboard or a `job_id` outside the units), `422 analytics-period-invalid` |

`dashboard` is one of `executive`, `jobs_funnel`, `sourcing`, `talent_privacy` (S1), `interviews`, `offers` (S2). The `talent_privacy` dashboard is organization-wide: it ignores `business_unit_id` (§7.8).

**`Widget`** is a `oneOf` on `kind`; every widget has a stable `key` (§6.7), which the frontend translates:

- `kpi`: `{ kind, key, value, unit, numerator?, denominator? }`. `unit` is `count`, `percent`, `days`, or `hours`; `value` is an integer for `count` and a 2-decimal string or `null` otherwise (§4).
- `duration`: `{ kind, key, unit, median, mean, count }`.
- `funnel`: `{ kind, key, bars: [ { key, stage_id?, label?, reached, passthrough_rate } ] }`; `stage_id` and `label` (the stage's custom name) are present for a job funnel, `key` is the default key for the organization funnel. Every bar is drillable (§7.9).
- `breakdown`: `{ kind, key, rows: [ { key, label?, values: { <metric key>: value } } ], drillable }` (a table or a bar chart; `drillable` true where §7.9 lists it).
- `series`: `{ kind, key, unit, points: [ { week_start, partial, value } ] }`.

S1 delivers the whole `Widget` schema and the four dashboards of S1; S2 adds the `interviews` and `offers` values and their widget keys (an additive change of the contract) and the `offer_acceptance_rate` KPI of the Executive dashboard.

### 7.3 Executive (CE, S1; offer KPI S2)

| Key | Kind | Definition |
| :--- | :--- | :--- |
| `open_jobs` | kpi | Jobs whose `status` is `open` at `as_of`. |
| `applications_received` | kpi | Applications created in the period. |
| `hires` | kpi | Applications whose hire time (§6.3) is in the period. |
| `time_to_hire` | duration | §6.3, days. |
| `time_to_fill` | duration | §6.4, days. |
| `offer_acceptance_rate` | kpi | §6.6, percent (S2). |
| `funnel` | funnel | The organization funnel of §6.5. |
| `applications_per_week`, `hires_per_week` | series | Per ISO week of the period. |

### 7.4 Jobs & Funnel Conversion (CE, S1)

| Key | Kind | Definition |
| :--- | :--- | :--- |
| `funnel` | funnel | Without `job_id`: the organization funnel. With `job_id`: that job's funnel (§6.5). |
| `jobs` | breakdown | One row per job with an application created in the period or `status = 'open'` at `as_of`, at most 500 rows ordered by applications then title: `status`, `applications` (cohort), `hires` (cohort applications hired), `passthrough_to_interview` (the share of the cohort that reached `interview` in the organization mapping), `time_to_fill` median (§6.4), `open_openings`. A row links to the job funnel (`job_id`). Drillable on `applications` and `hires`. |

### 7.5 Sourcing & Channel Attribution (CE, S1; job boards S2)

| Key | Kind | Definition |
| :--- | :--- | :--- |
| `sources` | breakdown | One row per `applications.source` value with a cohort application (ATS-004 to ATS-007 values: `staff`, `career_site`, `job_board`, `referral`, `email`, `talent_rediscovery`): `applications`, `reached_interview`, `hires`, `conversion_rate` (`hires × 100 ÷ applications`), `share_of_hires`. Drillable on `applications`, `reached_interview`, and `hires`. |
| `job_boards` | breakdown | S2: the `job_board` row split by `source_detail` (ATS-005 §5.6; `null` shown as "Unknown board"), same columns. Drillable. |
| `hires_by_source` | breakdown | `hires` per source, for the chart. Drillable. |

### 7.6 Interviews & SLA (CE, S2)

| Key | Kind | Definition |
| :--- | :--- | :--- |
| `interviews_booked` | kpi | `scheduled_events` with `booked_at` in the period (ATS-012 §5.6), rescheduled bookings included. |
| `interviews_held` | kpi | `scheduled_events` with `status = 'confirmed'` and `ends_at` in the period and `≤ as_of`. |
| `interviews_cancelled` | breakdown | Cancelled events with `cancelled_at` in the period, by `cancel_reason`. |
| `link_to_booking` | duration | For scheduling links booked in the period: first `booked_at` − link `created_at`, hours. |
| `links_expired_rate` | kpi | Links with `expires_at` in the period and `status = 'expired'` × 100 ÷ links with `expires_at` in the period. |
| `feedback_requested` | kpi | `scorecard_submissions` with `requested_at` in the period (counts and statuses only, pipeline spec §7.7). |
| `feedback_latency` | duration | For submissions with `submitted_at` in the period: `submitted_at − requested_at`, hours. |
| `feedback_within_sla_rate` | kpi | Of submissions with `submitted_at` in the period, the share with latency ≤ `feedback_sla_hours`. |
| `feedback_overdue` | kpi | Submissions with `status = 'requested'` and `requested_at + feedback_sla_hours < as_of`, at `as_of`. |
| `feedback_by_job` | breakdown | Per job: `requested`, `submitted`, `within_sla_rate`, `overdue`. No row names an interviewer (§3). |

### 7.7 Offers (CE, S2)

| Key | Kind | Definition |
| :--- | :--- | :--- |
| `offer_acceptance_rate` | kpi | §6.6. |
| `offer_funnel` | funnel | Offers created in the period: `created`, `approved` (ever had `approved_at`), `sent` (ever had `sent_at`), `accepted`. Passthrough as §6.2. Every bar drillable. |
| `offer_outcomes` | breakdown | Accepted, declined, expired, withdrawn with outcome time in the period (withdrawn: `withdrawn_at`). |
| `decline_reasons` | breakdown | Declined offers in the period by `decline_reason`. |
| `approval_time` | duration | Offers approved in the period: `approved_at − submitted_at` of the approved revision, hours. |
| `time_to_answer` | duration | Offers answered in the period: `answered_at − sent_at`, days. |

### 7.8 Talent Pool & Privacy Health (CE, S1)

Organization-wide: candidates and the consent ledger belong to business units, and the dashboard covers every unit of the organization. Needs `privacy.read`, an organization permission.

| Key | Kind | Definition |
| :--- | :--- | :--- |
| `talent_pool_size` | kpi | Candidates not anonymized for whom both `talent_pool` and `ai_scoring` are **active** at `as_of` by the shared active-consent predicate (ADR 0012 §5, which answers ATS-007 C5), read through its set-based form `veytor_active_consents(p_org, p_units, p_at)`, which applies each candidate's own unit (the latest row is a grant, not past `expires_at`, and its notice version at least the Country Pack's minimum). A grant on an older notice version does not count (the ATS-007 definition of the talent pool). |
| `consents` | breakdown | Per purpose (`ai_scoring`, `interview_recording`, `talent_pool`): `active` at `as_of` by the same predicate (so a grant on a notice version below the pack's minimum is not active), and `granted`, `withdrawn`, `expired` rows with `occurred_at` in the period. |
| `privacy_requests` | breakdown | Per kind (`export`, `erasure`, `human_review`, `dispute`): `opened` and `completed` in the period, `open` at `as_of`, `overdue` (`open` with `due_at < as_of`), `on_time_rate` (completed in the period with `completed_at ≤ due_at`). A portal download that did not finish (`open` with `origin = 'portal_export'`) is not counted. |
| `legal_holds` | kpi | Erasure requests with `status = 'scheduled'` at `as_of` (consent spec §7.6). |
| `anonymized` | kpi | Candidates with `anonymized_at` in the period. |
| `retention_backlog` | kpi | Candidates not anonymized whose `retention_until < as_of − 1 day`: the retention sweeper should keep it at 0; a non-zero value is shown as a warning. |
| `object_deletion_backlog` | kpi | `object_deletions` rows due (`due_at`) more than 24 hours before `as_of` (consent spec §5.7.1; a scheduled deletion that is not yet due is no backlog); a non-zero value is shown as a warning. |

### 7.9 Drill-down (CE, S1; offer funnel and job boards S2)

| Operation | Permission | Request | Success | Errors |
| :--- | :--- | :--- | :--- | :--- |
| `GET /v1/analytics/drilldown` | `analytics.read` and `applications.read` in every included unit | the dashboard's filters, plus `dashboard`, `widget`, `bar` (a bar or row key), `measure` (for a breakdown: the column; for a funnel: `reached`, `moved_on`, or `did_not_move_on`), `cursor`, `limit` (1 to 100, default 50) | `200 { total, items: [ { application_id, business_unit_id, job: { id, title }, candidate: { id, display_name }, current_stage: { id, name, default_key, category }, source, created_at, event_at }, … ], next_cursor }` | `400` (also a widget or bar that is not drillable), `403`, `422 analytics-period-invalid` |

- **The same set as the bar.** `total` equals the number on the bar or cell for the same filters and snapshot; the integration tests assert it for every drillable widget, and the E2E asserts it on the page.
- **The board's visibility.** `display_name` passes through `PiiMasker` exactly as the board card does (pipeline spec §7.3); an anonymized candidate shows the anonymized label. Units where the caller lacks `applications.read` answer `403`, never a partial list.
- **Keyset paging** on `(event_at, application_id)`, never `OFFSET` (pipeline spec §7.9 rule 1); `event_at` is the time the bar counts (created, hired, answered).
- Each item links to the application drawer on the board (S4).

## 8. Suspected spam clusters (CE, S3; pages S5)

### 8.1 What enters the detector

- **Eligible applications:** applications in the unit that are not unconfirmed (ATS-005 §7.6: an application of the public intake counts once its `confirmed_at` is set; an application created by staff, by inbound email, or by talent rediscovery counts from creation). An unconfirmed application is never fingerprinted or clustered. Its submission carries a network mark from intake (§5.2, §8.3), but the detector uses a mark only once the submission is confirmed, in the same unit.
- **Triggers.** The Underway job `spam.detect { organization_id, business_unit_id, application_id }` is enqueued, in the same transaction, when (a) a confirmation sets an application's `confirmed_at` (ATS-005 §7.6 step 3), (b) a resume parse of the application's resume document succeeds (ATS-006 §6.1), and (c) a staff or inbound-email application is created. A job for an application that is unconfirmed, erased, or already in an open cluster with the same evidence does nothing (idempotent).
- **Locking: one order for detection, review, and erasure (A3, A4).** Every writer takes locks in this order: the candidates `FOR UPDATE` in ascending ID order, then the applications in ascending ID order (ADR 0008 §3, as the bulk move does), then the cluster rows in ascending ID order. Detection locks candidates `FOR SHARE` instead of `FOR UPDATE` (ADR 0021 A3): it writes no candidate row, and `FOR SHARE` still waits for an erasure or a review. `spam.detect` first takes the transaction-level advisory lock of its business unit, so the cluster writes of one unit are serialized, and reads without locks to find the group (§8.4). It then locks every candidate of the group (the application's own and each partner's), then the clusters the group touches, and **re-checks under those locks** that no candidate of the group is anonymized and that every touched or consulted cluster still has the `revision` it read (a review increments the `revision`, §8.6, so a dismissal or a confirmation that committed while the detector waited changes it, and with it the status and the `confirmed_spam_evidence` of the partners the detector used). A changed revision makes the job re-run from the start (the idempotent retry). A group with an erased candidate drops that candidate's applications and then **re-computes whether the group still qualifies** (§8.4 rule 5); a group that no longer qualifies writes nothing, for example when the erased candidate's application was the third distinct candidate or the only confirmed-spam partner. Review (§8.6) and candidate erasure (§8.9) take their candidate locks before their cluster locks, and no path takes a candidate lock while holding a cluster lock, so the three cannot deadlock. The advisory lock is held by detection alone: no other path waits for it while holding a candidate or cluster lock.

### 8.2 SimHash fingerprint (`synthetic_detector.rs`)

Pure functions in `crates/ats-core/src/spam/synthetic_detector.rs`, with no I/O:

1. **Input:** the `source_text` of the application's resume parse (ATS-006 §5.1) when its `status` is `succeeded` and its `extractor` is `pdf_text` or `docx_text`. OCR text is not used (it exists only under `ai_scoring` consent, for another purpose, P12).
2. **Normalize:** Unicode NFKC; lowercase; replace each email address, URL, and run of 6 or more digits (with spaces, dots, dashes, parentheses, or a leading `+`) with one fixed token; collapse whitespace. So a bot that changes the name, email, and phone on the same text keeps the same fingerprint apart from a few shingles.
3. **Shingles:** the distinct word 3-grams of the normalized text (words split on Unicode word boundaries). Fewer than 50 shingles: no fingerprint.
4. **Hash:** each shingle's 64-bit hash is the first 8 bytes, big-endian, of its SHA-256. Each distinct shingle has weight 1.
5. **SimHash:** bit `i` of the fingerprint is 1 when more shingle hashes have bit `i` set than not (a tie gives 0).
6. **Hamming distance** `d(a, b)` = the number of differing bits. **Near-duplicate:** `d ≤ 3` (`NEAR_DUPLICATE_MAX_HAMMING`).

Constants live in that file, each with a test that names it: `NEAR_DUPLICATE_MAX_HAMMING = 3`, `MIN_SHINGLES = 50`, `NEAR_DUPLICATE_WINDOW_DAYS = 30`, `RESUME_CLUSTER_MIN_CANDIDATES = 3`, `NETWORK_BURST_MIN_CANDIDATES = 5`, `NETWORK_BURST_WINDOW_MINUTES = 10`, `APPLICATION_BURST_MIN_APPLICATIONS = 10`, `APPLICATION_BURST_WINDOW_MINUTES = 60`, `CLUSTER_MAX_MEMBERS = 500`.

**Index:** a pair with `d ≤ 3` differs in at most 3 of the 4 16-bit bands, so it shares at least one band exactly. The near-duplicate search reads the unit's rows that share any band with the new fingerprint (four indexed lookups) and then computes `d` exactly; it never misses a pair with `d ≤ 3` (proptest, §10).

### 8.3 Network bucket

- At public intake (ATS-005 §7.6, step 5), in the same transaction as the submission, the intake writes an `intake_network_marks` row for the submission (§5.2). The `PublicIntakeTx` of ATS-005 A1 gains this table in its list of writable tables (A6).
- **The bucket** is `HMAC-SHA-256(SPAM_NETWORK_KEY, organization_id ‖ business_unit_id ‖ network_prefix ‖ utc_date)`: the organization and unit of the job applied to, the request's client address (as ATS-005's limits resolve it) truncated to its IPv4 `/24` or IPv6 `/48` prefix, and the UTC date of the submission. The address itself and the prefix are never stored, logged, or passed to a job; buckets from different days never match, so nothing links a network across days, and buckets of different organizations or units never match, so nothing links a network across tenants even to a reader of raw marks.
- `SPAM_NETWORK_KEY` is required configuration (at least 32 random bytes); startup refuses a missing or short key. `docs/deployment` states it and its rotation (a rotation only resets the current day's matching).
- **Retention.** The hourly job `spam.network_marks_sweep` deletes rows older than 72 hours, so a mark is physically deleted at most 73 hours after it was written when the sweep runs on time. **Reads ignore rows older than 72 hours** (`created_at < now − 72 h`, on the injectable clock) whether or not the sweep has run: when the sweep is late, an old row stays in the table but is never read, never matches, and is deleted by the next run; the bound on physical deletion is then 72 hours plus the lateness of the sweep, and `docs/deployment` says so. Deleting a submission deletes its mark at once (§5.2, §8.9).

### 8.4 Clustering rules

For an eligible application `A` in unit `U`, `spam.detect`:

1. **Fingerprints** `A`'s resume (§8.2) when it has none for its current resume document, and finds the **near-duplicates**: eligible applications of **other candidates** in `U` with `d ≤ 3` whose fingerprint was created within the last 30 days.
2. **Network burst:** when `A` came through the public intake and its confirmed submission has a mark, the eligible applications of **other candidates** in `U` whose marks have the same bucket and a `created_at` within 10 minutes of `A`'s; a burst holds when at least 5 distinct candidates (`A`'s included) share it.
3. **Application burst:** `A`'s own candidate's eligible applications in `U` created within 60 minutes of `A`; a burst holds when there are at least 10 (to distinct jobs, `A` included).
4. **Edges to reviewed clusters.** An application in a `dismissed` cluster is ignored as a partner (people decided it is genuine). A member of a `confirmed_spam` cluster counts as a confirmed-spam partner only when its `confirmed_spam_evidence` is true, that is, a person's review rejected it by the review's own move (§8.6). A member the reviewer kept, and one recorded `rejected` only because it already stood in a `rejected`-category stage, is **not** a confirmed-spam partner and is ignored like a dismissed one. `A` then gets the reason `matches_confirmed_spam` for such a partner, and the minimums of rules 1 to 3 do not apply to that edge.
5. **Group:** `A` with every partner of rules 1 to 4 that is not in a reviewed cluster forms a group. A group **qualifies** when it holds `matches_confirmed_spam`, or a network or application burst, or its near-duplicate partners and `A` belong to at least 3 distinct candidates.
6. **Write:** a qualifying group joins the open cluster one of its applications is in; when several are in different open clusters, the oldest absorbs the others (they become `merged` with `merged_into_id`, and their members move); when none is, a new open cluster is created. Each joining member records its reasons and `similarity`; the cluster's `reasons`, counts, and times are updated and its `revision` incremented. A merge also locks the candidates of the members it moves, so that an erasure of one of them either commits before the merge, which then reads again, or finds the member in the absorbing cluster. **The cap of 500 and overflow:** a merge happens only when the open clusters it joins hold at most 500 members together; the absorbed clusters then become `merged`. When they would hold more, **no merge happens**: every existing member stays where it is, `A` (and any group member not yet in an open cluster) joins the oldest cluster of the group that has room (ties by ID), or opens a new cluster when none has room. Every cluster that gains or loses a member has its `revision` incremented in the same transaction, so a review pending on it gets `409 spam-cluster-changed`. A cluster at 500 members takes no more.
7. **Nothing else.** `spam.detect` writes only the tables of §5.1, §5.3, and §5.4 and the `spam_cluster.detected` audit row (counts and reasons only). It never writes `applications`, `stage_transitions`, `stage_automation_runs`, `application_fit_evaluations`, `jobs`, any integrity table, or a candidate email, and calls no move function (a source test asserts it, as ATS-021 A3 does for integrity).

Clusters are deterministic: the same applications in the same order give the same clusters, members, and reasons (property test, §10).

### 8.5 Cluster reads (CE, S3)

| Operation | Permission | Request | Success | Errors |
| :--- | :--- | :--- | :--- | :--- |
| `GET …/spam-clusters` | `spam.review` | `status` (default `open`), `job_id`, `cursor`, `limit` | `200 { items: [ { id, status, reasons, revision, member_count, candidate_count, job_count, jobs: [ { id, title } ] (at most 5), first_member_at, last_member_at, reviewed_at } ], next_cursor }`, newest `last_member_at` first, keyset | `403` |
| `GET …/spam-clusters/{cluster_id}` | `spam.review` | `cursor`, `limit` (members, 1 to 100) | `200 { cluster, members: [ { application_id, job: { id, title }, candidate: { id, display_name }, current_stage: { id, name, category }, revision, source, applied_at, reasons, similarity, outcome } ], next_cursor }`; `current_stage.id` is the `from_stage_id` and `revision` (the application revision of ATS-015 §7.15) is the `expected_revision` of a selection (§8.6) | `403`, `404` |

`display_name` passes through `PiiMasker` as on the board. A member never shows resume text, a fingerprint, a bucket, or an email: the reviewer opens the application drawer to read the resume. Members of an erased candidate are gone (§8.9).

### 8.6 Review: the one-click bulk decision (CE, S3)

| Operation | Permission | Request | Success | Errors |
| :--- | :--- | :--- | :--- | :--- |
| `POST …/spam-clusters/{cluster_id}/review` | `spam.review`, plus `applications.manage` when `reject` is not empty; users only | `{ decision: "confirm_spam" \| "dismiss", revision, reject: [ { application_id, from_stage_id, expected_revision } ] }` (empty for `dismiss`; 1 to 500 members of the cluster for `confirm_spam`; `from_stage_id` and `expected_revision` are the `current_stage.id` and the `revision` the reviewer saw) | `200 { cluster, rejected: [ application_id ], kept: [ application_id ], bulk_move_ids }` | `403` (also an API key), `404` (also a cluster merged into another, which has no member left), `409 spam-cluster-changed`, `409 spam-cluster-reviewed`, `409 stage-conflict`, `409 offer-live`, `422` (an ID that is not a member) |

- **A person decides, in one request.** The page preselects nothing. The reviewer selects members that are shown on the screen (one at a time, or with "select all shown"); the page enforces this (members not loaded on it cannot be selected); the API takes the caller's list as sent, and a caller who holds `applications.manage` could already move those applications one by one. The request carries exactly the selected items. `confirm_spam` **rejects** the selected members; every other member, loaded or not, is `kept` and not moved. `dismiss` keeps every member.
- **Expected stage and revision per member.** Each selection carries the `from_stage_id` and the `expected_revision` the reviewer saw, and both are required, as on the pipeline's bulk move (ATS-015 §7.15). Under the application lock the move function compares both with the application's own. A member whose stage differs (a colleague moved it first, which does not change the cluster's `revision`), or whose application `revision` differs (an accepted offer that moved it to `hired` or left it there, or a move there and back, A→B→A), refuses the whole review with `409 stage-conflict` carrying each stale member's `current_stage_id` and `revision`; nothing is moved, no outbound work is queued, and the cluster stays `open`. If live offers also hold selected members, `stage-conflict` takes precedence and returns both `items` for all stale members and `offers` for all holds. With holds alone the review returns `409 offer-live` with `offers`.
- **Rejection is the pipeline's own bulk move.** In one guarded `TenantTx`, the review locks in the order of §8.1 (the candidates of the cluster's members, then the members' applications, then the cluster), checks `status = 'open'` and the `revision`, then moves the selected applications to their job's `rejected`-category stage through the pipeline's bulk move, one bulk move per job, with `moved_by` the reviewer and each item's `from_stage_id` and `expected_revision` as sent. The public bulk move route takes 1 to 100 items; the review calls the pipeline's internal multi-job entry point (A4), which takes up to 500 items in all (up to 500 for one job) in the one transaction, so a job's items are never split across transactions. Members already in a `rejected`-category stage are recorded `rejected` without a move, and their `confirmed_spam_evidence` stays false. Everything the bulk move does applies: its locks and lock order (A4), its stage-entry automations (a rejection email the team configured is sent as for any rejection), the held-application rule, the `offer-live` guard of ATS-015, its audit rows and live board events. It is all or nothing: a refused item refuses the review, and the reviewer sees which items and why.
- **Recorded.** The cluster becomes `confirmed_spam` or `dismissed` with `reviewed_by` and `reviewed_at`, and its `revision` is incremented in the same transaction (a status change is a change the detector must see, §8.1); each member's `outcome` is set, and `confirmed_spam_evidence` is set true for each member the review itself moved; the `spam_cluster_reviews` row and the `spam_cluster.reviewed` audit row (decision, counts, bulk move IDs) are written.
- **Final.** A reviewed cluster is not reviewed again; later matches form a new cluster (§8.4 rule 4); only members the review itself rejected seed `matches_confirmed_spam`. Undoing a rejection is a normal stage move.

### 8.7 The board banner (CE, S3; page S5)

| Operation | Permission | Request | Success | Errors |
| :--- | :--- | :--- | :--- | :--- |
| `GET …/jobs/{job_id}/spam-summary` | `applications.manage` | — | `200 { open_clusters, applications_in_open_clusters, can_review }` | `403`, `404` |

`open_clusters` counts open clusters with at least one member in the job; `applications_in_open_clusters` counts that job's members of those clusters; `can_review` is true when the caller holds `spam.review`. The board shows the banner when `open_clusters > 0` (§9, S5).

### 8.8 Relation to integrity signals (ATS-021)

The two features stay apart. Spam clusters group **many applications** by resume text and timing for a bulk decision; integrity signals describe **one candidate** and are reviewed one by one. Spam tables are not integrity tables: they are not in ATS-021's `CHECK` of signal kinds, its `oneOf`, or its read rule, and `spam.detect` reads no integrity table. Neither feature rejects anything by itself.

### 8.9 Candidate data (CE, S3)

A provider of the candidate data registry (ATS-002 S7) claims `resume_fingerprints` and `spam_cluster_members` (the schema test of unclaimed `candidate_id` tables passes). `intake_network_marks` has no candidate column: it is deleted with its submission (§5.2) by the existing erasure and purge paths of ATS-005, so a pending submission's mark goes with the submission and a confirmed submission's mark goes with it on candidate erasure.

- **Export:** the candidate's clusters with status, reasons, and outcome, without other members, fingerprints, or buckets. As ATS-005 §5.7 does for a submission and its document, the export **leaves out the cluster entries of an application whose submission was confirmed under a previous address** (an email or phone the candidate no longer holds: its `contact_key_digest` differs from the digest of the candidate's current key of the same kind), and counts them in the existing `partial` marker of the export (ATS-005 P16) with none of their content. Erasure still deletes every row, and staff still see the cluster on the review pages.
- **Erasure:** in the lock order of §8.1 (the candidate row first, which the erasure already holds, then the affected clusters in ascending ID order), deletes the candidate's fingerprints and member rows, and updates each affected cluster's counts and `revision`; a detection or review that ran before it commits is rewritten by it, and one that runs after it sees the candidate as anonymized under its own locks and writes nothing for them. `spam_cluster_reviews` keeps counts and IDs of bulk moves only.

## 9. Slices and acceptance criteria

Each slice is one ticket and one pull request. Order: **S1 → (S3, S4) → S5**, and **S2 after S4**. Backend engineers take S1 and S3; the frontend engineer takes S4 as soon as S1 is merged (S1 delivers the dashboard contract and four dashboards, which are all S4 ships), and S5 after S3. S2 adds its two dashboards as an additive contract change, with their pages.

"Backend" below means the slice adds no page; S2 has a backend part and a UI part. Every slice that adds or changes an API operation regenerates `openapi/openapi.json` and `frontend/src/lib/api-types.gen.ts`, so it changes `frontend/` and passes the full gate, existing E2E suite included (§10).

| Slice | Size (changed lines, estimate) | Depends on | Waits for |
| :--- | :--- | :--- | :--- |
| S1 Analytics engine, dashboard API contract, four dashboards, drill-down, and the reference fold | 2,400 | ATS-004 S1 (`applications`, `stage_transitions`, stage categories); ATS-003 S3 (`job_approvals`) | ADR: A1, A2 |
| S2 Interviews & SLA and Offers dashboards with their pages, offer acceptance, and job board attribution | 2,100 | S1; S4; ATS-004 S3 (scorecard statuses); ATS-012 S3 (`scheduling_links`, `scheduled_events`); ATS-015 S2 (`job_offers` with answers); ATS-005 S3 (`source_detail`) | — |
| S3 Synthetic detector, suspected spam clusters, and the bulk review API | 2,400 | ATS-004 S1 (bulk move); ATS-005 S2 (public intake and confirmation); ATS-006 S1 (resume source text) | ADR: A3, A4, A5, A6 |
| S4 Dashboard pages and drill-down (the four dashboards of S1) | 1,800 | S1 (the contract it builds on) | — |
| S5 Spam banner and review pages | 1,100 | S3; ATS-004 S4 (the board page) | — |

### Files and tables shared with epics in flight

Engineers on other epics change these at the same time; each slice rebases on `main` before its gate and keeps its edits to these files additive.

| Slice | Shared with ATS-003 S3 to S7; ATS-004 S1 to S8; ATS-005; ATS-006; ATS-007; ATS-008; ATS-011; ATS-012; ATS-015; ATS-021; ATS-023 |
| :--- | :--- |
| S1 | Tables read only: `jobs`, `job_openings`, `job_approvals`, `pipeline_stages`, `applications`, `stage_transitions`, `candidates`, `privacy_consents`, `privacy_requests`, `object_deletions`. Files: the role matrix and its snapshot (`crates/ats-core/src/auth/permissions.rs`; ATS-004, ATS-005, ATS-008, ATS-011, ATS-012, ATS-015, ATS-021 add permissions), the problem types (`crates/ats-api/src/error.rs`), the API router, the cross-tenant proptest harness (`crates/ats-api/tests/isolation/`), the route coverage test, `openapi/openapi.json`, `frontend/src/lib/api-types.gen.ts`, and a new file in `migrations/` only if A1 adds indexes on `stage_transitions` or `applications` (the pipeline volume run is then repeated, pipeline spec §7.4). |
| S2 | Tables read only: `scorecard_submissions` (through the pipeline's counts-and-statuses repository, `crates/ats-core/src/pipeline/` or its scorecards module; ATS-004 S3, S5 edit it), `scheduling_links`, `scheduled_events`, `job_offers`, `offer_approvals`, `applications.source_detail`. Files: `crates/ats-core/src/analytics/` (S1), `openapi/openapi.json`, `frontend/src/lib/api-types.gen.ts`, a new file in `migrations/` only if A1 adds indexes; the `analytics` route and its components (S4), the locale bundles, `frontend/e2e/analytics-dashboards.spec.ts`. |
| S3 | Tables: `application_submissions` and the public intake function (the mark of §8.3, the submission erasure and purge paths that now also delete it; ATS-005 S2 creates it, ATS-021 S2 adds `network_country_code` in the same function), the confirmation function (ATS-005 S2) and the parse-success path (ATS-006 S1, S2) that enqueue `spam.detect`, `applications` and `stage_transitions` (through the bulk move only; ATS-004 S2, S6, S7, ATS-005 S2, ATS-015 S1 edit the move function), `audit_logs`. Files: the bulk move function in `crates/ats-core/src/pipeline/` (A4 may add a multi-job entry point), `crates/ats-workers/src/lib.rs` (`spam.detect`, `spam.network_marks_sweep`; ATS-002 S7, ATS-004 S2, ATS-006, ATS-012, ATS-015, ATS-021 add jobs), the provider list (`crates/ats-core/src/privacy/registry.rs`), the `AuditEvent` enum, the role matrix, startup configuration (`SPAM_NETWORK_KEY`), `docs/deployment/`, the cross-tenant proptest harness, `openapi/openapi.json`, `frontend/src/lib/api-types.gen.ts`, a new file in `migrations/`. |
| S4 | Files: the router tree (a new `analytics` route), the header navigation, the locale bundles, the application drawer link (ATS-004 S4 board components), a chart component if none exists (A5 of this spec does not decide it; a new chart dependency goes to the CTO first). |
| S5 | Files: the board page of ATS-004 S4 (`frontend/src/routes/_app/jobs/`; ATS-004 S5, S8, ATS-005 S5, ATS-006 S5, ATS-011, ATS-012 S5, ATS-015 S5 add to it), the router tree (`spam-review` route), the header navigation, the locale bundles, the E2E fixtures (`frontend/e2e/fixtures/`, resume PDFs). |

### S1. Analytics engine, dashboard API contract, four dashboards, drill-down, and the reference fold (backend; full gate)

Depends on: ATS-004 S1, ATS-003 S3. Delivers the dashboard contract that S4 builds against.

1. `analytics.read` in the role matrix, its snapshot, the multi-tenant spec §6.2 table, and `GET /v1/roles`; an organization-wide `admin` API key holds it (property test).
2. `GET /v1/analytics/dashboards/{dashboard}` with the whole `Widget` schema of §7.2, the period and unit rules of §6.1 (`422 analytics-period-invalid` cases, `403` for a unit without `analytics.read`, `privacy.read` for `talent_privacy`), `as_of`, and one read-only snapshot per request (A1).
3. The `executive` (without `offer_acceptance_rate`), `jobs_funnel`, `sourcing` (without `job_boards`), and `talent_privacy` dashboards of §7.3 to §7.5 and §7.8, every key with its definition from §6 and §7, and the arithmetic of §6.2 (decimal strings, `null` for a zero denominator).
4. `GET /v1/analytics/drilldown` for every drillable widget of these dashboards (§7.9): `total` equal to the bar for the same filters (one test per drillable widget), `PiiMasker` on names (test with a masked viewer and an anonymized candidate), keyset paging with ties, `403` for a unit without `applications.read`.
5. **`ReferenceNaiveAnalyticsFold`** (A2): a pure Rust fold over typed rows that computes every metric of S1's dashboards; the **differential proptest** of §10 over generated histories (backward moves, skipped stages, custom and archived stages, reordered stages, reopened openings, jobs without approval rows, anonymized candidates, consents with expiry and with a grant on a notice version below the pack's minimum, overdue requests, values exactly on period edges) asserts that every value matches to 2 decimal places.
6. The **funnel proptest** of §10.
7. **Performance:** each S1 dashboard and a drill-down page, measured alone, meet the budgets of §10 on the pipeline volume dataset. The shared volume harness gains the scenario in which 5 sessions read dashboards during the board's load; in that run the slowest analytics statement shows a clear margin to the 5-second statement timeout, which is not raised. The board's own budgets in that run are not a condition of S1. They stay a v1 release criterion, delivered with the pipeline's stored stage counts: the board's own budgets still hold under the load profile of the pipeline spec §7.9 (50 people at work, each sending one request every 10 seconds) while 5 sessions read dashboards in a closed loop, with no `503`.
8. Cross-tenant proptest over the new routes (another organization's job or unit: `404`; a unit of the caller's organization without the permission: `403`); route coverage.

### S2. Interviews & SLA and Offers dashboards, offer acceptance, and job board attribution (backend and frontend; full gate)

Depends on: S1, S4 (the pages it extends), ATS-004 S3, ATS-012 S3, ATS-015 S2, ATS-005 S3.

1. The `interviews` dashboard of §7.6 with `feedback_sla_hours` (1 to 336, default 48), reading scorecards through the counts-and-statuses repository only (the pipeline spec's source test still passes; its rules are unchanged, and the new status-only statements are added to its reviewed list).
2. The `offers` dashboard of §7.7, with expiry derived at `as_of` (tests with the injectable clock: an offer just before and just after `expires_at`, a revived offer, a withdrawn one).
3. `offer_acceptance_rate` on the Executive dashboard, and `job_boards` on the Sourcing dashboard (§7.5).
4. The drill-down of §7.9 for the offer funnel and `job_boards`.
5. `ReferenceNaiveAnalyticsFold` extended to every S2 metric; the differential proptest covers them (events cancelled and rescheduled, links expired, submissions on the SLA boundary, offers in all seven statuses with revisions).
6. Performance budgets of §10 for both dashboards; cross-tenant proptest; route coverage.
7. **Pages:** the Interviews & SLA and Offers tabs on `/analytics` (the former with the `feedback_sla_hours` filter in the URL), the `offer_acceptance_rate` KPI on the Executive tab, the `job_boards` breakdown on the Sourcing tab, and the drill-down of item 4 in the modal, all under the rules of S4 items 2 to 6.
8. **Playwright E2E:** `frontend/e2e/analytics-dashboards.spec.ts` (S4) gains, in its history, an approved, sent, and accepted offer and a declined one, scheduled interviews with feedback inside and outside the SLA, and job board applications; it checks the exact counts and rates of the two new tabs, the offer acceptance KPI, the job board breakdown, and their drill-down. In `en-US` and `pt-BR`, Light and Dark.

### S3. Synthetic detector, suspected spam clusters, and the bulk review API (backend; full gate)

Depends on: ATS-004 S1, ATS-005 S2, ATS-006 S1.

1. Migration adds `resume_fingerprints`, `intake_network_marks` (cascading from `application_submissions`), `spam_clusters`, `spam_cluster_members`, and `spam_cluster_reviews` per §5.1 to §5.5, under forced row-level security, with the `CHECK` constraints, the band indexes, the partial unique index of §5.4, and append-only on reviews; the schema test covers them.
2. `crates/ats-core/src/spam/synthetic_detector.rs` per §8.2, with its constants and a test per constant; the **SimHash proptest** of §10.
3. The network bucket of §8.3 written by the public intake, `SPAM_NETWORK_KEY` (startup refuses a missing or short key), and `spam.network_marks_sweep` (test with the injectable clock: a mark exactly 72 hours old is read and one a second older is not, with the sweep delayed, and the next sweep deletes it); a canary test: a submission from a known address leaves that address, its prefix, and any unkeyed digest of either nowhere in the database, the logs, or a job payload; **tenant separation (test):** the same prefix on the same day gives different buckets in two units and two organizations, and matches only within one unit.
4. `spam.detect` per §8.1 and §8.4, enqueued by the three triggers in their transactions, with the unit advisory lock; one test per rule of §8.4 (a near-duplicate trio across three candidates; two candidates only, no cluster; a network burst of 5 and of 4; an application burst of 10 and of 9; a dismissed partner ignored; a confirmed-spam partner with one new member; two open clusters merged; the 500-member cap and the overflow rule (a group bridging two partly full open clusters whose members add up to more than 500: no merge, every member kept, every changed cluster's `revision` incremented, and a review pending on one gets `409 spam-cluster-changed`); a pending submission's mark never used and an unconfirmed application never clustered; a kept member, and a member recorded `rejected` only because it already stood in a rejected stage, never seeds `matches_confirmed_spam`, while a member the review moved does; the same candidate's resubmissions never a near-duplicate pair) and the **determinism property** of §10.
5. **Erasure and review races (tests, transaction barriers, no sleep):** a dismissal that commits while the detector waits, after which the detector re-runs and ignores the dismissed cluster's members as partners; the erasure of the candidate whose application made a group qualify, after which the group writes nothing; the detector against the erasure of a candidate in both commit orders (erasure first: the detector writes no fingerprint, mark use, or member row for that candidate; detector first: erasure removes what it wrote and the counts and `revision` are right), and the review against the erasure of a selected candidate in both orders, without deadlock. Erasure of a pending submission and of a confirmed submission each delete their mark (also through `application-submission-erasures` and the expiry purge).
5a. **Never auto-reject:** a source test that the spam module calls the move function only from the review function and writes none of the tables §8.4 rule 7 lists; an integration test that after `spam.detect` the board, the application, its stage, its automation runs, and its fit evaluation are byte-for-byte unchanged.
6. The reads of §8.5, the review of §8.6 (single job and several jobs; a job with more than 100 selected members in one transaction; a member already rejected; an unselected member kept; **a cluster of 120 members read through its first page of 100: confirming a selection from that page leaves the 20 unloaded members unmoved and `kept`;** **an intervening move by a colleague: the review refuses with `409 stage-conflict`, nothing is moved, and no email job or automation run is queued; a member already in `hired` whose offer is accepted after the reviewer read it (the accept raises the application `revision` and leaves the stage): the review gets `409 stage-conflict`, and no rejection or email is queued; an A→B→A move by a colleague (same stage, higher `revision`): the same refusal; one stale item refuses a multi-job review whole; a review increments the cluster `revision`; the export of a candidate whose submission was confirmed under a previous address leaves that cluster entry out and counts it in `partial`;** `409 spam-cluster-changed` after a new member joins; `409 spam-cluster-reviewed` on a second review; an `offer-live` member refusing the whole review; a held member rejected without a run; an API key `403`; every role that holds `spam.review` also holds `applications.manage` (a test on the role matrix), and the route checks both), and the banner summary of §8.7.
7. `spam.review` in the role matrix (users only, property test), the `spam_cluster.detected` and `spam_cluster.reviewed` audit actions.
8. Candidate data of §8.9 (export, erasure with cluster counts updated, the PII canary in a resume source text absent from every spam table); cross-tenant proptest; route coverage; `docs/deployment` states `SPAM_NETWORK_KEY`.

### S4. Dashboard pages and drill-down (frontend)

Depends on: S1 (the contract it builds on). It ships the pages of the four dashboards of S1: Executive, Jobs & Funnel Conversion, Sourcing & Channel Attribution, and Talent Pool & Privacy Health. The Interviews & SLA and Offers tabs, the offer acceptance KPI, and the job board breakdown come with S2.

1. `/analytics` with one tab per dashboard the caller can read (Talent Pool & Privacy Health only with `privacy.read`), the period picker (presets 30, 90, 365 days, and a custom range of at most 366 days), the business unit filter, and a job filter on Jobs & Funnel; filters live in the URL.
2. Each widget kind of §7.2 rendered by `kind`, labels translated by `key`; decimal strings formatted with `Intl.NumberFormat` from the string, never through a float that changes the second decimal; `null` shown as "—" with an explanation; the `retention_backlog` and `object_deletion_backlog` warnings.
3. **Real-time:** every dashboard query refetches every 60 seconds while the tab is visible and on window focus; the page shows "Updated at" from `as_of`.
4. **Drill-down modal** on every funnel bar and drillable cell: the count, the paged list with infinite scroll, the funnel's "moved on" and "did not move on" toggle, each row linking to the application drawer; keyboard accessible, focus returned to the bar on close.
5. Charts accessible: each chart has a table view, colors from the semantic tokens only, and the values readable without color.
6. Every interactive element has a deterministic `data-testid` (REL-07).
7. **Playwright E2E** (`frontend/e2e/analytics-dashboards.spec.ts`): in a fresh organization, the test builds a known history through the API (two jobs, applications from three sources, moves through the stages, hires, and a rejection); **deterministic KPIs**: each dashboard shows the exact counts and rates the test computed, including the funnel passthrough rates; **funnel drill-down**: clicking the `interview` bar opens the modal with exactly the applications that reached it, and "did not move on" lists the rest; the data refreshes after a new move without a reload. In `en-US` and `pt-BR`, Light and Dark.

### S5. Spam banner and review pages (frontend)

Depends on: S3, ATS-004 S4.

1. **The spam cluster banner** on the job's board (§8.7): only users with `applications.manage` in the unit request the summary and see the banner. A `client_reviewer` never sees it. The banner says "N applications in M suspected spam clusters need review", with "Review" when `can_review`, otherwise a note to ask a recruiter. It refetches with the board (on focus and every 60 seconds) and disappears when no open cluster has a member in the job.
2. `/spam-review`: the unit's clusters by status, newest first, with reasons, counts, and jobs.
3. **Cluster page:** the members with candidate, job, stage, applied time, reasons, and similarity as a percent; **nothing preselected**, with "select all shown" and "select none" that act only on the members loaded on the page, and a count of the selected out of the cluster's total (members on pages not yet loaded cannot be selected); a link to each application drawer; "Reject selected as spam" opens a confirmation that states the count, that each moves to its job's rejected stage, and that the team's rejection emails are sent; "Not spam" dismisses. `409 spam-cluster-changed` reloads the members and keeps the page; `409 offer-live` and `409 stage-conflict` name the refused members.
4. `data-testid`s and semantic tokens as in S4.
5. **Playwright E2E** (`frontend/e2e/spam-clusters.spec.ts`): three candidates apply through the public intake API with resume PDFs whose text differs only in name, email, and phone (fixtures), and confirm; a fourth applies with an unrelated resume; the job's board shows **the spam cluster banner** with 3 applications; the recruiter opens the cluster, sees three members with similarity at least 95% and none selected, **selects two, rejects them**; the two are in the rejected stage, the unselected one and the fourth candidate stay where they were, and the banner is gone. A hiring manager sees the banner without "Review". In `en-US` and `pt-BR`, Light and Dark.

## 10. Verification gate

Every slice passes the repository gate (`.claude/skills/verify/SKILL.md`) on its final commit, plus `cargo deny check licenses bans sources`. A new dependency (a Unicode word segmenter or normalizer in S3 if none is present, a chart library in S4) goes to the CTO before it lands, with its license on the `deny.toml` allow list.

Gate mode: every slice runs the full gate. A slice without pages still changes `frontend/` through the regenerated API types.

- **`proptest`, funnel bounds** (S1, S2): over generated histories, every `passthrough_rate` and every share is `null` or between `"0.00"` and `"100.00"`; every bar's `reached` is at most the previous bar's; `null` exactly when the denominator is 0; the organization funnel's `applied` bar equals the cohort size.
- **`proptest`, SimHash and Hamming thresholds** (S3): `d(a, a) = 0`, `d(a, b) = d(b, a)`, `0 ≤ d ≤ 64`; every pair with `d ≤ 3` shares a band, so the indexed search finds it; changing case, whitespace, emails, URLs, and phone numbers leaves the fingerprint unchanged; a pair with `d ≤ 3` from three candidates always forms one cluster, and a pair with `d ≥ 4` and no other edge never does; the same inputs in the same order give the same clusters.
- **Differential test** (S1, S2): generated histories are written to PostgreSQL and folded by `ReferenceNaiveAnalyticsFold`; every metric of every dashboard matches to 2 decimal places, `null` included; failing cases shrink to a minimal history.
- **Cross-tenant `proptest`** (S1 to S3).
- **Performance** (S1, S2), on the pipeline spec's reference dataset (§7.9 there) with a period of 366 days and every unit: each dashboard read p95 ≤ 1,000 ms measured alone; a drill-down page p95 ≤ 300 ms; the board's budgets still met, under the load profile of §7.9 there, while 5 sessions read dashboards in a closed loop (a v1 release criterion, not a condition of S1; see S1 criterion 7).
- **Playwright E2E**, each in `en-US` and `pt-BR`, Light and Dark: **deterministic KPIs and funnel drill-down** (S4, extended by S2); **the spam cluster banner and the bulk review** (S5).

| Slice | `FEATURE_MAP.md` row (Feature) | E2E spec or test command | Gate mode |
| :--- | :--- | :--- | :--- |
| ATS-016 S1 | Analytics engine and dashboard API: `analytics.read`, the dashboard contract, the Executive, Jobs & Funnel Conversion, Sourcing & Channel Attribution, and Talent Pool & Privacy Health dashboards, exact `time_to_hire`, `time_to_fill`, and `stage_passthrough_rate`, drill-down, `ReferenceNaiveAnalyticsFold` | `cargo test -p ats-core -p ats-api` (funnel bounds proptest, PostgreSQL against `ReferenceNaiveAnalyticsFold` to 2 decimals, drill-down totals, masking, cross-tenant proptest, volume scenario) | Full (existing E2E suite) |
| ATS-016 S2 | Interviews & SLA and Offers dashboards, exact `offer_acceptance_rate` with derived expiry, feedback SLA, job board attribution, their drill-down and pages | `cargo test -p ats-core -p ats-api` (differential test over interviews, scorecard statuses, and offers; expiry with the injectable clock; funnel bounds proptest); `frontend/e2e/analytics-dashboards.spec.ts` | Full (UI) |
| ATS-016 S3 | Synthetic detector: SimHash near-duplicate resumes, network and application bursts, suspected spam clusters, the board banner summary, and the one-click bulk review through the pipeline's bulk move, never an automatic rejection | `cargo test -p ats-core -p ats-api -p ats-workers` (SimHash and Hamming threshold proptest, clustering rules, never-auto-reject source test, network bucket canary, review races, erasure) | Full (existing E2E suite) |
| ATS-016 S4 | Dashboard pages: four dashboards (Executive, Jobs & Funnel Conversion, Sourcing & Channel Attribution, Talent Pool & Privacy Health) with filters in the URL, refresh every 60 seconds, accessible charts, and the drill-down modal on every funnel bar | `frontend/e2e/analytics-dashboards.spec.ts` | Full (UI) |
| ATS-016 S5 | Spam review pages: the spam cluster banner on the board, the clusters list, and the cluster page with select, reject selected, and not spam | `frontend/e2e/spam-clusters.spec.ts` | Full (UI) |

## 11. Decisions

### 11.1 Board questions

None. Every acceptance criterion of the epic is in a slice. For the Board's information, reported on the epic issue: the custom report builder and RPO client SLAs (EE), named in the epic's license scope but not in its deliverables or gate, are Phase 2 (§12); "real-time" means live queries on every load and a refresh every 60 seconds, not a push stream (P1); the IP heuristic stores a keyed, per-day digest of the network prefix for 72 hours and never an address (P11), which the ATS-005 and ATS-021 specs did not need.

### 11.2 Architecture decisions for the CTO (ADR)

| ID | Decision needed | What this spec assumes | Tickets it changes |
| :--- | :--- | :--- | :--- |
| A1 | The analytics read path: live SQL at request time on the primary, one `READ ONLY REPEATABLE READ` transaction per request, a statement timeout, the indexes the funnel and the time metrics need on `stage_transitions`, `applications`, `job_openings`, `job_offers`, and `scorecard_submissions` without breaking the pipeline's write budgets, the furthest-position query, the mapping to default keys, and the budgets of §10. | No cache and no materialized view; a statement timeout of 5 seconds; at most one new index per table, measured by the pipeline volume run. | S1, S2 |
| A2 | Decimal arithmetic and `ReferenceNaiveAnalyticsFold`: `numeric` in SQL, the rounding of §6.2 implemented once per side, the JSON decimal string type, where the fold lives (test-only module of `ats-core`, not the `ats-diff-oracle` crate), and how the differential test seeds PostgreSQL. | The fold in `crates/ats-core/src/analytics/reference.rs` behind the crate's testing feature; histories inserted with direct SQL in one test transaction under system access, then read through the same functions the routes call. | S1, S2 |
| A3 | Clustering storage and concurrency: the per-unit advisory lock, the `cluster_open` flag and partial unique index, merges, the 500-member cap and the overflow rule of §8.4, the near-duplicate search over the four bands, and the lock order shared by detection, review, and erasure (§8.1: candidates, applications, clusters, each ascending). | A transaction-level advisory lock keyed on the unit for detection only; band columns indexed with `business_unit_id`. | S3 |
| A4 | The review's bulk move across jobs: one guarded `TenantTx` running the pipeline bulk move once per job, the lock order across all selected candidates and applications (ADR 0008 §3), and the cap of 500 against the bulk move's 100 items. | A multi-job internal entry point of the pipeline's bulk move, taking each item's `from_stage_id` and `expected_revision`, that locks every candidate, then every application, in ascending ID order, then the cluster, then applies the per-job moves, up to 500 items in one transaction (the public route keeps 1 to 100); refusals aggregated. | S3 |
| A5 | The network bucket: the client address source (the same resolution as ATS-005's limits), the prefix lengths, the HMAC input with the organization and unit, `SPAM_NETWORK_KEY` and its rotation, and the 72-hour sweep. | As §8.3. | S3 |
| A6 | An amendment to ATS-005 A1: `intake_network_marks` joins the tables that `PublicIntakeTx` may write, as a child of `application_submissions` deleted with it on every deletion path. | As §5.2 and §8.3. | S3 |

This spec is security-sensitive (a keyed digest derived from client addresses, a bulk rejection path, new tenant tables holding candidate data): its pull request gets the one adversarial pass before any code.

### 11.3 Made in this spec (product)

| ID | Decision |
| :--- | :--- |
| P1 | "Real-time" dashboards read the live tables on every request and refresh every 60 seconds and on focus; there is no cache to go stale and no push stream. |
| P2 | Periods and weeks are in UTC; an organization time zone is Phase 2. |
| P3 | One written definition per metric, the same in SQL and in the reference fold; results rounded once, half away from zero, to 2 decimals; a zero denominator gives `null`, never `0`. |
| P4 | `time_to_hire` runs from the application's creation to its first entry into a `hired` stage. `time_to_fill` runs from the later of the opening's creation and the job's first approval to the opening's fill. |
| P5 | Funnels count by furthest stage reached, by current board order, so a skipped stage counts as passed and every rate is between 0 and 100. Across jobs, custom stages count as the default stage before them. |
| P6 | Offer acceptance counts accepted, declined, and expired offers; withdrawn offers are the team's action and are shown apart. |
| P7 | Dashboards count anonymized candidates and never name them. |
| P8 | No dashboard names an interviewer or a recruiter; per-person reports are Phase 2. |
| P9 | No rejection reasons: no epic records them yet. |
| P10 | The detector never rejects, hides, moves, re-ranks, or emails. Only a person's review rejects, through the same bulk move as the board, with the team's own rejection automations. |
| P11 | No IP address or digest of a full address is stored. The network heuristic keeps a keyed digest of the `/24` or `/48` prefix and the UTC date for 72 hours, under legitimate interest in protecting the intake from abuse. |
| P12 | SimHash reads only PDF and DOCX source text, never OCR text obtained under `ai_scoring` consent, and stores only the 64-bit fingerprint. It is not AI scoring and needs no consent. |
| P13 | A suspected spam cluster is shown in the board banner and the review page only, never on cards, in search, or in ranking, so a suspicion never changes how a candidate is seen before a person looks. |
| P14 | Unconfirmed applications are never clustered: the public intake already holds them, and clustering them could tie a person's real application to a forgery under their address. |
| P15 | Spam clusters are reviewed per cluster, once; a dismissed cluster's members are not suspected again by the same evidence. |

### 11.4 Assumptions on unmerged contracts

| Contract | Delivered by | Used by |
| :--- | :--- | :--- |
| `applications`, `stage_transitions`, `pipeline_stages` with `category`, `default_key`, `position`; the bulk move function, all or nothing, with its locks and `409 stage-conflict` | ATS-004 S1 | S1, S3 |
| The counts-and-statuses repository of `scorecard_submissions` | ATS-004 S3 | S2 |
| The board page | ATS-004 S4 | S5 |
| `job_approvals` with `decision` and `decided_at` | ATS-003 S3 | S1 |
| `applications.source` values `career_site`, `job_board`, `referral`; `application_submissions`, the public intake function, the confirmation that sets `confirmed_at`, and the client address its limits use | ATS-005 S2 | S1 (values only; S1 groups by whatever value is stored), S3 |
| `applications.source_detail` | ATS-005 S3 | S2 |
| `resume_parses.source_text` and `extractor`, `applications.resume_document_id`, `candidate_documents::for_processing` | ATS-006 S1 | S3 |
| `scheduling_links`, `scheduled_events` with `booked_at`, `cancelled_at`, `cancel_reason` | ATS-012 S3 | S2 |
| `job_offers` with `answered_at`, `expires_at`, `decline_reason`, and `offer_approvals`; the `offer-live` guard on the bulk move | ATS-015 S1, S2 | S2, S3 |
| `object_deletions`; the candidate data provider registry | ATS-002 S7 (merged; on `main`) | S1, S3 |

Already on `main`: tenancy, `AuthContext`, `TenantTx` and its guarded form (ATS-001 S8a1, #113), and the cross-tenant proptest harness (ATS-001); `PiiMasker` (ATS-001 S10); candidates, the consent ledger, `privacy_requests`, and `audit_logs` (ATS-002 S2, S3, S6); jobs and openings (ATS-003 S1); ADR 0008 (lock order, claim pattern) and ADR 0009 (live board events).

## 12. Phase 2

Beyond the epic's acceptance criteria; no ticket in this epic.

- **Custom report builder (EE):** user-defined metrics, groupings, and saved reports.
- **RPO client SLAs (EE):** SLA targets per client business unit and client-facing reports.
- Dashboard exports (CSV, PDF), scheduled email reports, and shared links.
- An organization time zone for periods and weeks.
- Interviewer load and per-person feedback reports.
- Rejection reasons and disposition analytics.
- Offer pay analytics with exchange rates.
- Showing spam clusters in the integrity signals panel of ATS-021; signal analytics.
- Bulk cleanup of unconfirmed applications; CAPTCHA and proof-of-work at intake.
- Career site and form conversion analytics (ATS-005 Phase 2).

## 13. Glossary additions

Added to `GLOSSARY.md` by this spec's pull request, in a new "Analytics and spam clusters" section.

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
