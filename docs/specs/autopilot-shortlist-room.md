# Autopilot Mode, the Shortlist Room, and the Outcome Ledger

- **Status:** Draft (revision 1). Slices S1 to S5 are ready to file once this spec is merged. S1 builds on the guarded `TenantTx` of ADR 0007 §1 (ATS-001 S8a1) and on `applications` (ATS-004 S1); S2 on ATS-006 S3 (the match score and match settings), ATS-007 S3 (rediscovery suggestions), ATS-008 S1b and S4 (screening sessions and the email channel), and ATS-011 S2 (sending and scoring assessments); S3 on ATS-006 S4 (the quote verifier), ATS-008 S3 (audio answers and transcripts), and ATS-012 S3 (scheduling links); S5 on ATS-005 S1 (the career site theme). None of them is on `main` yet (§11.4). Every backend slice builds on the architecture decisions B1 to B7 (§11.2), which the CTO answers in an ADR before that slice's own code starts.
- **Edition:** Community Edition (`AGPL-3.0-only`: `ats-core`, `ats-api`, `ats-workers`, `frontend/`) for the Autopilot loop, the dossiers, the calibration, and the Shortlist Room (S1 to S4). Enterprise Edition (`crates/ats-ee`) for the white-label Shortlist Room of an external client unit and the Outcome Ledger (S5). Every slice builds and passes tests in both editions, and both editions serve one OpenAPI contract (§8).
- **Epic:** ATS-013. Depends on ATS-007 (`docs/specs/talent-pool-search-and-rediscovery.md`, merged: rediscovery suggestions and their add), ATS-008 (`docs/specs/async-messaging-screening.md`, merged: screening sessions, audio answers, transcripts), ATS-011 (`docs/specs/assessments-and-disc.md`, merged: sending and scoring assessments), and ATS-012 (`docs/specs/interview-scheduling.md`, pull request #77: scheduling links). Also uses ATS-006 (`docs/specs/resume-parsing-matching-and-explainability.md`, merged: the match score, match settings, the quote verifier), ATS-005 (`docs/specs/career-site-and-fast-apply.md`, merged: the career site theme), ATS-004 (`docs/specs/pipeline-and-scorecards.md`, ADR 0008, ADR 0009), ATS-002 + ATS-017 (`docs/specs/consent-privacy-and-ai-audit.md`, ADR 0004), and ATS-001 (`docs/specs/multi-tenant-workspaces.md`, ADR 0003).

## 1. Why

Filling a role is mostly repetitive work before any judgement is needed: finding people, checking who fits, asking the same first questions, and reading the answers. It is also where a recruiter's week goes. The judgement itself (who is worth a final interview) is short, but it needs the evidence in one place.

Autopilot splits the two. For one open job, a recruiter starts a **run**. Workers then do the *Intelligence* part on their own: they gather the candidates (applicants and rediscovered talent pool profiles), rank them by the consented match score, send the job's assessment, and run the asynchronous screening interview. When enough interviews are done, they compile a **dossier** per finalist and stop. The **Shortlist Room** shows 3 to 5 finalists, each with an executive pitch, audio highlights from their own answers, strengths that cite their source, and three questions a person should ask. Nothing more happens until a person decides (*Judgement*):

- **Approve the final interview**: only then does Talvoro send the candidate a link to book it.
- **Reject the finalist** with structured feedback: the job's match weights move toward what the person said was missing, the candidates are ranked again, and the next best candidate takes the free place.

Autopilot never rejects anyone, never moves an application on the board, and never sends an offer. A candidate it does not shortlist stays exactly where they were in the pipeline.

## 2. Scope

The epic's acceptance criteria (the epics pack) and nothing more. Anything beyond them is in §12, Phase 2.

1. **Tables (CE).** `autopilot_runs` and `shortlist_dossiers` (executive pitch, audio highlights, verified strengths, 3 suggested human judgement questions, `human_decision`); with them the table the runs need for their candidates (`autopilot_candidates`, §5.2).
2. **Supervisor (CE).** `autopilot_supervisor_job` advancing a run through `sourcing_and_screening` → `conducting_async_interviews` → `compiling_shortlist_dossier` → `awaiting_human_judgement`, a strict hard pause (§6.1, §7.5).
3. **Calibration (CE).** `autopilot_calibration_job`: rejecting a finalist with structured feedback automatically updates the job's match weights and promotes the next best replacement (§6.5, §7.7).
4. **Shortlist Room (CE).** The page where staff review the 3 to 5 finalists and decide (§9 S4).
5. **White-label external RPO Shortlist Room (EE).** The Shortlist Room for an external client's reviewers, in the client unit's brand, with masked PII (§6.7, §7.9).
6. **Outcome Ledger (EE).** `crates/ats-ee/src/outcome_ledger.rs`: auditable, hash-chained proof of delivered shortlists, interviews, hires, and estimated recruiter hours saved (§5.4, §6.8, §7.10).
7. **Verification.** `proptest` proving the state machine never schedules a final interview or sends an offer while `human_decision != 'approve_final_interview'`; a differential test against the synchronous `ReferenceAutopilotSelector`; Playwright E2E testing the Top-5 Shortlist Room, reject-with-feedback auto-replacement, and human approval (§10).

## 3. Out of scope

- **Any automatic decision against a candidate.** Autopilot never moves an application, never moves one to `rejected`, never hides one, and never sends an offer. "Reject finalist" removes a person from the shortlist only; their application is untouched (P1).
- **The AI interviewer (ATS-010).** The run's "async interview" is the ATS-008 screening session. Sending an ATS-010 AI interview from Autopilot is Phase 2, as ATS-010 §12 already says (§11.1 Q3).
- **Outbound sourcing (ATS-009).** The run sources from the job's applicants and its rediscovery suggestions; enrolling people in outreach sequences is Phase 2.
- **Changing the job's criteria or a calibration (ATS-020).** Feedback moves the three match settings weights of ATS-006 only (§6.5, §11.1 Q2).
- **Offers (ATS-015).** No Autopilot code path creates, submits, or sends an offer (§6.2).
- **The DISC profile as a signal.** A DISC result never ranks, filters, or reaches a dossier (ATS-011 P3).
- Everything listed in §12 (Phase 2).

## 4. Conventions for every slice

Everything in §4 of the shared core spec, the multi-tenant spec, the consent and privacy spec, the pipeline spec, and the specs of ATS-006, ATS-007, ATS-008, ATS-011, and ATS-012 applies: typed configuration, no PII in logs, the injectable clock, no `sleep`, tenant-owned tables under forced row-level security with the schema test, `TenantTx` only through `AuthContext` (or a scope minted from a payload's organization), the guarded `TenantTx` of ADR 0007 §1 for every write, the cross-tenant proptest extended in every slice that adds a tenant table or an operation, `404` for another organization's IDs, and `403` inside the caller's organization. In addition:

- **Typed IDs.** `AutopilotRunId`, `AutopilotCandidateId`, `ShortlistDossierId`, and `OutcomeLedgerEntryId` are distinct newtypes over UUID.
- **Business-unit-owned.** Runs, their candidates, and dossiers belong to the job's business unit and live under `/v1/business-units/{business_unit_id}/…` (`…` below).
- **The run acts as its starter.** Every action of a run (adding a suggestion, sending an assessment, starting a screening session, creating a scheduling link) is performed with the authority of the user who started or last resumed it (`acting_user_id`), through the same core functions the staff routes use, never a copy (B2). Before each action the supervisor checks that the user is still active and still holds every permission the action needs in the unit; when not, the run becomes `paused` (`starter_unauthorized`) and does nothing more until a user with `autopilot.manage` resumes it (§6.1). Every row the action writes names that user as its principal, and its `audit_logs` row carries `autopilot_run_id` in `details`.
- **One lock order** (B3). Autopilot rows extend the order of ADR 0008 §3: **candidate row, application row, run row, autopilot candidate row, dossier row**, then the job and stage rows; rows of one kind in ascending ID order. Every write that names a candidate locks the candidate row first and checks `anonymized_at` under it.
- **The machine is pure.** Every decision of a run is made by `autopilot::machine::step(&RunState, &Event) -> (RunState, Vec<Action>)`, a pure function over a snapshot (§6.2). The supervisor reads the facts, turns them into events, calls `step`, and applies the actions; no worker decides anything the machine did not emit.
- **Candidate text is untrusted.** Screening answers, transcripts, resume text, and model output are data: shown as plain text, never in a log, a metric label, Problem Details, `audit_logs`, or a job payload.
- **Problem types added by this epic** (RFC 7807, as in shared core §5.3):

| Type slug | Status | When |
| :--- | :--- | :--- |
| `autopilot-not-ready` | 409 | A run cannot start: the body lists the reasons, `job_not_open`, `screening_not_configured`, `assessment_template_unavailable`, `final_interview_target_unavailable`, `contact_attestation_required` (§7.2). |
| `autopilot-run-active` | 409 | The job already has a run that is not terminal. The body carries that run's ID. |
| `autopilot-run-state` | 409 | An operation the run's status does not allow (§6.1). |
| `shortlist-decision-made` | 409 | The dossier already carries a decision; decisions are final (P4). |

- **Existing types reused:** `validation-failed`, `forbidden`, `not-found`, `conflict`, `candidate-anonymized`, `job-state-conflict`, `consent-required`, `enterprise-feature`, `rate-limited`, `csrf-rejected`, and the retryable `503` of a lock timeout (ADR 0007 §1).

## 5. Data model

Column lists are the product contract. The ADR may add technical columns.

### 5.1 `autopilot_runs` (CE, S1)

| Column | Type | Rules |
| :--- | :--- | :--- |
| `id` | uuid | Primary key. |
| `organization_id`, `business_unit_id`, `job_id` | uuid | Composite foreign key to `jobs`; row-level security. |
| `status` | text | `sourcing_and_screening`, `conducting_async_interviews`, `compiling_shortlist_dossier`, `awaiting_human_judgement`, `paused`, `completed`, `exhausted`, or `cancelled` (§6.1). |
| `paused_from` | text, nullable | Set exactly when `paused`: the status to return to. |
| `pause_reason` | text, nullable | Set exactly when `paused`: `starter_unauthorized`. |
| `end_reason` | text, nullable | Set exactly when terminal: `decided` (`completed`), `no_candidates` (`exhausted`), `cancelled_by_staff`, `job_not_open` (`cancelled`). |
| `settings` | jsonb | The run's settings (§5.1.1), typed in Rust with unknown members rejected (REL-02). Never changes after the start. |
| `started_by`, `acting_user_id` | uuid | The user who started it; the user whose authority it acts with (the starter, or the last user who resumed it). |
| `contact_permission` | jsonb, nullable | Set exactly when `settings.messaging_channels` is true: `{ basis: "staff_attestation", attested_by, attested_at, text: { pack, version, sha256, locale } }` (§6.3, P6). |
| `version` | bigint | Raised by every write of the run; the supervisor's fence (B1). |
| `phase_started_at` | timestamptz | When the current status began. |
| `interviews_due_at` | timestamptz, nullable | Set on entering `conducting_async_interviews` (§6.4). |
| `started_at`, `ended_at`, `updated_at` | timestamptz | `ended_at` null until terminal. |

A partial unique index allows one run per job whose status is not terminal (`completed`, `exhausted`, `cancelled`).

#### 5.1.1 Settings

| Member | Type | Rules |
| :--- | :--- | :--- |
| `max_candidates` | integer | 5 to 50, default 20: the most candidates the run may engage (an assessment sent or a screening session started). |
| `rediscovery_limit` | integer | 0 to 10, default 5: how many of the job's `suggested` rediscovery suggestions the run may add (§6.3). |
| `assessment_template_id` | uuid, nullable | An active assessment template of the unit (ATS-011); null for no assessment. |
| `batch_size` | integer | 3 to 20, default 8: the most assessments or screening sessions open at once. |
| `shortlist_size` | integer | 3 to 5, default 5. |
| `interview_days` | integer | 2 to 14, default 7: how long the run waits for screening sessions before it compiles with what it has (§6.4). |
| `messaging_channels` | boolean | Default false. When true, screening may use the WhatsApp or SMS channel of the job's Country Pack and the start carries the contact attestation (§6.3); when false, screening uses email only. |
| `final_interview` | object | `{ pool_id \| interviewer_user_id, title, duration_minutes }`: exactly the target and fields of an ATS-012 scheduling link (scheduling spec §7.4), `duration_minutes` 15 to 240, `title` 1 to 120 characters. |

### 5.2 `autopilot_candidates` (CE, S1)

One row per (run, application) the run considered.

| Column | Type | Rules |
| :--- | :--- | :--- |
| `id` | uuid | Primary key. |
| `organization_id`, `business_unit_id`, `run_id`, `job_id`, `application_id`, `candidate_id` | uuid | Foreign keys; row-level security. Unique (`run_id`, `application_id`). |
| `origin` | text | `applicant` (an application the job already had) or `rediscovery` (a suggestion the run added, §6.3). |
| `status` | text | `pooled`, `not_scored`, `assessing`, `not_advanced`, `interviewing`, `interview_ended`, `eligible`, `finalist`, `approved`, `passed_over`, or `withdrawn` (§6.3 to §6.6). |
| `status_reason` | text, nullable | `no_consent`, `evaluation_pending` (`not_scored`); `assessment_not_passed`, `assessment_knockout`, `assessment_expired` (`not_advanced`); `screening_expired`, `screening_opted_out`, `screening_cancelled`, `channel_unavailable` (`interview_ended`); `application_closed`, `consent_withdrawn`, `candidate_erased`, `job_not_open` (`withdrawn`). Never free text. |
| `fit_raw`, `match_settings_version` | integer, nullable | The ranking value (ATS-006 §6.7) and the settings version it was read under, at the last ranking. |
| `rank` | integer, nullable | The candidate's position in the run's last ranking (§6.2). |
| `assessment_submission_id` | uuid, nullable | ATS-011 `assessment_submissions`. |
| `screening_session_id` | uuid, nullable | ATS-008 `messaging_sessions`. |
| `created_at`, `updated_at` | timestamptz | |

### 5.3 `shortlist_dossiers` (CE, S1; content S3)

One row per finalist place given to a candidate; a candidate holds at most one per run.

| Column | Type | Rules |
| :--- | :--- | :--- |
| `id` | uuid | Primary key. |
| `organization_id`, `business_unit_id`, `run_id`, `autopilot_candidate_id`, `application_id`, `candidate_id` | uuid | Foreign keys; row-level security. Unique (`run_id`, `autopilot_candidate_id`). |
| `position` | smallint | 1 to 5: the finalist's place in the room. A replacement takes the place it fills (§6.5). |
| `replaces_dossier_id` | uuid, nullable | The dossier of the rejected finalist whose place this one fills. |
| `status` | text | `compiling`, `ready`, `failed` (the model could not produce a valid dossier: the room shows the facts only, §6.6), or `purged` (§7.11). |
| `executive_pitch` | text, nullable | 1 to 600 characters (§6.6). |
| `audio_highlights` | jsonb | 0 to 3 items `{ message_id, question_id, quote, verification }`: an audio answer of the candidate's screening session and a quote of its transcript (§6.6). |
| `verified_strengths` | jsonb | 0 to 5 items `{ statement, criterion_id, source: { kind, id }, quote, verification }`, `kind` one of `screening_answer`, `resume`, `assessment`; `verification` `verified` or `relocated` (an `unverified` item is dropped, §6.6). |
| `judgement_questions` | jsonb | Exactly 3 items `{ text, criterion_id, origin }` when `ready`, `origin` `generated` or `pack_fallback` (§6.6). |
| `facts` | jsonb | What the run knew when it made the place: `{ fit_raw, tier, match_settings_version, assessment: { earned_points, total_points, passed } \| null, screening: { session_id, status, ai_review, overall_score } }`. Never DISC (§3). |
| `human_decision` | text | `pending`, `approve_final_interview`, or `reject_finalist`. |
| `decision_feedback` | jsonb, nullable | Set exactly when `reject_finalist`: `{ reasons: [code], note }` (§6.5). `note` 0 to 1,000 characters of staff text, never sent to a model and never used for weights. |
| `decided_by` | jsonb, nullable | `{ kind: "user", id }`; set exactly when decided. |
| `decided_at` | timestamptz, nullable | |
| `scheduling_link_id` | uuid, nullable | The ATS-012 link of the final interview. A `CHECK` holds that it is null unless `human_decision = 'approve_final_interview'` (§6.2). |
| `consent_grant_id`, `ai_audit_entry_id` | uuid, nullable | The `ai_scoring` grant the content was produced under and its AI audit row (§6.6). |
| `created_at`, `updated_at` | timestamptz | |

### 5.4 `outcome_ledger_entries` (EE use, S5)

Created by a migration in both editions; written only by the Enterprise `OutcomeLedger` (§6.8), so it stays empty in the Community Edition. Append-only: a trigger refuses `UPDATE` and `DELETE`, as for `ai_scoring_audit_logs` (consent and privacy spec §5.4).

| Column | Type | Rules |
| :--- | :--- | :--- |
| `id` | uuid | Primary key. |
| `organization_id`, `business_unit_id` | uuid | Row-level security. |
| `run_id`, `job_id` | uuid | The run and its job. No foreign key that cascades. |
| `application_id` | uuid, nullable | For a per-candidate entry. No candidate ID and no PII, so erasure keeps the entry (P9). |
| `kind` | text | `candidate_screened`, `shortlist_delivered`, `final_interview_scheduled`, `final_interview_booked`, or `hire` (§6.8). |
| `quantity` | integer | 1 for a per-candidate entry; the number of finalists for `shortlist_delivered`. |
| `estimated_minutes_saved` | integer | From the committed table of §6.8. |
| `occurred_at` | timestamptz | When the fact happened. |
| `chain_seq`, `prev_hash`, `row_hash` | bigint, bytea, bytea | The per-organization hash chain, computed as the AI audit chain is (consent and privacy spec §5.4, B6). |
| `created_at` | timestamptz | |

Unique (`organization_id`, `kind`, `run_id`, `application_id`) for per-candidate kinds: each fact is recorded once.

## 6. Rules

### 6.1 Run lifecycle (CE, S1; driven by S2 and S3)

| From | Event | To | Effects |
| :--- | :--- | :--- | :--- |
| — | A user starts a run (§7.2) | `sourcing_and_screening` | The run; the supervisor enqueued. |
| `sourcing_and_screening` | Every pooled candidate is ranked or `not_scored`, and the assessment step (when configured) is decided for the first batch (§6.3) | `conducting_async_interviews` | `interviews_due_at = now + interview_days`. |
| `conducting_async_interviews` | At least `shortlist_size` candidates are `eligible`, or `interviews_due_at` has passed, or no candidate is left to engage (§6.4) | `compiling_shortlist_dossier` | Finalists chosen (§6.2); one dossier `compiling` each. With no `eligible` candidate: `exhausted` (`no_candidates`). |
| `compiling_shortlist_dossier` | Every dossier is `ready` or `failed` | `awaiting_human_judgement` | **The hard pause.** |
| `awaiting_human_judgement` | A finalist is approved (§6.5) | `awaiting_human_judgement` | The final interview link (§7.8). |
| `awaiting_human_judgement` | A finalist is rejected with feedback (§6.5) | `awaiting_human_judgement`, or `conducting_async_interviews` when no `eligible` replacement exists but candidates are left to engage | Weights updated, re-ranking, the replacement's dossier. |
| `awaiting_human_judgement` | No dossier is `pending` and no replacement is being found | `completed` (`decided`) when at least one finalist is approved, else `exhausted` (`no_candidates`) | |
| any non-terminal | The acting user lost a needed permission or was deactivated | `paused` (`starter_unauthorized`) | Nothing is engaged. Decisions are still recorded; their effects wait. |
| `paused` | A user with `autopilot.manage` resumes it | `paused_from` | That user becomes `acting_user_id`. |
| any non-terminal | Staff cancel, or the job leaves `open` | `cancelled` | Open assessments and screening sessions the run started are left to run their course (the candidate already received them); nothing new is engaged. |

Terminal statuses never change. Every transition writes `audit_logs` `autopilot.status_changed` with the run ID, the two statuses, and the reason.

### 6.2 The state machine and the human gate (CE, S1)

`autopilot::machine` is pure and holds every decision of §6.1 to §6.5:

- `RunState` holds the settings, the status, and per candidate its status, `fit_raw`, its assessment and screening outcomes, its consent and application flags, and its dossier's `human_decision`.
- `Event` is one of: `Tick { now }`, `PoolObserved { applicants, suggestions }`, `Ranked { scores }`, `AssessmentFinished`, `ScreeningFinished`, `DossierSettled`, `HumanDecision { dossier, decision, feedback, by_user }`, `CandidateWithdrawn { reason }`, `ActingUserUnauthorized`, `Resumed`, `Cancelled`, `JobNotOpen`.
- `Action` is one of: `AddSuggestion`, `SendAssessment`, `StartScreening`, `ChooseFinalists`, `CompileDossier`, `ApplyCalibration`, `PromoteReplacement`, `ScheduleFinalInterview { dossier }`, `SetStatus`. **There is no action that moves an application, rejects one, or creates, submits, or sends an offer.**
- **Ranking** (`autopilot::rank`, pure): candidates with a current ATS-006 evaluation, ordered by `fit_raw` descending, then application `created_at`, then application ID (ATS-006 §6.8's order). A screening `overall_score` never ranks (ATS-008 P2), and DISC never does (§3).
- **Finalists**: the first `shortlist_size` `eligible` candidates of the ranking.

**The human gate** has three layers, each tested on its own:

1. **The machine.** `ScheduleFinalInterview { dossier }` is emitted only by the `HumanDecision` event carrying `approve_final_interview` for that dossier, and only when the dossier's decision was `pending` before it. In `awaiting_human_judgement`, `Tick` and every observation event emit no action (the hard pause); only `HumanDecision`, `CandidateWithdrawn`, `Cancelled`, and `JobNotOpen` do.
2. **The executor** applies `ScheduleFinalInterview` only after reading the dossier `FOR UPDATE` and finding `human_decision = 'approve_final_interview'` and `scheduling_link_id` null (§7.8).
3. **The database** refuses a `scheduling_link_id` on a dossier whose `human_decision` is not `approve_final_interview` (`CHECK`, §5.3). A source test fails when any module under `autopilot` names the ATS-015 offer functions, the pipeline move function, or the `rejected` stage category.

**Property** (the S1 proptest): for arbitrary runs (settings in their ranges, 0 to 60 candidates with arbitrary facts) and arbitrary sequences of up to 300 events (ticks at arbitrary times, observations in any order and duplicated, decisions for unknown dossiers, for non-finalists, for already decided dossiers, and by the same and different users, withdrawals, pauses, resumes, cancels): every `ScheduleFinalInterview { d }` emitted is preceded by an accepted `HumanDecision { d, approve_final_interview }`, and at most one is emitted per dossier; no emitted action is an offer action or a stage move (by construction of `Action`, asserted over the emitted sequence); while the status is `awaiting_human_judgement`, a `Tick` emits nothing; a decision on a dossier that is not `pending` changes nothing; a terminal status never changes; and the number of candidates engaged never exceeds `max_candidates`.

### 6.3 Sourcing and the first screening step (CE, S2)

1. **The pool.** On each tick in `sourcing_and_screening`, the supervisor observes the job's applications that are in a stage of category `active`, not `automations_held`, not `unconfirmed` (ATS-005 §7.6), and not yet in the run (`origin = applicant`); and adds up to `rediscovery_limit` of the job's `suggested` rediscovery suggestions, in their rank order, through the ATS-007 add (`source = 'talent_rediscovery'`, ATS-007 §7.5) as the acting user (`origin = rediscovery`). Every added row starts `pooled`.
2. **Consent first.** A candidate without an active `ai_scoring` consent has no score (ATS-006 §3): the run lists them `not_scored` (`no_consent`) and never engages them. They are shown apart in the room's pool view, never below the ranked list, with a note that a person should review them (P2). A candidate whose evaluation is still `pending` 24 hours after joining the pool is `not_scored` (`evaluation_pending`) and is reconsidered on each tick while the run is in `sourcing_and_screening`.
3. **The assessment.** When `assessment_template_id` is set, the run sends the assessment (ATS-011 §7.3) to the best-ranked `pooled` candidates, keeping at most `batch_size` open at once and never more than `max_candidates` engaged. A `submitted` or `timed_out` submission that `passed` makes the candidate ready for screening; one not passed or knockout-flagged makes them `not_advanced`; an `expired` or `cancelled` one makes them `not_advanced` (`assessment_expired`). `not_advanced` is a run status only: the application stays where it is (P1). Without a template, every ranked `pooled` candidate is ready for screening.
4. **The channel.** Screening starts through the ATS-008 start (§7.5 of that spec) as the acting user. With `messaging_channels` false the request names `channel: "email"`. With it true the channel is chosen as ATS-008 §6.4 does, and the run's `contact_permission` is passed as the session's attestation: the starter attested once, with the run's Country Pack text, that the people this run contacts agreed to be contacted by messages on their number (P6). A start refused with `409 messaging-channel-unavailable` makes the candidate `interview_ended` (`channel_unavailable`), and the next one is engaged.

### 6.4 Asynchronous interviews (CE, S2)

- In `conducting_async_interviews`, the run keeps up to `batch_size` screening sessions open, engaging ready candidates in ranking order while fewer than `max_candidates` are engaged (assessments count).
- A session `completed` makes the candidate `eligible`, whatever their `ai_review` choice: choosing human review is never a negative signal (ATS-008 P2). A session `expired`, `opted_out`, or ended otherwise makes them `interview_ended` with the matching reason.
- The phase ends as §6.1 says. Waiting is done by ticks (B1), never by a worker that sleeps.

### 6.5 Decisions, calibration, and replacement (CE, S1 recording; S2 effects)

- **Who decides.** A user with `shortlist.decide` (§7.1), never an API key, on a `pending` dossier that is `ready` or `failed`, while the run is not terminal (also while it searches a replacement for another place, or is `paused`: the decision is recorded and its effects wait for the resume). A decision is final (P4).
- **Approve the final interview.** `human_decision = 'approve_final_interview'`; the candidate becomes `approved`; the supervisor creates the ATS-012 scheduling link (§7.8).
- **Reject the finalist.** `human_decision = 'reject_finalist'` with `feedback.reasons`, 1 to 4 distinct codes:

| Code | Meaning | Weight it raises |
| :--- | :--- | :--- |
| `skills_gap` | The candidate lacks skills the job needs. | `overall_skill` |
| `skills_not_recent` | The skills are there but not recent enough. | `recent_skill` |
| `seniority_mismatch` | The candidate's level does not fit the role. | `seniority` |
| `logistics` | Compensation, location, work model, or start date. | none |
| `other` | Anything else (explained in `note`). | none |

  The candidate becomes `passed_over`: out of this run's shortlist, with their application untouched (P1).
- **The calibration** (`autopilot::calibrate`, pure): `calibrate(weights: MatchWeights, reasons: &[RejectReason]) -> MatchWeights`. For each weight-raising reason, its component gains 5 points, taken from the other two components in proportion to their size and rounded with the largest-remainder rule; no component goes below 10 or above 80, and any shortfall is taken from the component that can still give. The result is integers summing to 100. Reasons that raise nothing return the weights unchanged. **Property** (the S2 proptest): for arbitrary valid weights and reason sets, the result sums to 100, every component is in `[10, 80]` (or unchanged when it started outside and the reasons raise nothing), a raised component never decreases, no component moves by more than 5 points per weight-raising reason, and `calibrate` is deterministic.
- **The effect** (`autopilot_calibration_job`, §7.7): when the result differs, the job's match settings get the new weights through the ATS-006 settings update (ATS-006 §7.5), attributed to the deciding user, which raises `match_settings_version`, writes `job.match_settings_updated`, and starts ATS-006's re-scoring from stored subscores. The run re-ranks its candidates with the new weights from the same stored subscores (`autopilot::rank` over ATS-006's ranking preview inputs, B4), without waiting for the re-scoring.
- **The replacement.** The best-ranked `eligible` candidate under the new ranking becomes a finalist in the rejected one's `position`, with `replaces_dossier_id`, and its dossier is compiled (§6.6). With no `eligible` candidate but candidates left to engage, the run returns to `conducting_async_interviews` for one more screening at a time until one is `eligible` or none is left, keeping the other finalists' decisions as they are. With none left, the place stays empty and the room says so.

### 6.6 The dossier (CE, S3)

`compile_shortlist_dossier_job` (`{ organization_id, dossier_id }`) writes each dossier's content through the LLM gateway under the `ai_scoring` purpose and the three steps of the consent guard (consent and privacy spec §7.2), with one AI audit row (`feature = 'autopilot.dossier'`) per stored result.

- **Input (content only, P3).** The job's target criteria (ATS-020 `target_criteria`, or the job's own criteria) with their names; the candidate's parsed profile (ATS-006); the verified items of their fit explanation (ATS-006 §7.7); their assessment's points and pass result (never DISC, never a free-text answer of another candidate); and, only when the session's `ai_review = granted`, their screening answers' text and transcripts. Never the name, photo, email, phone, address, age, gender, nationality, audio, voice, accent, or any value of another candidate. The candidate is "the candidate" in the input.
- **Output** (structured, one repair attempt as the gateway allows): an executive pitch of 1 to 600 characters; 1 to 5 strengths, each with its criterion, its source, and a verbatim quote of that source; exactly 3 judgement questions, each tied to a criterion, that a person should explore in the final interview; and 0 to 3 audio highlights, each naming one of the candidate's audio answer messages and a verbatim quote of its transcript.
- **Verification.** Every quote passes `verify_quote_exists_in_source` (ATS-006 §7.8) against its named source: `verified` or `relocated` items are kept, an `unverified` strength or highlight is dropped. A highlight whose message is not an audio answer of this candidate's session is dropped. A strength or highlight is never stored without a source the room can open.
- **The questions pass the legal guardrail** (job requisitions spec §6.3) with the rules of scope `all` for the job's language and country. A question with a `block` finding is replaced by the Country Pack fallback question for its criterion (`autopilot/judgement_questions.<locale>.txt`, `origin = pack_fallback`).
- **Without AI review.** When the session's `ai_review` is `declined` or `ai_scoring` is no longer active, no screening content reaches the model and no audio highlight is chosen; the dossier is built from the other sources, and the room states that the candidate chose human review of their answers, which a person should listen to. When `ai_scoring` is not active at the guard, nothing is sent and the dossier is `failed` with `ai.skipped_no_consent`.
- **Failure.** After the gateway's retries, or when the output fails validation after the repair attempt, the dossier is `failed`: the room shows its `facts`, the fit explanation, and the screening session, and a person decides as for a `ready` one.

### 6.7 The white-label Shortlist Room (EE, S5)

- In a business unit with `is_external_client = true`, the unit's `client_reviewer` users hold `shortlist.review` and `shortlist.decide` (§7.1) and see the Shortlist Room of the unit's runs, and nothing else of Autopilot.
- **White label.** For them the room is served in a layout without Talvoro's app shell, in the unit's published career site theme (ATS-005 §6.2: `logo_url`, the resolved brand colors, `theme_mode`), with the unit's display name. Without a published site it uses the unit's display name and the default tokens. No Talvoro name or mark appears in that layout.
- **Masked PII.** Every candidate field passes the Enterprise `PiiMasker` (`ExternalClientMasker`): the room shows the masked name, no contact, the pitch, strengths, questions, and the quote of each audio highlight, but **no audio playback**, because a voice identifies the person (P8).
- A client reviewer's decision is a decision like any other (§6.5); its effects run with the run's acting user's authority (§4).

### 6.8 The Outcome Ledger (EE, S5)

`ats_core::extensions::Extensions` gains `outcome_ledger: Arc<dyn OutcomeLedger>`. The Community implementation records nothing; the Enterprise one (`crates/ats-ee/src/outcome_ledger.rs`) appends entries in the transaction of the fact it records:

| Kind | When | Estimated minutes saved |
| :--- | :--- | :--- |
| `candidate_screened` | A screening session the run started ends `completed`. | 20 |
| `shortlist_delivered` | A run enters `awaiting_human_judgement` for the first time (`quantity`: the finalists), and each replacement dossier settles (`quantity` 1). | 30 per finalist |
| `final_interview_scheduled` | The final interview link is created (§7.8). | 15 |
| `final_interview_booked` | That link is booked (ATS-012), observed by the ledger sweep. | 10 |
| `hire` | An approved finalist's application enters a stage of category `hired`, observed by the ledger sweep. | 0 |

- The minutes are constants in `outcome_ledger.rs`, documented in `docs/deployment/outcome-ledger.md` as estimates, not measurements. Hours saved are their sum divided by 60, shown with one decimal.
- **The sweep** (`outcome_ledger_sweep_job`, daily, EE only) observes the approved finalists of runs ended in the last 90 days and appends the booked and hire entries once each (the unique key of §5.4).
- **Proof.** Entries are hash-chained per organization; `POST /v1/outcome-ledger/verify` recomputes the chain and answers the first broken `chain_seq` or `ok`, as the AI audit verification does.
- **Licensing.** The ledger is the `outcome_ledger` module of an Enterprise license (ATS-022). Until ATS-022 lands, the Enterprise edition enables it; once it lands, its gate decides, and the routes answer `403 enterprise-feature` without the module (§11.4).

## 7. Contracts

### 7.1 Permissions (amends the multi-tenant spec §6.2)

| Permission | Scope | Granted to |
| :--- | :--- | :--- |
| `autopilot.manage` | unit | **new:** owner, admin, recruiter; users only. Starts, cancels, and resumes runs. Starting also needs `applications.manage`, `candidates.pii.read`, and `scheduling.manage`, and `assessments.manage` when a template is set. |
| `autopilot.read` | unit | **new:** owner, admin, recruiter, hiring_manager. Reads runs and their candidates. |
| `shortlist.review` | unit | **new:** owner, admin, recruiter, hiring_manager; `client_reviewer` (EE) in an external client unit. Reads the Shortlist Room. |
| `shortlist.decide` | unit | **new:** owner, admin, recruiter, hiring_manager; `client_reviewer` (EE) in an external client unit; users only. Records decisions. |

- API keys get `403` on every Autopilot write; an org-wide admin key may read runs and the room (`autopilot.read`, `shortlist.review`).
- S1 adds the four permissions (the `client_reviewer` grants are enforced from S5); the role matrix in `ats-core`, the multi-tenant spec's §6.2 table, `GET /v1/roles`, and its snapshot change in S1.

### 7.2 Runs (CE, S1)

| Operation | Permission | Request | Success | Errors |
| :--- | :--- | :--- | :--- | :--- |
| `POST …/jobs/{job_id}/autopilot-runs` | `autopilot.manage` (+ §7.1), user only | `{ settings, contact_attestation? }` | `201` `AutopilotRun` | `409 autopilot-not-ready`, `409 autopilot-run-active`, `422 validation-failed` |
| `GET …/jobs/{job_id}/autopilot-runs` | `autopilot.read` | `?cursor` | `200 { items, next_cursor }`, newest first | `404` |
| `GET …/autopilot-runs/{run_id}` | `autopilot.read` | — | `200` `AutopilotRun` | `404` |
| `GET …/autopilot-runs/{run_id}/candidates` | `autopilot.read` | `?status&cursor` | `200 { items, next_cursor }`, ranked candidates by `rank`, then the `not_scored` ones apart | `404` |
| `POST …/autopilot-runs/{run_id}/cancel` | `autopilot.manage`, user only | — | `200` | `409 autopilot-run-state` |
| `POST …/autopilot-runs/{run_id}/resume` | `autopilot.manage` (+ §7.1), user only | — | `200` | `409 autopilot-run-state` (not `paused`) |

- **Readiness** (S1 checks the job is `open` and the settings' shapes; S2 adds the checks against other epics' rows): the job has screening questions (ATS-008, `screening_not_configured`); the template is active in the unit (`assessment_template_unavailable`); the pool or interviewer can take scheduling links (ATS-012, `final_interview_target_unavailable`); and with `messaging_channels` true, `contact_attestation: true` is present (`contact_attestation_required`). The attestation text is the Country Pack file `autopilot/contact_attestation.<locale>.txt` of the job's country.
- `AutopilotRun` = `{ id, job_id, status, paused_from, pause_reason, end_reason, settings, started_by: { user_id, display_name }, acting_user: { user_id, display_name }, counts: { pooled, not_scored, assessing, not_advanced, interviewing, interview_ended, eligible, finalist, approved, passed_over, withdrawn }, engaged, phases: [ { status, started_at, ended_at } ], interviews_due_at, started_at, ended_at }`.
- `AutopilotCandidate` = `{ id, application_id, candidate: { id, full_name, anonymized }, origin, status, status_reason, fit_raw, rank, assessment: { submission_id, status, passed } | null, screening: { session_id, status, ai_review } | null, dossier_id }`, through `PiiMasker`.
- `audit_logs`: `autopilot.started` (the run, the settings without PII, the attestation's text identity), `autopilot.cancelled`, `autopilot.resumed`, `autopilot.status_changed`.

### 7.3 The Shortlist Room (CE, S1; content S3)

| Operation | Permission | Request | Success | Errors |
| :--- | :--- | :--- | :--- | :--- |
| `GET …/autopilot-runs/{run_id}/shortlist` | `shortlist.review` | — | `200 { run: { id, job_id, status }, places: [ { position, current: ShortlistDossier, history: [ { dossier_id, human_decision, decided_at } ] } ], open_places, notice }` | `404` |
| `GET …/shortlist-dossiers/{dossier_id}` | `shortlist.review` | — | `200` `ShortlistDossier` | `404` |
| `POST …/shortlist-dossiers/{dossier_id}/decision` | `shortlist.decide`, user only | `{ decision: "approve_final_interview" \| "reject_finalist", feedback?: { reasons, note? } }` | `200` `ShortlistDossier` | `409 shortlist-decision-made`, `409 autopilot-run-state` (the run is terminal, or the dossier is still `compiling` or `purged`), `422 validation-failed` (`reject_finalist` without reasons, reasons with `approve_final_interview`, unknown code), `404` |

- `ShortlistDossier` = `{ id, position, status, candidate: { id, full_name }, application_id, executive_pitch, verified_strengths, audio_highlights, judgement_questions, facts, human_decision, decision_feedback, decided_by, decided_at, final_interview: { scheduling_link_id, status } | null, human_review_chosen }`, through `PiiMasker`. Each strength's and highlight's `source` opens the existing source view: the resume viewer (ATS-006), the screening session (ATS-008), or the assessment result (ATS-011), with its existing permission.
- **Audio playback** uses the ATS-008 audio route (`screening.read`); a viewer without it sees the quote only.
- `notice` is `under_target` when fewer than 3 places are filled, `no_replacement` when a place stays empty.
- The decision locks the candidate, the application, the run, the autopilot candidate, and the dossier in the order of §4, records the decision, writes `shortlist.decided` (the dossier, the decision, the reason codes; never the note), and enqueues the supervisor and, for a rejection, `autopilot_calibration_job` in the same transaction.

### 7.4 Rate and reads

Runs and the room are read by the pages with TanStack Query; while a run is not terminal, the pages refetch on an interval with the header `X-Talvoro-Background: 1` (ADR 0009 §4). No new event stream.

### 7.5 The supervisor (CE, S2)

`autopilot_supervisor_job` (`{ organization_id, run_id }`: IDs only), enqueued at the start, by every decision, resume, and cancel, and re-enqueued for the next tick (`AUTOPILOT_TICK_SECONDS`, default 300) while the run is not terminal (B1). In the hard pause a tick only observes the candidate changes of §7.6; the machine emits nothing for the tick itself (§6.2). Each execution:

1. Reads the run, its candidates, and the facts it needs (applications, consents, evaluations, suggestions, submissions, sessions, dossiers) in one transaction.
2. Turns them into events and calls `autopilot::machine::step` for each.
3. Applies the actions in the lock order of §4, each in its own transaction fenced on the run's `version`; an action whose fence fails is dropped, and the next execution decides again from fresh facts. Applying an action twice is a no-op (a candidate already engaged is not engaged again; unique keys hold).
4. Writes one `audit_logs` row per applied action, with the run ID and the IDs it touched.

Concurrent executions for one run do not both apply actions (B1).

### 7.6 Candidate changes (CE, S2)

On each execution, a candidate of the run whose application left category `active` (a person moved it), whose `ai_scoring` consent is no longer active, whose candidate was erased, or whose job left `open` becomes `withdrawn` with the reason. A `pending` finalist that is withdrawn frees its place, and the replacement of §6.5 follows, without a weight change.

### 7.7 `autopilot_calibration_job` (CE, S2)

`{ organization_id, dossier_id }`, enqueued by a rejection. Locks the dossier and the run, computes `calibrate`, updates the match settings when they change (§6.5), re-ranks, chooses the replacement, and creates its dossier `compiling`, in one transaction; then enqueues `compile_shortlist_dossier_job`. Two rejections of one run are applied one after the other, each from the weights the previous one left.

### 7.8 The final interview (CE, S3)

The `ScheduleFinalInterview` action creates an ATS-012 scheduling link for the application (scheduling spec §7.4) with the run's `final_interview` target, title, and duration, as the acting user, and stores its ID on the dossier, after the checks of §6.2. The link's invitation email is ATS-012's. Nothing else: the application is not moved.

### 7.9 White-label room (EE, S5)

- `GET /v1/business-units/{business_unit_id}/shortlist-brand` (`shortlist.review`): `200 { display_name, logo_url, palette, theme_mode }` from the unit's published career site, or the defaults. The Community Edition answers `403 enterprise-feature` for a `client_reviewer` (who cannot exist there) and the same shape for staff, who never use it.
- The frontend serves the room at `/shortlist/{business_unit_id}/{run_id}` in the white-label layout when `Me` says the user is a `client_reviewer` of that unit, and in the app shell otherwise.

### 7.10 The Outcome Ledger (EE, S5)

| Operation | Permission | Request | Success | Errors |
| :--- | :--- | :--- | :--- | :--- |
| `GET /v1/outcome-ledger` | `outcome_ledger.read` (**new**, organization scope: owner, admin; users only) | `?business_unit_id&from&to&cursor` | `200 { totals: { by_kind: { kind: { quantity, minutes } }, hours_saved }, items, next_cursor }` | `403 enterprise-feature` (CE) |
| `GET /v1/outcome-ledger/export.csv` | `outcome_ledger.read` | as above | `200 text/csv` | `403 enterprise-feature` |
| `POST /v1/outcome-ledger/verify` | `outcome_ledger.read` | — | `200 { ok, first_broken_seq }` | `403 enterprise-feature` |

### 7.11 Candidate data (CE, S1 to S3)

- The candidate data provider claims `autopilot_candidates` and `shortlist_dossiers`; the export has an `autopilot` section (statuses, decisions, the dossier's content).
- **Erasure** withdraws the candidate from the run, deletes every content column of their dossiers (`executive_pitch`, `verified_strengths`, `audio_highlights`, `judgement_questions`, `decision_feedback.note`), and sets them `purged`; the decision, its reason codes, and the IDs stay.
- **Withdrawing `ai_scoring`** purges the dossier content the same way (registered with ATS-006's `purge_ai_derived_data`) and withdraws the candidate.

## 8. Edition split

| Requirement | Edition |
| :--- | :--- |
| Runs, the machine, the supervisor, calibration, dossiers, the Shortlist Room for staff | CE |
| `client_reviewer` access, the white-label layout, the brand route | EE (the role exists only there; the route shape exists in both) |
| `OutcomeLedger` implementation, the sweep, the ledger routes' answers | EE (`crates/ats-ee/src/outcome_ledger.rs`); CE records nothing and answers `403 enterprise-feature` |

No Community crate names `ats_ee` (ADR 0003 §5). The edition parity transcript gains a run start and a decision.

## 9. Slices

Slices are ordered by dependency. Each one cuts through what it needs of the database, the API, and the UI, and is verifiable on its own. The first backend slice (S1) delivers the API contract S4 starts on.

**Shared with epics in flight** (so engineers on different epics can work at once):

| Slice | Shared tables and files |
| :--- | :--- |
| S1 | Tables: `jobs` (read). Files: the role matrix and its snapshot (`crates/ats-core/src/auth/`; every epic that adds a permission: ATS-008, ATS-009, ATS-010, ATS-011, ATS-012, ATS-015, ATS-020), the cross-tenant proptest harness, the parity transcript (`crates/ats-diff-oracle`), the candidate data provider registry, `openapi/openapi.json`, the generated types, a new file in `migrations/`. |
| S2 | Tables: `applications`, `rediscovery_suggestions` (ATS-007 S3), `application_fit_evaluations` and `jobs.match_settings` (ATS-006 S3), `assessment_submissions` (ATS-011 S2), `messaging_sessions` (ATS-008 S1b), `privacy_consents` (read). Files: the ATS-006 settings update and ranking functions, the ATS-007 add function, the ATS-011 send function, the ATS-008 start function (called, not changed, B2), `crates/ats-workers/src/lib.rs` (ATS-004 S2, ATS-005 S2, ATS-008, ATS-009, ATS-012), each pack's directory (`crates/ats-core/src/country_packs/`; ATS-005, ATS-006, ATS-008, ATS-009, ATS-015). |
| S3 | Tables: `scheduling_links` (ATS-012 S3), `messaging_messages` (ATS-008 S3, read), `ai_scoring_audit_logs`. Files: the LLM gateway's structured output (ATS-000), the quote verifier (ATS-006 S4), the legal guardrail (ATS-003), `purge_ai_derived_data` (ATS-006), the Playwright fixtures (`frontend/e2e/`), the channel inspector (ATS-008 S2) in the E2E servers. |
| S4 | Files: the job page and its tabs (`frontend/src/routes/_app/jobs/$jobId.tsx`; ATS-003, ATS-004 S4, ATS-005, ATS-006 S5, ATS-008 S5, ATS-009 S5, ATS-020 S4), the locale bundles `frontend/src/locales/en-US.json` and `pt-BR.json`, the Playwright fixtures. |
| S5 | Files: `crates/ats-ee/src/lib.rs` and `Extensions` (ATS-010 S3, ATS-015 S3, ATS-022), the `client_reviewer` grants in the role matrix, the frontend router (a layout outside the app shell; ATS-005 S4, ATS-008 S4, ATS-009 S3), `docs/deployment/`, a new file in `migrations/`. |

### S1. Runs, the state machine with the human gate, and the API contract (backend; full gate)

Depends on: ATS-001 S8a1, ATS-004 S1 (§11.4). Waits for: the ADR answering B1 and B3. Delivers the API contract S4 starts on.

1. Migration adds `autopilot_runs`, `autopilot_candidates`, and `shortlist_dossiers` (§5.1 to §5.3) with forced row-level security, the `tenant_isolation` policy, composite foreign keys, `CHECK` constraints on every closed set and on the "set exactly when" rules, the partial unique index of one live run per job, and the `scheduling_link_id` `CHECK` of §5.3; and `outcome_ledger_entries` (§5.4) with its append-only trigger. The schema test passes.
2. **The pure machine** (`autopilot::machine`, `autopilot::rank`, §6.2) with unit tests for every row of §6.1 and **the human-gate proptest of §6.2**. The source test of §6.2 layer 3 (no offer function, no move function, no `rejected` category under `autopilot`).
3. **`ReferenceAutopilotSelector`** (`autopilot::reference`): a synchronous, in-memory selector that takes a whole scenario (candidates with their facts, decisions with their feedback, settings) and returns the finalists per place, the replacements, the candidates' final statuses, and the final weights, written independently of the machine (a straight loop over the rules of §6.3 to §6.5). S2's differential test compares the real loop with it; S1 tests it on hand-written scenarios.
4. The operations of §7.2 with the S1 readiness checks, and of §7.3 over dossier rows written by test setup: the decision with every error; decisions are final; the lock order (a test that decides while the run row is held waits, then succeeds); `shortlist.decided` without the note (canary).
5. The four permissions join the role matrix per §7.1 (snapshot, `GET /v1/roles`, the multi-tenant spec table); an interviewer gets `403` on every operation; an API key gets `403` on every write.
6. The provider claims the two candidate tables; the export's `autopilot` section; erasure purges dossier content (tests calling `erase`; canary over every content field).
7. **Proptest, zero cross-tenant access:** the harness covers the four new tables and every new operation with foreign organization, unit, job, run, and dossier IDs in the path and body. The parity transcript gains a run start and a decision.

### S2. The supervisor: sourcing, screening, interviews, calibration, and replacement (backend; full gate)

Depends on: S1, ATS-006 S3, ATS-007 S3, ATS-008 S1b, ATS-008 S4, ATS-011 S2, ATS-004 S2 (§11.4). Waits for: the ADR answering B1, B2, B3, and B4. Workers acting on candidates and a change to a job's match weights: its pull request gets the adversarial review.

1. `autopilot_supervisor_job` (§7.5) with the tick on the injectable clock; the run's `version` fence (two executions with one held between its read and its writes: the second applies, the first drops its actions, nothing is engaged twice); idempotent re-application; the readiness checks of §7.2 against ATS-006, ATS-008, ATS-011, and ATS-012 rows.
2. **Sourcing** (§6.3): applicants pooled, held and unconfirmed applications not pooled; rediscovery suggestions added up to the limit through the ATS-007 add as the acting user (`talent_rediscovery` source, the suggestion `added`); **consent first:** a candidate without `ai_scoring` is `not_scored` and never receives an assessment or a session (test over `RecordingEmailSender` and `FakeChannel`); `evaluation_pending` after 24 hours.
3. **Assessment and screening** (§6.3, §6.4) with `RecordingEmailSender` and `FakeChannel`: the assessment to the best-ranked first, `batch_size` and `max_candidates` respected, `not_advanced` for each outcome; screening on email with `messaging_channels` false and on the pack's channel with it true, carrying the run's attestation on the session; `channel_unavailable`; `eligible` on `completed` with either `ai_review`; the phase ends on enough eligible, on `interviews_due_at`, and on an empty pool; `exhausted` with none eligible.
4. **No move, no rejection:** after a whole run, every application of the job is in the stage it was in, `stage_transitions` has no row written by the run, and no `job_offers` row exists (SQL over the test database).
5. **The acting user:** an acting user who loses `applications.manage` makes the run `paused` (`starter_unauthorized`) at the next action and nothing is engaged; a resume by another user continues with that user named on the new rows.
6. **Calibration and replacement** (§6.5, §7.7): each reason code's effect; **the calibration proptest of §6.5**; the match settings updated through ATS-006 with `job.match_settings_updated` naming the deciding user and the version raised; the re-ranking from stored subscores without a provider call (the fake provider records none); the replacement in the freed position with `replaces_dossier_id`; two rejections applied in order; no eligible candidate left: back to `conducting_async_interviews`, one more screening, then the replacement; none left: an empty place and `no_replacement`.
7. **Candidate changes** (§7.6): a person moving an application to `rejected` withdraws the candidate (`application_closed`) and frees a pending place without a weight change; consent withdrawal and erasure withdraw them; the job closed cancels the run.
8. **The differential test:** for arbitrary scenarios (5 to 40 candidates, arbitrary subscores, consents, assessment and screening outcomes and times, settings, and decision sequences with feedback), the real supervisor run against the test database with `RecordingEmailSender`, `FakeChannel`, and the fake provider ends with the same finalists per place, the same replacements, the same candidate statuses, and the same final weights as `ReferenceAutopilotSelector` on the same scenario.

### S3. Dossiers, the approved final interview, and the epic's journey (backend and frontend E2E; full gate)

Depends on: S2, S4, ATS-006 S4, ATS-008 S3, ATS-012 S3 (§11.4). Waits for: the ADR answering B5. A model reading candidate data and an action that contacts the candidate: its pull request gets the adversarial review.

1. `compile_shortlist_dossier_job` (§6.6) with the fake provider: a `ready` dossier with a pitch, verified strengths, exactly 3 questions, and audio highlights from the candidate's own audio answers; an unverified quote dropped; a highlight naming another session's message dropped; a `block` question replaced by the pack fallback (`origin = pack_fallback`) in `en-US` and `pt-BR`; output failing validation after one repair: `failed`; the consent guard's three steps (no consent: nothing sent, `failed`, `ai.skipped_no_consent`; consent withdrawn during the call: discarded, `ai.discarded_consent_changed`); one AI audit row per stored result, and the chain verifies.
2. **Content only** (§6.6): the recorded provider requests contain no name, email, phone, photo reference, audio, or any other candidate's value (canary over every candidate field); with `ai_review = declined`, no screening text reaches the provider and no highlight is chosen.
3. The run reaches `awaiting_human_judgement` when every dossier settles; the hard pause: ticks on the injectable clock for a simulated week engage no one and write nothing but the tick (test over the Underway tables and the recorders).
4. **The approval** (§7.8): the ATS-012 link created as the acting user with the run's target, its invitation email in Mailpit, the dossier's `scheduling_link_id`; the executor's check (a forged `ScheduleFinalInterview` against a `pending` dossier creates nothing) and the `CHECK` (a direct `UPDATE` setting a link on a `pending` dossier fails).
5. Purging on erasure and on `ai_scoring` withdrawal (§7.11), through `purge_ai_derived_data`.
6. **The epic's journey, Playwright E2E** (`frontend/e2e/autopilot-shortlist-room.spec.ts`) with Mailpit, the channel inspector, the fake provider, and S4's pages: a recruiter starts a run on an open job with seven consenting applicants and screening questions, on email; on the injectable clock, each candidate answers the screening through its email page; the run compiles and the **Shortlist Room shows five finalists** in rank order with pitch, strengths, questions, and facts, and the pool view shows the remaining candidates and a non-consenting one apart; the recruiter **rejects finalist 2 with `skills_gap`**: the job's match weights change, and the **replacement appears in place 2** with its own dossier; the recruiter **approves finalist 1**: the final interview invitation reaches Mailpit, and the room shows the link's status; every application is still in its original stage on the board. In `en-US` and `pt-BR`, Light and Dark.

### S4. Autopilot tab and the Shortlist Room (frontend)

Depends on: S1. Criteria 1 to 5 can be built as soon as S1 is on `main`.

1. **The job's Autopilot tab** (`/jobs/{job_id}/autopilot`, `autopilot.read`): the current run's status as a phase stepper (`sourcing_and_screening` to `awaiting_human_judgement`, with `paused`, `cancelled`, `exhausted`, and `completed` shown as such), its counts, `interviews_due_at`, the acting user, and past runs.
2. **Start a run** (`autopilot.manage`): a dialog with the settings of §5.1.1 (the assessment template and final interview target as searchable lists, sliders with their ranges), the readiness reasons of `409 autopilot-not-ready` translated, and, when messaging channels are on, the pack's contact attestation text with a checkbox that must be ticked; cancel and resume with confirmation.
3. **The pool view**: ranked candidates in a `TanStack Table` with rank, fit, origin, status, and status reason, each translated; `not_scored` candidates in a separate group with the note that a person should review them; links to the application drawer.
4. **The Shortlist Room** (`shortlist.review`): Top-5 cards in place order, each with the pitch, verified strengths whose source chip opens the source view (resume, screening answer, assessment), audio highlights with a player when the viewer may play them and the quote otherwise, the three judgement questions, the facts, and the human-review notice; the `under_target` and `no_replacement` notices; the history of a replaced place.
5. **Decisions** (`shortlist.decide`): "Approve final interview" with a confirmation naming the target and duration; "Reject finalist" with a dialog of the reason codes (at least one), the optional note, and a statement that the application is not rejected and the job's weights will change for weight-related reasons; the decided state on the card; the page refetches while the run is not terminal (§7.4).
6. Users without `autopilot.read` see no tab; without `autopilot.manage`, no start, cancel, or resume; without `shortlist.decide`, no decision buttons. Deterministic `data-testid`s (REL-07), semantic tokens only, keyboard reachable, cards readable by a screen reader in place order.
7. Playwright E2E (`frontend/e2e/autopilot-tab.spec.ts`), with runs and dossiers seeded through the Playwright fixtures' database helper: start a run and see `sourcing_and_screening`; the readiness reasons; a seeded room with five finalists; record a rejection with reasons and an approval and see their states; a hiring manager decides but cannot start; an interviewer has no tab. In `en-US` and `pt-BR`, Light and Dark.

### S5. White-label external Shortlist Room and the Outcome Ledger (EE; backend and frontend; full gate)

Depends on: S3, ATS-005 S1 (§11.4). Waits for: the ADR answering B6 and B7. The open-core boundary, a role's grants, and an append-only proof table: its pull request gets the adversarial review.

1. `OutcomeLedger` in `Extensions` (B6), the Community no-op, and `crates/ats-ee/src/outcome_ledger.rs` appending the entries of §6.8 in their facts' transactions; the sweep for booked links and hires; the unique key (a replayed fact appends nothing); the hash chain and `verify` (a tampered row is found at its `chain_seq`); the append-only trigger.
2. The ledger routes of §7.10 with `outcome_ledger.read`; the Community build answers `403 enterprise-feature` and records nothing after a whole run (test in both editions); the CSV export.
3. **`client_reviewer`** in an external client unit (§6.7, §7.1): reads the room and decides; masked name and no contact; no audio route access (`403` from the ATS-008 route); `403` on runs and candidates; a client reviewer of another unit gets `404`; the brand route from a published site and from the defaults.
4. **Frontend:** the white-label room at `/shortlist/{business_unit_id}/{run_id}` for a client reviewer, with the unit's logo, palette, and name and no Talvoro mark; the Outcome Ledger page under `/settings/outcome-ledger` (owner, admin) with totals by kind, hours saved, the entries table, the CSV download, and the chain verification result. Deterministic `data-testid`s, semantic tokens only (the white-label palette through CSS variables of the resolved theme), keyboard reachable.
5. Playwright E2E, Enterprise build (`frontend/e2e/autopilot-white-label.spec.ts`): a client reviewer of an external client unit opens the branded room, sees masked finalists, and approves one; the owner's ledger page shows `shortlist_delivered` and `final_interview_scheduled` with hours saved, and verification `ok`. In `en-US` and `pt-BR`, Light and Dark.
6. `docs/deployment/outcome-ledger.md`: the entry kinds, the minutes table as estimates, the sweep, the verification, and the license module.

## 10. Verification gate

Every slice passes the repository gate (`.claude/skills/verify/SKILL.md`) on its final commit, plus `cargo deny check licenses bans sources`. This epic adds no dependency; any new crate goes to the CTO before it lands.

Gate mode: every slice runs the full gate. A slice without pages still changes `frontend/` through the regenerated API types.

- `proptest`: the state machine never schedules a final interview or emits an offer action while `human_decision != 'approve_final_interview'`, and the hard pause holds (S1); the calibration's bounds (S2); zero cross-tenant access (S1).
- Differential test: the supervisor against `ReferenceAutopilotSelector` (S2).
- Integration tests: the decision route and its lock order (S1); consent first, no move and no rejection, the acting user, replacements (S2); dossiers, content only, the human gate's executor and `CHECK` (S3); the ledger chain and the edition split (S5).
- Playwright E2E, each in `en-US` and `pt-BR`, Light and Dark: the Top-5 Shortlist Room, reject-with-feedback auto-replacement, and human approval (S3); the Autopilot tab and room on seeded data (S4); the white-label room and the ledger (S5).

| Slice | `FEATURE_MAP.md` row (Feature) | E2E spec or test command | Gate mode |
| :--- | :--- | :--- | :--- |
| ATS-013 S1 | Autopilot runs, candidates, and shortlist dossiers with the pure run state machine, the human-gate proptest (no final interview and no offer without `approve_final_interview`), `ReferenceAutopilotSelector`, final decisions, and the four Autopilot permissions | `cargo test -p ats-core -p ats-api` (human-gate proptest, decision route, role matrix, cross-tenant proptest, parity transcript) | Full (existing E2E suite) |
| ATS-013 S2 | `autopilot_supervisor_job` through sourcing, assessment, and asynchronous screening with consent-first pooling, the acting user, no move and no rejection, and `autopilot_calibration_job` with bounded weight updates and next-best replacement | `cargo test -p ats-core -p ats-api -p ats-workers` (differential test against `ReferenceAutopilotSelector`, calibration proptest, supervisor fence) | Full (existing E2E suite) |
| ATS-013 S3 | Shortlist dossiers (executive pitch, verified strengths, audio highlights, three judgement questions) under the consent guard, the hard pause, and the final interview link only after approval | `frontend/e2e/autopilot-shortlist-room.spec.ts`; `cargo test -p ats-core -p ats-workers` (dossier verification, content only, gate executor and `CHECK`) | Full (UI) |
| ATS-013 S4 | Job Autopilot tab with run start, phase stepper, pool view, and the Top-5 Shortlist Room with approve and reject-with-feedback | `frontend/e2e/autopilot-tab.spec.ts` | Full (UI) |
| ATS-013 S5 | White-label external Shortlist Room for client reviewers (EE) and the hash-chained Outcome Ledger with hours saved (EE) | `frontend/e2e/autopilot-white-label.spec.ts`; `cargo test --workspace --all-features` (ledger chain, edition split) | Full (UI) |

## 11. Decisions

### 11.1 Board questions

- **Q1. Autopilot engages candidates without a person choosing each one.** **Option A (recommended, what this spec ships):** a run a person starts, with its limits (`max_candidates`, `batch_size`), adds rediscovery suggestions and sends assessments and screening sessions as that person; it never moves, rejects, or hides an application, and never sends an offer (P1). This goes beyond what the pipeline spec (P3: no automation moves an application), ATS-007 (§3: rediscovery never creates an application), and ATS-008 (staff start a session) allow for their own features, but not against their rules: Autopilot adds and contacts; it decides nothing about a candidate. **Option B:** the run proposes each batch and a person confirms it before anyone is contacted: a second human gate early in the run, which the epic's goal ("autonomous workers execute sourcing, screening, and async interviews") does not ask for.
- **Q2. What "updates job weights" changes.** **Option A (recommended, what this spec ships):** the three match settings weights of ATS-006 (`overall_skill`, `recent_skill`, `seniority`), bounded (5 points per reason, each in `[10, 80]`), attributed to the deciding person, audited, and re-ranked from stored subscores. **Option B:** the job's criteria weights or its calibration (ATS-020): those need a draft job or a second person's approval, so an automatic change would bypass the approval gate ATS-020 built.
- **Q3. Which "async interview".** **Option A (recommended, what this spec ships):** the ATS-008 asynchronous screening session (text and audio answers), which provides the audio highlights. **Option B:** the ATS-010 AI interviewer (EE), which ATS-010 §3 excludes from Autopilot and lists as Phase 2.
- **Q4. Permission to message on WhatsApp and SMS.** **Option A (recommended, what this spec ships):** email by default; WhatsApp and SMS only when the starter attests once, with the pack's run attestation text, for the people the run contacts (P6). **Option B:** email only, so audio highlights exist only when the email page later accepts audio (Phase 2 of ATS-008).

All four are raised with the CEO in the epic report; this spec ships option A of each until the Board decides otherwise.

### 11.2 Architecture decisions for the CTO (ADR)

| ID | Decision needed | What this spec assumes | Tickets it changes |
| :--- | :--- | :--- | :--- |
| B1 | Supervisor scheduling and exclusion: a tick re-enqueued with Underway's delay versus event hooks in other epics' code; one execution at a time per run (a run row lock, an advisory lock, or the `version` fence alone); stopping the tick in the hard pause. | §7.5: a tick every `AUTOPILOT_TICK_SECONDS` until the run is terminal (observing withdrawals only in the hard pause), immediate enqueues on human operations, the `version` fence. | S1, S2 |
| B2 | Acting as the starter: how the run calls the ATS-007 add, the ATS-011 send, the ATS-008 start, and the ATS-012 link creation with a user's authority outside a request (a `StaffPrincipal` built for the acting user with a permission re-check), and how `audit_logs` carries `autopilot_run_id`. | §4. | S2, S3 |
| B3 | The lock order of the three run tables relative to ADR 0008 §3. | §4: candidate, application, run, autopilot candidate, dossier, then job and stage. | S1, S2, S3 |
| B4 | The weight update and the re-ranking: calling ATS-006's settings update from a job with a user as actor, and ranking from stored subscores with new weights (the ranking preview's inputs as a function). | §6.5. | S2 |
| B5 | The dossier pipeline: the structured output schema, the input assembly that enforces content only, reusing `verify_quote_exists_in_source` across sources, the input hash, and the guardrail fallback. | §6.6. | S3 |
| B6 | `OutcomeLedger` in `Extensions`, the ledger's hash chain (shared code with the AI audit chain or its own), and where ATS-022's license gate plugs in. | §6.8. | S5 |
| B7 | The white-label layout: a route outside the app shell for client reviewers, the theme's CSS variables, and the content security policy for the unit's logo (ATS-005 A10). | §6.7, §7.9. | S5 |

### 11.3 Made in this spec (product)

| ID | Decision |
| :--- | :--- |
| P1 | Autopilot never moves, rejects, or hides an application and never sends an offer. "Reject finalist" means "not on this shortlist"; the pipeline decision stays a person's. |
| P2 | Consent first: a candidate without `ai_scoring` is neither ranked nor engaged by a run, and is shown apart for a person to review, never below the ranked list. |
| P3 | Dossiers are content only: no name, photo, contact, audio, voice, or demographic reaches the model, and every strength and highlight cites a verified source. |
| P4 | A shortlist decision is final; a mistaken rejection is corrected in the pipeline, not by undoing the run's calibration. |
| P5 | The run acts with its starter's authority and stops (`paused`) when that authority ends; nobody's permissions grow through a run. |
| P6 | WhatsApp and SMS screening need the starter's run attestation with the pack's text; email needs none. Counsel reviews the attestation texts per pack before production use. |
| P7 | Feedback moves only the three match settings weights, by small bounded steps, and logistics or other reasons move nothing. |
| P8 | A client reviewer sees the evidence without identifying data: masked name, no contact, quotes without audio. |
| P9 | The Outcome Ledger holds no candidate ID and no PII, so erasure keeps the proof; its minutes saved are labelled estimates. |

### 11.4 Assumptions on unmerged contracts

| Contract | Delivered by | Used by |
| :--- | :--- | :--- |
| The guarded `TenantTx` constructor and `DbError::LockTimeout` (ADR 0007 §1) | ATS-001 S8a1 | every write of S1 to S5 |
| `applications`, stage categories, the intake | ATS-004 S1 | S1, S2 |
| The Underway transactional enqueue on a `TenantTx` and the claim pattern of ADR 0008 §2 in code | ATS-004 S2 | S2 |
| `jobs.match_settings`, its update with `match_settings_version`, `application_fit_evaluations`, `fit_raw`, the ranking from stored subscores, `no_consent` | ATS-006 S3 (spec merged) | S2 |
| `verify_quote_exists_in_source`, the fit explanation items, `purge_ai_derived_data` | ATS-006 S4 | S3 |
| `rediscovery_suggestions` and their add with `source = 'talent_rediscovery'` | ATS-007 S3 (spec merged) | S2 |
| Screening sessions, their start, statuses, `ai_review`, and screening questions | ATS-008 S1b (spec merged) | S2 |
| The email channel and its page | ATS-008 S4 | S2 |
| Audio answers, transcripts, and the audio route | ATS-008 S3 | S3 |
| Assessment templates, sending, results, and `passed` | ATS-011 S2 (spec merged) | S2 |
| Scheduling links, their creation, and their `booked` status | ATS-012 S3 (spec pull request #77) | S3, S5 |
| The career site theme (`logo_url`, the resolved palette, `theme_mode`) | ATS-005 S1 (spec merged) | S5 |
| The `outcome_ledger` license module | ATS-022 (not yet specified) | S5: the Enterprise edition enables the ledger until it lands |

Already on `main`: `candidates`, `PiiMasker` and `ExternalClientMasker`, `audit_logs`, the consent guard, the AI audit chain, the provider registry, export and erasure (ATS-002); jobs, job criteria, and the legal guardrail (ATS-003 S1, S2); roles with `client_reviewer` and `is_external_client`, the Country Pack registry (ATS-001); `EmailSender`, Mailpit, the LLM gateway core, and the Underway worker (ATS-000); ADR 0008 and ADR 0009.

## 12. Phase 2

Beyond the epic's acceptance criteria; none of these is a slice of this epic.

- Sending an ATS-010 AI interview from a run (§11.1 Q3, option B).
- Sourcing from outreach sequences (ATS-009) and from a natural-language talent pool search inside the run.
- Drafting an offer for an approved finalist after the final interview (always sent by a person through ATS-015's approval gate).
- Several runs per job, editing a run's settings, and undoing a decision.
- Learning from approvals as well as rejections, per-organization calibration step sizes, and feedback that adjusts the job's criteria through an ATS-020 calibration proposal for approval.
- Organization-set minutes per ledger entry kind and an ROI report.
- A shareable, time-limited room link for client reviewers without an account.
- Notifications (email or webhook, ATS-014) when a shortlist is ready.

## 13. Glossary additions

Added to `GLOSSARY.md` by this spec's pull request, in a new "Autopilot and the Shortlist Room" section.

- **Autopilot run**: one job's automated pass through sourcing, assessment, and asynchronous screening that stops at the Shortlist Room for a person's judgement. It acts with the authority of the user who started it.
- **Acting user**: the user whose authority a run acts with: its starter, or the last user who resumed it.
- **Hard pause**: the `awaiting_human_judgement` status, in which a run does nothing until a person decides.
- **Shortlist Room**: the page where people review a run's 3 to 5 finalists and decide.
- **Finalist**: a candidate holding one of a run's shortlist places.
- **Shortlist dossier**: a finalist's evidence: an executive pitch, verified strengths, audio highlights, three judgement questions, and the facts the run used.
- **Verified strength**: a statement about a finalist with a quote that the verifier found in its cited source.
- **Audio highlight**: one of the finalist's own audio screening answers, with a verified quote of its transcript.
- **Judgement question**: a question the dossier suggests a person ask in the final interview.
- **Human decision**: a finalist's `approve_final_interview` or `reject_finalist`, recorded by a person and final.
- **Passed over**: a finalist rejected from the shortlist; their application is unchanged.
- **Replacement**: the next best eligible candidate promoted into a place a rejected or withdrawn finalist freed.
- **Autopilot calibration**: the bounded change of a job's match settings weights that a rejection's feedback causes.
- **Outcome Ledger**: the Enterprise, hash-chained record of shortlists delivered, final interviews scheduled and booked, hires, and estimated recruiter minutes saved.
- **White-label Shortlist Room**: the Shortlist Room as an external client's reviewers see it, in their unit's brand, with masked PII.
