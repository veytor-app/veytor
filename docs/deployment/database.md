# Database roles for a Veytor deployment

Veytor runs on PostgreSQL 17. This page says which database roles a deployment needs and which
privileges each one holds. It follows ADR 0003 (tenant isolation) and ADR 0004 §3 (append-only
records), and decision B5 of the consent and privacy spec (`docs/specs/consent-privacy-and-ai-audit.md` §4).

## The rules

1. **The API never bypasses row-level security.** The role the API connects as is not a
   superuser and does not have `BYPASSRLS` (ADR 0003). The API checks this at startup and refuses
   to start otherwise, unless `DATABASE_ALLOW_RLS_BYPASS=true` is set, in which case it logs a
   warning on every start. Production and staging leave that variable unset.
2. **In production, the API does not own the tables.** A production deployment uses these two application roles:
   - an **owner role** (below, `talvoro_owner`) that owns the schema and runs the migrations;
   - an **API role** (below, `talvoro_api`) that the API and the job workers connect as. It
     owns nothing and holds only `SELECT` and `INSERT` on the append-only tables.
   Protected deployments also need the registry and gate roles described below, even while the assessment runner is off.
   Version 1.1.0 does not ship the registry, gate or release parts. They are for a later release,
   as [ADR 0013](../adr/0013-assessment-runner-and-finalization.md#scope-in-110) states.

   > **Version 1.1.0 does not support serving the protected layout.** The server cannot run all of its
   > background jobs there. Use one database role, or the owner and API roles with the
   > [job queue grants](#job-queue-grants-tenant-schema-only-layout-only). Keep those grants, and do not
   > apply `crates/ats-core/src/queue/protected.sql`.

3. **The append-only tables accept `INSERT` and `SELECT` only.** They are:
   - `privacy_consents`, the consent ledger;
   - `audit_logs`, the compliance audit trail;
   - `ai_scoring_audit_logs`, the hash-chained AI audit log (since migration
     `20261207000000_ai_audit_log.sql`).

   Its companion tables are ordinary: `ai_audit_payloads` (the erasable evaluations, which
   erasure deletes) and `ai_audit_chain_heads` (each organization's last link, which every append
   moves forward) keep read and write access.

### What protects the append-only tables

| Layer | What it does | Who it stops |
| :--- | :--- | :--- |
| Triggers | A row trigger refuses `UPDATE` and `DELETE`, and a statement trigger refuses `TRUNCATE`, with SQLSTATE `55000`. | Every role, until the table owner disables the triggers. |
| Revoked privileges in the migration | The migration that creates each table revokes `UPDATE`, `DELETE`, and `TRUNCATE` from `PUBLIC` and from every role other than the owner that holds a grant on it, including grants from `ALTER DEFAULT PRIVILEGES`. | Every role except the owner. |
| A separate API role | The API connects as a role that does not own the tables, so it cannot disable the triggers or grant itself the privileges back. | The API, and anyone who takes over the API's connection. |

**Without a separate API role, the consent ledger, the compliance audit trail, the AI audit
log, and stage transitions are protected by the triggers only.** A table owner can disable a trigger (`ALTER TABLE … DISABLE TRIGGER`), so an
API that connects as the owner could still change or delete their rows. The API detects this: at
startup, it logs one warning naming every append-only table its role can still update, delete
from, or truncate. A change to the AI audit log is still detected afterwards: it is hash-chained,
and `POST /v1/ai-audit-logs/verify` reports a changed, removed, or inserted row. A single-role install (the API connects as the owner) stays supported for
development and CI, with that warning.

## Setting up the two roles

Run these statements as a superuser (or a role with `CREATEROLE`), once per database. Replace the
database name, the passwords, and the role names to suit your install.

```sql
-- The owner: owns the schema and runs the migrations. Not a superuser, no BYPASSRLS.
CREATE ROLE talvoro_owner LOGIN PASSWORD 'change-me' NOSUPERUSER NOBYPASSRLS;
-- The API and the workers. Not a superuser, no BYPASSRLS, owns nothing.
CREATE ROLE talvoro_api LOGIN PASSWORD 'change-me-too' NOSUPERUSER NOBYPASSRLS;

CREATE DATABASE veytor OWNER talvoro_owner;
```

The database also needs the pgvector extension, which only a superuser can create, so the migrations
cannot do it as `talvoro_owner`. As a superuser, connected to the new database, run
`CREATE EXTENSION vector;`.

The board search needs one more role (ADR 0003 §7). It owns a single function, cannot log in, and is
the only role besides a superuser that bypasses row-level security; the migration gives it
`SELECT` on four columns of `candidates` and nothing else, and lets only the roles that can read
`candidates` call the function. The API's login role never becomes a member of it. Create it as a superuser, once per
cluster, and let the owner hand the function over:

```sql
CREATE ROLE talvoro_search_owner NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOINHERIT BYPASSRLS;
GRANT talvoro_search_owner TO talvoro_owner WITH INHERIT FALSE, SET TRUE;
```

Without this role the migrations still apply and a search returns the same, tenant-scoped results,
but PostgreSQL cannot use the trigram index under the row-level security policy: a term reads
every candidate of the business unit, and a search over a unit with 100,000 candidates misses its
budget. Create the role before the first `ats-api migrate` that includes the board search; if the
migration already ran without it, create the role, then run
`ALTER FUNCTION public.talvoro_search_candidates(uuid, uuid, text) OWNER TO talvoro_search_owner` and
`GRANT SELECT (id, organization_id, business_unit_id, search_key) ON candidates TO talvoro_search_owner`
as `talvoro_owner` (the owner needs `CREATE` on the schema for the first statement: `GRANT CREATE ON
SCHEMA public TO talvoro_search_owner`, then revoke it again).

Then connect to the `veytor` database as `talvoro_owner` and run:

```sql
GRANT USAGE ON SCHEMA public TO talvoro_api;

-- Tables the migrations create from now on: read and write for the API. The migration that
-- creates an append-only table revokes UPDATE, DELETE, and TRUNCATE from talvoro_api again.
ALTER DEFAULT PRIVILEGES FOR ROLE talvoro_owner IN SCHEMA public
    GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO talvoro_api;

-- The same for sequences: the API draws numbers from them and never sets one.
ALTER DEFAULT PRIVILEGES FOR ROLE talvoro_owner IN SCHEMA public
    GRANT USAGE ON SEQUENCES TO talvoro_api;
```

Apply the migrations as the owner, with the API binary's `migrate` command:

```sh
DATABASE_URL=postgres://talvoro_owner:…@db.example.com/veytor ats-api migrate
```

After the migrations, and again after any upgrade, run these statements as `talvoro_owner`. They
are idempotent for the tenant-schema-only layout. For the protected layout,
the installer reconciles application grants with the protected deletion
policy inventory below. Keep the fleet fenced until reconciliation and
validation commit. Never reapply the blanket grant to a serving fleet
after that validation.

```sql
-- Application tables in public: read and write for the API.
GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO talvoro_api;

-- The sequences in public: the API draws the next number and cannot set one.
GRANT USAGE ON ALL SEQUENCES IN SCHEMA public TO talvoro_api;

-- The append-only tables: SELECT and INSERT only.
REVOKE UPDATE, DELETE, TRUNCATE ON privacy_consents, audit_logs, ai_scoring_audit_logs, stage_transitions, spam_cluster_reviews FROM talvoro_api;
GRANT SELECT, INSERT ON privacy_consents, audit_logs, ai_scoring_audit_logs, stage_transitions, spam_cluster_reviews TO talvoro_api;

-- The consent notice minimums: the API raises and inserts them, and never deletes one.
REVOKE DELETE, TRUNCATE ON consent_notice_minimums FROM talvoro_api;
```

**Upgrading an installation that already uses the two roles.** An earlier version of this page
granted no sequence, and nothing applies the grants for you: `ats-api migrate` and the start of the
server do not run them. As `talvoro_owner`:

- **Tenant-schema-only layout:** run the two blocks of this section that grant to `talvoro_api`
  again.
- **Protected layout:** do not run the two blocks, because one of them holds the blanket table
  grant. Run only their two statements for sequences, once for each serving login. They grant
  nothing on a table or on the job queue.

Until you do, the API answers `500` when it saves or changes a phone number, also when it erases a
candidate who has one, and the erasure changes nothing. No restart, migration, or data change is
needed.

### Job queue grants (tenant-schema-only layout only)

In the tenant-schema-only layout the API role runs the job workers, and the API and the workers
read and write the job queue in the `underway` schema directly. Without these grants `serve` stops
at startup with `permission denied for schema underway`. Queue inputs hold IDs only.

**Never run these statements for the protected layout.** There the serving logins have no direct
queue access, only the fixed queue operations (see
[Assessment signing registry and maintenance gate](#assessment-signing-registry-and-maintenance-gate)),
and startup refuses a login that has it.

After the migrations, and again after any upgrade, run these statements as `talvoro_owner`, with
the public schema's statements above. They are idempotent.

```sql
GRANT USAGE ON SCHEMA underway TO talvoro_api;
GRANT SELECT, INSERT, UPDATE ON underway.task, underway.task_attempt, underway.task_schedule
    TO talvoro_api;
GRANT INSERT ON underway.task_queue TO talvoro_api;
-- The workers delete finished tasks past their time to live. Their attempts go with them.
GRANT DELETE ON underway.task TO talvoro_api;
```

The API role gets no `CREATE` on the schema, owns nothing in it, and gets nothing on the queue's
migration ledger, `underway._sqlx_migrations`.

**Upgrading an installation that already uses the two roles.** Run the statements above once as
`talvoro_owner`, then restart the API. No migration or data change is needed. If you granted the
API role more on `underway` to get it to start, revoke that first:
`REVOKE ALL ON SCHEMA underway FROM talvoro_api` and
`REVOKE ALL ON ALL TABLES IN SCHEMA underway FROM talvoro_api`.

**Upgrading to the version that deletes finished jobs.** Run the statements above again. Without
`DELETE` on `underway.task` the API still starts and runs its jobs, but the queue keeps growing, and
every five minutes the job `queue.upkeep` logs the warning
`finished jobs were not deleted: the database role needs DELETE on underway.task`.

That job deletes succeeded, cancelled and failed tasks older than their time to live, 14 days
unless a job sets its own, with their attempts. The newest task of each scheduled queue stays. The
first run after the upgrade removes the whole backlog, 1,000 tasks in each transaction. The same job
marks a task failed, and logs an error, when its worker stopped and no attempt is left.

## The talent index role

Talent pool search builds dedicated vector indexes on `talent_profile_embeddings`, and PostgreSQL
lets only a table's owner create or drop its indexes (ADR 0012 section 2). A separate login role,
`talvoro_index`, owns that one table. Its credential belongs to the index executor alone; the API
and the workers never hold it. A single-role install (development, CI) does not create it.

An owner can also change its table's row-level security, policies, grants, and triggers, so an event
trigger takes that back from this role. The trigger is what confines the role: create both in one
step, or neither. **On a host that does not allow event triggers, do not create `talvoro_index` at
all**: every search then uses the exact form, which is correct and slower.

The talent pool needs pgvector 0.8.0 or later, and its migration refuses an older one. After you
install a newer pgvector package, the database keeps the old version of the extension until a
superuser runs this in it:

```sql
ALTER EXTENSION vector UPDATE;
```

Before the first `ats-api migrate` that includes the talent pool, run as a superuser, connected to
the `veytor` database:

<!-- talent-index-role -->

```sql
CREATE ROLE talvoro_index LOGIN PASSWORD 'change-me-as-well' NOSUPERUSER NOBYPASSRLS;
GRANT talvoro_index TO talvoro_owner;
CREATE FUNCTION talvoro_index_guard() RETURNS event_trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF session_user = 'talvoro_index' AND tg_tag NOT IN ('CREATE INDEX', 'DROP INDEX') THEN
        RAISE EXCEPTION 'talvoro_index may only create and drop indexes' USING ERRCODE = '42501';
    END IF;
END
$$;
CREATE EVENT TRIGGER talvoro_index_guard ON ddl_command_start
    EXECUTE FUNCTION talvoro_index_guard();
```

Roles belong to the whole PostgreSQL cluster, but event triggers belong to one database. Once
`talvoro_index` exists, migrating a second database in the same cluster gives the role that
database's embeddings table too. Before you migrate it, create the function and the event trigger
there as well (the role and its grant already exist). Without them, nothing confines the role in
that database.

The migration then hands the table over and revokes `TRUNCATE` from its new owner. **A role created
after that migration ran** takes nothing over by itself. Create it as above, then run these once, as
`talvoro_owner`, connected to the `veytor` database:

<!-- talent-index-adoption -->

```sql
GRANT CREATE ON SCHEMA public TO talvoro_index;
GRANT SELECT, UPDATE, DELETE ON talent_hnsw_indexes TO talvoro_index;
ALTER TABLE talent_profile_embeddings OWNER TO talvoro_index;
REVOKE TRUNCATE ON talent_profile_embeddings FROM talvoro_index;
```

Even with the event trigger, the role can read, change, and delete the embeddings of every
organization by setting `talvoro.system_access`, and it can read, update, and delete every
organization's rows of `talent_hnsw_indexes` the same way. It has no privilege on any other table.

### Run the index executor

A unit whose pool has more than 20,000 eligible embeddings of one configuration gets a dedicated
HNSW index, at most `TALENT_DEDICATED_INDEX_MAX_PER_ORG` (default 5) per organization. The daily
repair registers it in `talent_hnsw_indexes`; the index executor builds and drops it. Without an
executor every search uses the exact form, which is correct and slower, and the workers warn
(`talent_hnsw_registry_stuck`) about rows that have waited for more than an hour.

With the role split, run the executor as a process of its own or a sidecar, with
the credential of `talvoro_index` and nothing else:

```sh
TALENT_INDEX_DDL_DATABASE_URL='postgres://talvoro_index:...@db:5432/veytor' \
  ats-api talent-index-executor
```

Never give that variable to the API or the workers. The executor exits at start when its role does
not own `talent_profile_embeddings`. A single-role install, whose one role owns the table, can set
`TALENT_INDEX_EXECUTOR=inprocess` instead.

- **Memory.** Every dedicated index is a graph that should stay in memory: size the server for up
  to the cap times the number of organizations with large units.
- **Build memory.** A build is much slower once its graph no longer fits in
  `maintenance_work_mem`. Raise it for the index role:
  `ALTER ROLE talvoro_index SET maintenance_work_mem = '2GB';`
- **After a mass purge.** HNSW does not shrink when rows are deleted. Rebuild an index with
  `REINDEX INDEX CONCURRENTLY talent_hnsw_<id>;`, run by a superuser: the event trigger refuses
  it to `talvoro_index`.

### Upgrade notes

The pipeline migration backfills default stages while the application fleet is stopped.

The candidate search key migration adds the stored column `candidates.search_key`, a folded copy
of the name and the email that PostgreSQL computes itself. It rewrites `candidates`, builds its
search index and replaces the unique index of `applications` on the job and the candidate, all
in the migration transaction: `candidates` cannot be read or written, and `applications` cannot
be written, until it commits. Run it in the upgrade window, with the application stopped. The
time grows with the number of candidates and applications. The column does not exist before the
migration, so its index cannot be built beforehand. The copy is personal data: database backups
and anything else that reads the table's files hold it, as they hold the name and the email.

After updates to `unaccent.rules`, PostgreSQL major upgrades, operating system locale or C
library updates, and any change to the database's `LC_CTYPE`, recompute the stored keys. A
`REINDEX` alone does not do it. The statement rewrites `candidates` and rebuilds its indexes, so
run it in an upgrade window too, as `talvoro_owner`:

```sql
ALTER TABLE candidates ALTER COLUMN search_key
    SET EXPRESSION AS (public.talvoro_candidate_search_key(full_name, email));
```

The importer migration adds the constraint `applications_unit_key`, whose index PostgreSQL
builds under an exclusive lock on `applications`: nothing can read or write it until the
migration transaction commits. Run it in the upgrade window, with the application stopped. The
time grows with the number of applications.

Before you go back to the previous build, stop the imports that are running.

The analytics migration builds `stage_transitions_analytics_idx` with a plain `CREATE INDEX`,
which blocks writes to `stage_transitions` (so every stage move) while it builds. For a large
installation, create it by hand before deploying; the migration then finds it:

```sql
CREATE INDEX CONCURRENTLY IF NOT EXISTS stage_transitions_analytics_idx
    ON stage_transitions (organization_id, business_unit_id, to_stage_id, moved_at)
    INCLUDE (application_id, from_stage_id);
```

It also builds the partial index `candidates_anonymized_idx`, which holds the anonymized
candidates only but blocks writes to `candidates` while it reads the table. The same applies:

```sql
CREATE INDEX CONCURRENTLY IF NOT EXISTS candidates_anonymized_idx
    ON candidates (organization_id, business_unit_id, anonymized_at) INCLUDE (id)
    WHERE anonymized_at IS NOT NULL;
```

A later migration builds `job_offers_analytics_idx` the same way, which blocks writes to
`job_offers` while it builds:

```sql
CREATE INDEX CONCURRENTLY IF NOT EXISTS job_offers_analytics_idx
    ON job_offers (organization_id, business_unit_id, status, answered_at)
    INCLUDE (expires_at, sent_at);
```

The ranking lookup migration builds `applications_candidate_lookup_idx` and
`audit_logs_failed_ai_call_idx` with plain `CREATE INDEX`, which blocks writes to `applications`
and to `audit_logs` while it builds. Nearly every staff action writes an audit row, so for a
large installation create both by hand before deploying; the migration then finds them:

```sql
CREATE INDEX CONCURRENTLY IF NOT EXISTS applications_candidate_lookup_idx
    ON applications (organization_id, candidate_id);
CREATE INDEX CONCURRENTLY IF NOT EXISTS audit_logs_failed_ai_call_idx
    ON audit_logs (organization_id, business_unit_id)
    WHERE action = 'ai.failed_after_call';
```

Run each statement on its own, outside a transaction, as the role that owns the tables
(`talvoro_owner`). As `talvoro_api` it fails with `must be owner of table`. A concurrent build that
fails leaves an invalid index behind, which `IF NOT EXISTS` takes for the finished one: drop it with
`DROP INDEX CONCURRENTLY` before you try again or deploy.

The dashboards read the live tables. `ANALYTICS_STATEMENT_TIMEOUT_MS` (default `5000`, accepted
`1000` to `30000`) is the ceiling on each of their statements; a statement that passes it
answers a retryable `503` with `Retry-After: 5`.

Each analytics statement runs with `work_mem` set to `64MB`, whatever the server's setting.
PostgreSQL allows that much to each sort node of a statement, `hash_mem_multiplier` times that to each hash node (2 by default, so 128 MB), and again to each parallel worker, so one dashboard can use several times 64 MB. Allow for it when you size the memory of a
small database server.

An API process runs at most two dashboards and drill-downs at once. Up to 64 more wait, at most 32
of them of one organization, for up to 5 seconds, and organizations take turns. A request that is
refused answers the same `503` and logs a warning, `an analytics request was refused at the gate`,
with the `dashboard` and the `reason`: `no_waiting_place` or `wait_ended`. Count these lines to see
whether the limit is too low for your use.

The first migration run of a version that adds a job queue index,
`underway.veytor_task_live_idx` or `underway.veytor_task_unstarted_key_idx`, builds it, which blocks
writes to `underway.task`, and so the queuing and processing of jobs, until the build ends. On a
large existing installation, create the indexes before the upgrade, as the owner of the queue
tables:

```sql
CREATE INDEX CONCURRENTLY IF NOT EXISTS veytor_task_live_idx
  ON underway.task (task_queue_name, priority DESC, created_at, id)
  WHERE state IN ('pending', 'in_progress');

CREATE INDEX CONCURRENTLY IF NOT EXISTS veytor_task_unstarted_key_idx
  ON underway.task ((CASE WHEN state = 'pending' AND last_attempt_at IS NULL
        THEN task_queue_name || ':' || split_part(concurrency_key, ':', 1) END))
  WHERE (CASE WHEN state = 'pending' AND last_attempt_at IS NULL
        THEN task_queue_name || ':' || split_part(concurrency_key, ':', 1) END) IS NOT NULL;
```

Check that both indexes are valid before you upgrade. The migration refuses an invalid index of
either name, which a concurrent build leaves when it fails or while it still runs: it stops before
it changes anything and names the index. When no session is building it, drop it with
`DROP INDEX CONCURRENTLY underway.<index name>`, create it again, and start the upgrade again.

`underway.veytor_task_unstarted_key_idx` replaces `underway.veytor_task_unstarted_idx`. The
migration drops the old index, which briefly blocks `underway.task`. Processes of the earlier
version still use the old index, so stop them before the migration.

The migration that adds `webhook_deliveries_redelivery_idx` blocks writes to `webhook_deliveries`
until its build ends. Do not create this index before the upgrade: the migration does not skip an
existing one and would fail. With a large webhook history, upgrade at a quiet time.

The migration login owns the Underway schema, tables, migration ledger, and
queue routines. In the protected layout, the installer provisions fixed queue
operations for registration, enqueue, scheduling, claim, lease renewal,
completion, failure, deferral, and recovery eligibility. Grant each serving identity execution only
for the operations it uses. A separate producer gets only its registration
and enqueue operations. Worker identities get the operations they use to
schedule and process jobs. A combined process gets the union. Keep the
transactional enqueue on the caller's tenant connection as required by ADR
0008 §2. Preserve scheduled execution and processing of jobs already queued
before cutover. All fixed serving operations check committed cutover
completion for the local installation and queue cutover revision under
a shared cutover fence held through their transaction. Missing, unreadable,
or incomplete state denies admission, including registration and ordinary
queue work with the runner off.

The installation binding authorizes each authenticated database login for
explicit queue and operation pairs. The migration identity owns this mapping.
Use `session_user` and the fixed queue identity, never a caller-supplied role
or a tenant setting, to resolve the mapping. Every operation checks its pair,
including producer and worker registration, scheduling, initial claim,
recovery, and lease-holder mutations. For operations on an existing task or
attempt, check the authorized queue against the locked task's stored queue.
For tenant tasks, use the canonical organization stored with the task.
When the operation has an organization scope, enforce it on the locked task
before returning any payload, issuing a lease, or changing state. This applies
to claim, expired-lease recovery, renewal, completion, failure, and deferral.
Apply the authorized queue and organization predicates before taking any
task row lock, including for an explicit task or attempt identifier. Recheck
the locked task before locking its attempt or returning data. A refused
out-of-scope operation takes neither row lock. An absent binding
for a scoped operation denies access. Fleet access requires an explicit fleet
binding. A lease proves attempt ownership only within the authorized scope. Assessment work also requires the assessment
capability and gate checks for the operation. Deferral of an already held
lease remains available as specified below. Reject an unauthorized request
before writing queue or registration state. Protect the bindings from serving
logins and reconcile them in the same transaction as routine grants.

For tenant work, enqueue checks organization authority before inserting a
task. Resolve the organization from the authoritative business row named by
the typed work identity and persist it with the task. Reject a missing row
or an organization mismatch. The routine constructs typed worker input from
the same canonical organization and work identity it authorizes and
persists. The producer provides no independently writable worker input.
Any other supported arguments are typed and validated for that queue. The
handler derives its tenant scope and business operation from canonical
input. A task with inconsistent stored identity or input cannot dispatch.
A scoped producer or recovery login needs an
explicit enqueue binding for that organization and queue. Fleet-wide
recovery requires a fleet binding for enqueue on that queue. When a
producer serves several organizations, require proof of the authorized
tenant operation in the same transaction as the enqueue. The protected
routine verifies the proof binds the authenticated producer, organization,
queue, typed work identity, and current transaction. Only the trusted
tenant operation can establish the proof after it enforces the principal's
permission and checks the business row. Generic queue callers cannot mint
that proof. A caller-provided organization, role, or tenant setting alone
grants no authority. Refusal aborts the originating tenant operation so
neither business state nor queue state commits. A permitted enqueue commits
or rolls back with that operation on the original connection.

The S2 installer owns one list of exact schema-qualified queue routine
signatures, with argument types, operation, and eligible login classes. It
uses this list for routine grants. The deployment administrator separately
approves and protects a baseline for the installation, authenticated database
login, and provisioning revision before applying the grants and bindings.
That baseline enumerates the exact routine signatures, queue-operation
pairs, and organization scopes for enqueue, recovery, and any other scoped
operation. Record fleet scope explicitly where approved. An authenticated,
rollback-protected provisioning authority outside the served database's
recovery domain records the current approved revision and baseline digest
for each installation and login. Database publication may mirror that
approval. Only the provisioning authority can establish which approval is
current, including after a revocation. The installer and serving logins
cannot derive or overwrite approval from observed bindings or grants.
Before accepting traffic or claiming work, API and worker startup obtain the
current approval from that authority and compare its revision and digest
with the local baseline and the effective grants and bindings from one
committed view under the provisioning fence. A missing, stale, mismatched,
or unverifiable approval, or any missing, changed, or unexpected entry,
refuses readiness, including with the runner disabled. A restored database
cannot make an older approval current. Restore readiness by reconciling
the live grants and bindings with the current approved baseline.

Startup approval does not authorize future protected queue operations. For
each fixed operation, check current approval under the provisioning fence
and require the committed binding, revision, and digest to agree. Order
approval changes against that fence: before the independent authority makes
a withdrawal effective, close admission for the affected login and scope
under the exclusive fence and wait for the affected in-flight transactions
to finish. Keep the closure in effect while local publication is pending.
The authority records the closure and its disposition in rollback-protected
state. Every live admission checks that state and the current approval,
including after reconnect or restore. If the authority or the ordering
cannot be verified, refuse the affected operation. A live session, an
existing lease, or an authentic earlier approval does not override the
closure. Reopen only after the current approval and reconciled bindings
agree. The check applies with the runner disabled. An API-only
producer has only registration and enqueue for its bound queues. An ordinary
worker has no assessment queue pairs. Maintenance-only cleanup never enters
a serving login's allowed set.

The routines may write only the fields their operations own. Set task input,
queue identity, and retention on enqueue and keep them immutable during
worker transitions. Claim, expired-lease recovery, renewal, completion,
failure, and deferral all lock the task row before locking or creating an
attempt row. Keep both locks through the transaction. No protected operation
may hold an attempt lock while acquiring its task lock. Each holder operation
atomically matches the queue, running task, current active attempt, and
lease. After acquiring both locks, sample the live database clock
(`clock_timestamp()`) and require it to be strictly before lease expiry.
A holder operation whose lease expires during the lock wait leaves both
rows unchanged. Renewal keeps that attempt active. Completion, failure, and
deferral close the attempt and invalidate its lease in the same transaction
as the task transition, even when failure schedules another attempt.
Retain ended attempts as history. A delayed operation from an ended attempt
leaves the task, result, and history unchanged. After locking the task,
initial claim requires the requested queue, pending state, no active
attempt, a due time of `created_at + delay <= clock_timestamp()`, and
fewer recorded attempts than the task policy permits. Reclaim checks the
same queue, due time, and attempt budget, and requires a running task with
a current active attempt whose lease has expired at the post-lock database
time. It closes that attempt and installs the replacement lease atomically.
The recovery sweep uses a fixed queue routine that takes the expected queue,
organization, and typed work identity. Before reading any dispatch state, it checks the login's eligibility-read
binding for both the queue and the requested organization. The migration
identity provisions explicit organization scopes. A dedicated fleet recovery
login may have an explicit all-organizations binding for its recovery queue.
An absent scope denies access. A supplied organization, tenant setting, or
work identity cannot grant scope. Match the authorized queue, organization,
and typed work identity in the query.
It returns only whether the matching dispatch is live, scheduled for later,
or eligible for recovery under the same state, due-time, and budget rules.
An exhausted expired dispatch does not count as live. Give this operation
only to recovery sweep identities for their bound queues. An assessment
sweep also requires assessment capability. The routine returns no payload,
attempt details, or result data. Keep SQL fixed, qualify objects,
and use a fixed trusted search path in any owner-executed routine. Install
routines and restrictive grants in the same transaction. Serving identities
have no direct read or write privileges on protected queue data. Reconcile
relation and column grants, including grants on views or other readable
projections, through direct, inherited, assumable, and PUBLIC access.
Remove legacy access before serving traffic. Grant routine execution explicitly and keep task cleanup
and schedule removal with a separate maintenance identity. Recheck effective
privileges, including inherited and default grants, whenever the queue schema
or runtime role bindings change.

#### Provision the ordinary queue authority, admission, and producer keys

> **Version 1.1.0 does not support serving the protected layout.** The server cannot run all of its
> background jobs there. Use one database role, or the owner and API roles with the
> [job queue grants](#job-queue-grants-tenant-schema-only-layout-only). Keep those grants, and do not
> apply `crates/ats-core/src/queue/protected.sql`.

The ordinary queue uses three separately administered capabilities. Provision them
before the protected API or worker starts, and keep the fleet fenced until they agree.

1. **Independent approval authority.** Apply
   `crates/ats-core/src/queue/authority.sql` as a dedicated owner login in a database
   outside the served database's recovery domain. Create one read-only login per
   installation and record it in `queue_approval.reader` with that installation's ID.
   Grant it only `USAGE` on the schema, `SELECT` on `queue_approval.current_approval`,
   and execution of `queue_approval.read_current()`. Serving logins and the migration
   identity never receive access there. In the served database, map the read-only
   login in an owner-only `postgres_fdw` user mapping; the mapping carries that
   login's password and `password_required` stays true. In the served database, as the
   owner, create the foreign objects the routines read:

   ```sql
   CREATE SERVER queue_authority FOREIGN DATA WRAPPER postgres_fdw
       OPTIONS (host '…', port '…', dbname '…');
   CREATE USER MAPPING FOR CURRENT_USER SERVER queue_authority
       OPTIONS (user '<reader login>', password '…');
   CREATE FOREIGN TABLE queue_runtime.current_approval (
       installation_id uuid NOT NULL, login_name name NOT NULL, revision bigint NOT NULL,
       digest bytea NOT NULL, admission_open boolean NOT NULL
   ) SERVER queue_authority OPTIONS (schema_name 'queue_approval', table_name 'current_approval');
   REVOKE ALL ON FOREIGN SERVER queue_authority FROM PUBLIC;
   REVOKE ALL ON queue_runtime.current_approval FROM PUBLIC;
   ```

   Apply `crates/ats-core/src/queue/protected.sql` as the owner in one transaction first
   (it creates the `queue_runtime` schema), then insert the installation row
   `INSERT INTO queue_runtime.installation (installation_id, cutover_revision)
   VALUES (…, 1)`. The routines refuse to run until that row and a matching authority
   approval exist.

2. **Admission.** The installation administrator approves one canonical baseline for
   each serving login: the exact `queue_runtime` routine signatures it may execute,
   its queue-operation bindings, and their organization scopes. Its digest is
   `sha256(convert_to(queue_runtime.effective_baseline(login)::text, 'UTF8'))`.

   *First publication of a login.* As the installation administrator, enroll the
   login with `queue_runtime.enroll_login(installation, login)` (closed, revision 0),
   grant its routines, and insert its bindings. Then run
   `queue_runtime.publish_admission(installation, login, 1, digest)`. In the authority
   database run `queue_approval.publish(installation, login, 1, digest)`, which
   creates the first approval and its pending disposition, then
   `queue_approval.reconcile(installation, login, 1, digest)`. Last, once the cutover
   is complete, run `queue_runtime.reopen_admission(installation, login)`: it
   re-reads the authority under the fence and reopens local admission only when the
   authority is open at the local revision and digest and the actual grants of that
   login still match. It must run as the login that owns the foreign table.

   *A new revision.* Withdraw first: run `queue_runtime.close_admission`, which
   takes the exclusive fence and drains in-flight readers, then
   `queue_approval.withdraw` in the authority database. `queue_approval.publish`
   refuses an open entry. Then publish the next revision locally and in the authority,
   reconcile it, and reopen as above.

   Admission stays closed across a failed publication. A restored or reconnected
   database cannot make an older approval current: reconcile the exact revision and
   digest again.

3. **Producer keys and the stage-entry budget.** For each producer login, generate a
   random 32-byte MAC key and a random key-generation UUID. Store them in the
   application's secret configuration for that login, and insert only the verifier row
   `INSERT INTO queue_runtime.producer_key (login_name, generation, mac_key) VALUES (…)`
   as the migration identity. Serving SQL never reads the key material; the trusted
   application mints the single-use proof with it. Rotate by inserting a new
   generation for the same login, updating the application secret, and deleting the
   old row after the in-flight transactions drain. Set the stage-entry execution
   budget once with `SELECT queue_runtime.set_stage_entry_policy(interval '…')`, sized
   as the application's `StageEntryPolicy` computes; enqueue fails until it is set.
   Never log the key, the proof, or the password.

4. **Legacy cutover.** While serving is closed, run as the owner
   `SELECT * FROM queue_runtime.reconcile_legacy(installation)` (Rust:
   `queue::cutover::reconcile_legacy`). It promotes the pending legacy tasks whose
   envelope proves their identity and quarantines the rest. Retire each quarantined
   task with `SELECT queue_runtime.retire_quarantined(installation, task)`. Repeat until
   nothing is quarantined, then commit with
   `SELECT queue_runtime.complete_cutover(installation, revision)`. It fails while a
   quarantine, a running legacy task or an unverifiable pending task remains.
   A deferral is not an attempt: it removes the attempt row, so a deferred task keeps no
   attempt history.

Run the API and the workers as `talvoro_api`, and let only the owner migrate:

```sh
DATABASE_URL=postgres://talvoro_api:…@db.example.com/veytor
VEYTOR_MIGRATE_ON_START=false
```

Erasure and the retention sweeper (consent and privacy spec §7.6, §7.8) only insert into the
append-only tables: they write `withdrawn` and `expired` consent rows and audit rows, and never
change or delete one. They need no privilege beyond the ones above.

### Assessment signing registry and maintenance gate

> **Not in version 1.1.0.** The signing registry, the maintenance gate and the release parts, with
> their roles and the `ats-api provision-assessment` command, are for a later release. See
> [Scope in 1.1.0](../adr/0013-assessment-runner-and-finalization.md#scope-in-110).
>
> **Version 1.1.0 does not support serving the protected layout.** The server cannot run all of its
> background jobs there. Use one database role, or the owner and API roles with the
> [job queue grants](#job-queue-grants-tenant-schema-only-layout-only). Keep those grants, and do not
> apply `crates/ats-core/src/queue/protected.sql`.

When the assessment runner is enabled, provision the signing registry as specified in
[ADR 0013 §A1](../adr/0013-assessment-runner-and-finalization.md#a1-a-credential-for-one-submission).
Keep its tables and routines in their own non-public schema, owned by a dedicated non-login
role. The bulk and default grants above apply to `public` only. Never extend them to the
registry schema. Revoke public privileges on that schema and its objects, including default
public execution on registry routines. Grant schema usage and execution of the fixed
lock-and-read routine to the API and worker roles. Reserve rotation for the operator maintenance
role. Runtime roles cannot inherit or assume either the owner or maintenance role.
Create or replace registry routines and apply their restrictive grants in the same
transaction. No committed definition may grant rotation to a runtime role.

Apply the same schema and ownership restrictions to the assessment maintenance gate.
Every runtime identity can execute the fixed gate routine that acquires the
transaction's shared fence and then reads the committed gate state, incident
identifier, and transition revision. With an advisory fence, use separate SQL
statements at READ COMMITTED and verify that the routine takes a fresh snapshot
for the read. Only runtime identities recorded as delivery workers also receive
the two fixed fleet admission routines below. Require equivalent post-acquisition visibility for any other locking
design. Apply the same visibility rule to operator transitions under the exclusive
fence. If a fresh read cannot be established, keep the operation paused. Runtime
identities have no direct access to gate tables or transition routines.
Grant the operator the transition, configuration, rotation, and recovery
routines below. Grant confirmation reservation, confirmation execution, and
both admission-resume actions only to the isolated release service. The
operator transition dispatcher cannot stage or complete admission resume.
Install gate routines and their restrictive grants together.
Runner writes and scoring transactions acquire the maintenance fence and read the
gate before taking cutoff admission or tenant row locks. They hold the fence
through commit or rollback. The receipt and finalization transactions of a late
write each follow this order.

#### Provision the protected roles

The production layout adds dedicated registry, gate, and deletion schema owners,
along with separate operator, validator, release, and deletion reconciler logins.
Select the layout in the deployment procedure. For a tenant-schema-only
installation, run `ats-api migrate` without provisioning protected roles.
For a protected installation, bootstrap the target database, run
`ats-api migrate` to install the shared tenant schema, then run the S2
installer `ats-api provision-assessment` with the same migration connection.
The bootstrap records the protected layout and exact role bindings in the
target database. The installer and protected startup read these records. The layout
does not depend on `ASSESSMENT_RUNNER_ENABLED`.

PostgreSQL role names are cluster-wide. Use distinct role names for every
independently administered installation sharing a cluster, including the
migration and runtime identities. The schema and routine names below are fixed
within each database. Run the one-time bootstrap as the database administrator
connected to the target database. Set the following `psql` variables to that
installation's role names using `--set=name=value` and run the bootstrap with
`--set=ON_ERROR_STOP=1`. The SQL interpolates the role names as quoted identifiers.
For distinct API and worker logins, repeat the runtime grants and revokes for
each login and include each in the recorded runtime role array. Record the
subset that runs invitation delivery as delivery worker roles. This example
uses one combined API and worker login. Provision the operator, validator, and release credentials separately
outside this script, along with the deletion reconciler credential. Give the
reconciler credential only to the admission reconciliation service. Give the validator and release credentials only to
their respective services. Restrict database authentication for the release
login to the release service identity and network path. Installers must
verify this boundary before the protected deployment is eligible for release.

```text
registry_owner   talvoro_assessment_registry_owner
gate_owner       talvoro_assessment_gate_owner
operator_role    talvoro_assessment_operator
validator_role   talvoro_assessment_validator
release_role     talvoro_assessment_release
deletion_owner   talvoro_deletion_owner
deletion_reconciler talvoro_deletion_reconciler
migration_role   talvoro_owner
runtime_role     talvoro_api
```

These are example values for one installation. A fresh bootstrap must fail
if one of its new protected role names already exists. An upgrade reconciles
only the roles already recorded for that database.

```sql
BEGIN;
CREATE ROLE :"registry_owner" NOLOGIN NOINHERIT
    NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE NOREPLICATION;
CREATE ROLE :"gate_owner" NOLOGIN NOINHERIT
    NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE NOREPLICATION;
CREATE ROLE :"operator_role" LOGIN NOINHERIT
    NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE NOREPLICATION;

CREATE ROLE :"validator_role" LOGIN NOINHERIT
    NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE NOREPLICATION;

CREATE ROLE :"release_role" LOGIN NOINHERIT
    NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE NOREPLICATION;
ALTER ROLE :"release_role" IN DATABASE :"DBNAME" SET transaction_timeout = '5s';

CREATE ROLE :"deletion_owner" NOLOGIN NOINHERIT
    NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE NOREPLICATION;
CREATE ROLE :"deletion_reconciler" LOGIN NOINHERIT
    NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE NOREPLICATION;
CREATE SCHEMA privacy_deletion AUTHORIZATION :"deletion_owner";
REVOKE ALL ON SCHEMA privacy_deletion FROM PUBLIC;
ALTER DEFAULT PRIVILEGES FOR ROLE :"deletion_owner"
    REVOKE EXECUTE ON ROUTINES FROM PUBLIC;
GRANT :"deletion_owner" TO :"migration_role"
    WITH ADMIN FALSE, INHERIT FALSE, SET TRUE;

CREATE SCHEMA assessment_registry AUTHORIZATION :"registry_owner";
CREATE SCHEMA assessment_gate AUTHORIZATION :"gate_owner";
REVOKE ALL ON SCHEMA assessment_registry, assessment_gate
    FROM PUBLIC, :"runtime_role", :"operator_role", :"validator_role", :"release_role";
GRANT USAGE ON SCHEMA assessment_registry, assessment_gate
    TO :"runtime_role", :"operator_role";
GRANT USAGE ON SCHEMA assessment_gate TO :"validator_role", :"release_role";
GRANT USAGE ON SCHEMA assessment_registry TO :"gate_owner";

-- New routines otherwise grant EXECUTE to PUBLIC. Revoke the global defaults
-- within this database for each actual creator.
ALTER DEFAULT PRIVILEGES FOR ROLE :"registry_owner"
    REVOKE EXECUTE ON ROUTINES FROM PUBLIC;
ALTER DEFAULT PRIVILEGES FOR ROLE :"gate_owner"
    REVOKE EXECUTE ON ROUTINES FROM PUBLIC;

-- The migration login can SET ROLE explicitly during installation.
GRANT :"registry_owner", :"gate_owner"
    TO :"migration_role" WITH ADMIN FALSE, INHERIT FALSE, SET TRUE;
REVOKE :"registry_owner", :"gate_owner",
    :"operator_role", :"validator_role", :"migration_role" FROM :"runtime_role";
REVOKE :"registry_owner", :"gate_owner", :"validator_role",
    :"migration_role" FROM :"operator_role";
REVOKE :"registry_owner", :"gate_owner", :"operator_role",
    :"migration_role" FROM :"validator_role";
REVOKE :"release_role" FROM :"runtime_role", :"operator_role", :"validator_role";
REVOKE :"registry_owner", :"gate_owner", :"operator_role", :"validator_role",
    :"migration_role", :"runtime_role" FROM :"release_role";

CREATE SCHEMA assessment_installation AUTHORIZATION :"migration_role";
SET LOCAL ROLE :"migration_role";
CREATE TABLE assessment_installation.binding (
    singleton boolean PRIMARY KEY CHECK (singleton),
    layout text NOT NULL CHECK (layout = 'protected_roles'),
    migration_role name NOT NULL,
    registry_owner name NOT NULL,
    gate_owner name NOT NULL,
    operator_role name NOT NULL,
    validator_role name NOT NULL,
    release_role name NOT NULL,
    runtime_roles name[] NOT NULL CHECK (cardinality(runtime_roles) > 0),
    delivery_worker_roles name[] NOT NULL
        CHECK (delivery_worker_roles <@ runtime_roles)
);
INSERT INTO assessment_installation.binding
VALUES (true, 'protected_roles', :'migration_role', :'registry_owner',
        :'gate_owner', :'operator_role', :'validator_role', :'release_role',
        ARRAY[:'runtime_role'::name], ARRAY[:'runtime_role'::name]);
REVOKE ALL ON SCHEMA assessment_installation
    FROM PUBLIC, :"runtime_role", :"operator_role", :"validator_role", :"release_role";
REVOKE ALL ON TABLE assessment_installation.binding
    FROM PUBLIC, :"runtime_role", :"operator_role", :"validator_role", :"release_role";
GRANT USAGE ON SCHEMA assessment_installation TO :"runtime_role";
GRANT SELECT ON TABLE assessment_installation.binding TO :"runtime_role";
SET LOCAL ROLE NONE;

-- The database administrator owns the deletion installation binding.
CREATE SCHEMA privacy_deletion_installation;
REVOKE ALL ON SCHEMA privacy_deletion_installation FROM PUBLIC;
CREATE TABLE privacy_deletion_installation.binding (
    singleton boolean PRIMARY KEY CHECK (singleton),
    deletion_owner name NOT NULL,
    reconciler_role name NOT NULL,
    CHECK (deletion_owner <> reconciler_role)
);
INSERT INTO privacy_deletion_installation.binding
    (singleton, deletion_owner, reconciler_role)
VALUES (true, :'deletion_owner', :'deletion_reconciler');
CREATE TABLE privacy_deletion_installation.capability (
    login_role name NOT NULL,
    operation text NOT NULL CHECK (operation IN ('dispatch', 'policy_write')),
    domain text NOT NULL CHECK (domain <> ''),
    organization_id uuid NOT NULL,
    PRIMARY KEY (login_role, operation, domain, organization_id)
);
REVOKE ALL ON ALL TABLES IN SCHEMA privacy_deletion_installation FROM PUBLIC;
GRANT USAGE ON SCHEMA privacy_deletion_installation
    TO :"migration_role", :"deletion_owner";
GRANT SELECT ON ALL TABLES IN SCHEMA privacy_deletion_installation
    TO :"migration_role", :"deletion_owner";
COMMIT;
```

Before provisioning, the database administrator inserts the approved
capabilities in `privacy_deletion_installation.capability` while deletion
and affected policy writes remain paused. Insert the actual login, one
operation, its owning domain, and the organization's UUID for each approved
tuple using a parameterized insert. Repeat for each authorized organization.
For example, with an approved `organization_id` and `deletion_domain` supplied
as quoted `psql` values:

```sql
INSERT INTO privacy_deletion_installation.capability
    (login_role, operation, domain, organization_id)
VALUES (:'runtime_role', 'dispatch', :'deletion_domain', :'organization_id'::uuid),
       (:'runtime_role', 'policy_write', :'deletion_domain', :'organization_id'::uuid);
```

Use separate login tuples where deployment roles differ. The reconciler
gets its separate identity from the singleton and receives no dispatch or
policy-write tuples. The installer verifies the exact expected capability
set against the approved deployment, and validates role existence,
ownership, and effective membership. A missing capability grants no
authority. A fresh database without authorized organizations starts with
an empty mapping and cannot dispatch or change protected policy for an
organization until its approved entries are installed and validated.

Use protected onboarding for each new organization, including the first
organization on an empty installation. The database administrator records
an approved, single-use reservation with the organization UUID, initial
business-unit country, and the exact approved capability tuples. The
organization UUID is chosen and committed in the reservation before the
bootstrap operation uses it. Stage only that organization's tuples in the
administrator-owned installation mapping and keep the organization inactive.
The reservation and staged tuples confer no serving authority.

The administrator invokes a fixed protected bootstrap operation bound to
that reservation. Under the organization's policy fence, the operation
uses the reserved UUID and creates the organization, its first business
unit and policy inputs, and its owner in one transaction. It records
completion in the same transaction. Keep the existing bootstrap input
validation and slug uniqueness. A conflicting slug or a failed bootstrap
leaves the tenant inactive. Retries reconcile the committed outcome by
reservation and cannot create a second tenant, owner, or business unit.
Ordinary serving identities cannot invoke this operation, write the
reservation or capability mapping, or use the existing direct bootstrap
writes in the protected layout. The single-role layout retains its
existing bootstrap path.

After the bootstrap commits, the database administrator runs the
installation grant reconciler for the approved reservation. Reconcile the
schema usage and exact routine signatures from the deletion privilege
matrix, using the union of active tuples, grant-installed inactive tuples,
and the exact approved tuples for this reservation. Mark only this
reservation's tuples grant-installed in the same transaction that installs
the effective grants. Provisioning, startup verification and activation
use the same installation fence. For startup and activation, acquire that
fence first, then read the expected tuples and effective grants from the
same freshly committed provisioning view while holding the fence. In
PostgreSQL 17, use a separate Read Committed statement after acquisition
for the comparison. Discard any view obtained before the wait. Hold the
fence through startup verification or activation commit, respectively.
The expected grants are the union of active and grant-installed tuples.
A staged tuple whose grants have yet to commit contributes nothing to that
union. A rollback
preserves both the previous expected set and the previous effective set.
The routines require an active tenant and a matching active tuple before
doing tenant work, including when its login already has the routine grant.

In a separate transaction, verify the committed bootstrap, exact grant-installed
tuples, and effective grants with the same privilege matrix. Activate the
organization through the fixed administrator operation under the same
tenant fence. Serialize grant reconciliation, capability changes, and
activation on the installation's protected provisioning state. Activation
rechecks the verified scope, installed tuples, and effective grants before
committing the active state. A missing or mismatched grant keeps that
tenant inactive. The protected API and workers
admit traffic and claim work for that tenant only after activation
commits. The deletion operations also require active state and the
matching capability tuple. A failed or interrupted stage can be retried
without granting authority, and already-active organizations remain
available. Follow the failover rules below for the onboarding writes that
affect deletion authority. Use a
fixed self-check for serving startup and a fixed privilege projection for
the validator. Neither path grants direct access to the binding tables.

On an existing deployment, reconcile the same ownership, membership, and
default-privilege state before applying the assessment migration. Remove any
broad default grants for these creators, both database-wide and in the protected
schemas. Check effective access through intermediate roles as well. Runtime, operator, and validator may not assume the migration login or
either schema owner. Verify the operator, validator, and release identities cannot inherit or
assume one another, including through intermediate roles. Verify that the
release login has no alternate path to additional protected privileges and
that serving identities cannot inherit or assume it.
The database administrator and the explicitly authorized migration login are the
provisioning identities. The operator alone can request signing rotation or stage a gate release.
The release service can reserve and confirm an eligible staged release and
execute the two fixed admission-resume actions for that release.

Run `ats-api provision-assessment` as the recorded migration login, with
`DATABASE_URL` pointing at the bootstrapped database. The installer takes a
database-local transaction lock, reads the singleton from the fixed
`assessment_installation.binding` table, and verifies the table and schema
ownership and effective privileges. It verifies that each recorded role
exists, the privileged and runtime roles are distinct, the delivery worker
roles are a nonempty subset of the runtime roles for an enabled deployment,
the migration identity matches
`session_user`, and the schema owners match the record. Missing or
inconsistent bindings fail before it changes any protected objects. Use
fixed SQL for object names and PostgreSQL `format('%I', role_name)` for
validated role identifiers in DDL that needs them. Embedded SQLx
migrations do not expand `psql` variables. The following SQL illustrates
the grants the installer applies using the recorded bindings. It is
not a separate operator step. Run all protected object creation, ACL
reconciliation, and validation in the installer transaction, using
`SET LOCAL ROLE` to create each object as its schema owner. Repeat this
step for upgrades while the fleet is paused. The installer reconciles
the existing layout without resetting the signing registry or the gate. Use fixed, schema-qualified, narrowly
scoped `SECURITY DEFINER` routines with `SET search_path = pg_catalog, pg_temp`.
The routines qualify every application object they reference. They accept
typed values and do no caller-controlled SQL. Apply the ACLs below inside
the same installer transaction, while acting as the respective schema owner.
The routine identities below are the deployment contract for S2.

```sql
SET LOCAL ROLE :"registry_owner";
REVOKE ALL ON ALL TABLES IN SCHEMA assessment_registry
    FROM PUBLIC, :"runtime_role", :"operator_role", :"validator_role", :"release_role";
REVOKE ALL ON ALL SEQUENCES IN SCHEMA assessment_registry
    FROM PUBLIC, :"runtime_role", :"operator_role", :"validator_role", :"release_role";
REVOKE ALL ON ALL ROUTINES IN SCHEMA assessment_registry
    FROM PUBLIC, :"runtime_role", :"operator_role", :"validator_role", :"release_role";
GRANT EXECUTE ON FUNCTION assessment_registry.lock_and_read()
    TO :"runtime_role", :"gate_owner";
GRANT EXECUTE ON FUNCTION assessment_registry.rotate(bigint, bytea, text)
    TO :"gate_owner";

SET LOCAL ROLE :"gate_owner";
REVOKE ALL ON ALL TABLES IN SCHEMA assessment_gate
    FROM PUBLIC, :"runtime_role", :"operator_role", :"validator_role", :"release_role";
REVOKE ALL ON ALL SEQUENCES IN SCHEMA assessment_gate
    FROM PUBLIC, :"runtime_role", :"operator_role", :"validator_role", :"release_role";
REVOKE ALL ON ALL ROUTINES IN SCHEMA assessment_gate
    FROM PUBLIC, :"runtime_role", :"operator_role", :"validator_role", :"release_role";
GRANT EXECUTE ON FUNCTION assessment_gate.lock_and_read()
    TO :"runtime_role", :"operator_role";
-- In this example the runtime login also runs invitation delivery.
GRANT EXECUTE ON FUNCTION assessment_gate.register_delivery_worker(bytea)
    TO :"runtime_role";
GRANT EXECUTE ON FUNCTION assessment_gate.admit_delivery_worker(uuid)
    TO :"runtime_role";
GRANT EXECUTE ON FUNCTION assessment_gate.read_pending_delivery_worker(uuid)
    TO :"validator_role";
GRANT EXECUTE ON FUNCTION assessment_gate.activate_delivery_worker(uuid)
    TO :"validator_role";
GRANT EXECUTE ON FUNCTION assessment_gate.read_delivery_drain(bigint, uuid, bigint)
    TO :"validator_role";
GRANT EXECUTE ON FUNCTION assessment_gate.record_delivery_drain(bigint, uuid, bigint, uuid, uuid[])
    TO :"validator_role";
GRANT EXECUTE ON FUNCTION assessment_gate.transition(text, bigint, uuid, text)
    TO :"operator_role";
GRANT EXECUTE ON FUNCTION assessment_gate.configure_deployment(bigint, uuid, bigint, text)
    TO :"operator_role";
GRANT EXECUTE ON FUNCTION assessment_gate.rotate_signing(bigint, uuid, bigint, bigint, bytea, text)
    TO :"operator_role";
GRANT EXECUTE ON FUNCTION assessment_gate.read_release_state()
    TO :"operator_role";
GRANT EXECUTE ON FUNCTION assessment_gate.reserve_release_attempt(bigint, uuid, uuid)
    TO :"release_role";
GRANT EXECUTE ON FUNCTION assessment_gate.confirm_release(bigint, uuid, uuid, uuid)
    TO :"release_role";
GRANT EXECUTE ON FUNCTION assessment_gate.stage_admission_resume(bigint, uuid, uuid, uuid)
    TO :"release_role";
GRANT EXECUTE ON FUNCTION assessment_gate.confirm_admission_resume(bigint, uuid, uuid)
    TO :"release_role";
GRANT EXECUTE ON FUNCTION assessment_gate.begin_validation(bigint, uuid)
    TO :"validator_role";
GRANT EXECUTE ON FUNCTION assessment_gate.finish_validation(bigint, uuid, uuid, boolean)
    TO :"validator_role";
GRANT EXECUTE ON FUNCTION assessment_gate.begin_resume_validation(bigint, uuid, uuid)
    TO :"validator_role";
GRANT EXECUTE ON FUNCTION assessment_gate.finish_resume_validation(bigint, uuid, uuid, uuid, boolean)
    TO :"validator_role";
SET LOCAL ROLE NONE;
GRANT USAGE ON SCHEMA public TO :"gate_owner";
GRANT SELECT (status) ON public.assessment_submissions
    TO :"gate_owner";
```

The operator requests signing rotation through `assessment_gate.rotate_signing`.
It accepts the expected gate revision, incident, configuration revision and
signing generation, then the new key fingerprint and canonical origin. It
acquires and freshly reads the gate under the exclusive maintenance fence
before calling the private registry routine with the exclusive generation
lock. It requires the matching closed incident and changing deployment
revision to be visible from an earlier committed transaction. The protected
configuration row records the database's top-level transaction ID
(`pg_current_xact_id()`, stored as `xid8`) when that changing revision is
created. The rotation routine refuses if the stored ID is missing or equals
its current top-level ID, including under a savepoint. During a planned
change it also requires a completed drain with zero started attempts.
Beginning deployment changes already disqualifies planned abort. For the
first registry record, the installer commits the closed installation state
and initial changing revision with that same transaction stamp. A later
transaction may use the rotation entry point with expected generation zero
only for the uninitialized singleton. The registry never returns to
generation zero. The installer assigns the closed installation state its own
incident ID and initial transition revision. It preserves both across retries.
With the first generation committed and the intended deployment observable,
the operator marks that same changing configuration stable. The validator
records fresh successful evidence for its exact bindings. The operator
stages the first protected release through the gate transition. The
authorized deployment controller requests confirmation through the private
release service. The operator reads back the exact committed release and
verifies the deployment still matches before running both admission-resume
transitions. The first release can be staged only from the closed
installation incident, with the same fresh zero-started and evidence
checks as planned resume. The initial closed state cannot admit
runner or scoring traffic. The gate transition takes the expected state, expected revision, incident identifier,
and requested transition. The core operation is the supported operator entry
point. The database routine enforces the boundary for every invocation. It
rejects isolation other than READ COMMITTED, acquires the exclusive fence in
a separate statement before reading current state, then checks the expected state, revision, and incident under the fence.
A planned abort reopens start admission while preserving existing attempts.
Use it only before deployment changes begin. It refuses once the deployment
revision has advanced since the planned close. A successful planned resume
requires a completed drain and validated deployment. An emergency reopen
requires committed cancellation and validated deployment. Both operations
check the matching closed state, incident, and revision and verify that no
started attempts remain across organizations. The `release_installation` transition matches only the initial closed
installation state. Each transition refuses a request for a different kind
of closure.

Before applying a fleet, release, signing, or privilege change during a
closed incident, the deployment controller commits an increment of the
durable deployment configuration revision under the exclusive gate fence
and records the intended deployment in its manifest for that revision.
The increment invalidates earlier observations and marks the revision
as changing. While changing, keep traffic fenced and refuse validation
and release. Staff issuance, stage-entry issuance, delivery claims and claim
recovery, and the final delivery guard must each require open admission
under the shared maintenance fence before taking signing or tenant locks
(ADR 0013 A1). This check applies to a still-running or restarted process
with matching signing settings.

Before the controller invokes `configure_deployment` to begin changes,
close admission and establish that the previous serving fleet cannot still
hand off an invitation. A delivery worker calls `register_delivery_worker(public_key bytea)`
once per process to create and commit a pending registration. Under the shared
maintenance fence the routine requires open admission and checks that
`session_user` is a recorded delivery worker role. It creates a unique
database-issued registration ID and an independent unguessable handle
bound to that login. The registering process supplies the public key of
a fresh process-local Ed25519 signing key and keeps the private key in memory.
The routine rejects malformed or invalid public keys before creating a row.
Store the public key immutably with the registration, its current gate and
deployment revisions, and its top-level transaction ID. The worker
keeps the handle in process memory and
never shares or logs it. The protected inventory and the validator's
snapshot expose the registration ID without the handle.

The validator alone can call `read_pending_delivery_worker(registration_id uuid)`.
Under the shared maintenance fence it freshly checks open admission and returns
only the matching pending registration ID, public key, bound login, and gate
and deployment revisions. The registration must belong to the current revisions
and be visible from an earlier committed transaction. The result contains no
admission handle. The supervisor reads that committed binding through the
validator. Over an authenticated process-instance channel, it verifies
the signature over a fresh single-use challenge bound to the registration
ID, process identity, login, and deployment generation. Verify that the
authenticated process identity matches the signed identity. The supervisor
records the proof and immutable binding durably. A shared login alone grants
no proof of ownership. The validator checks that proof against the committed
registration and verifies that the process is serving in the current
deployment. Only the validator can call `activate_delivery_worker(registration_id)`. The routine
takes the shared maintenance fence, checks open admission and the current
gate and deployment revisions, and activates only a matching pending
registration visible from an earlier committed transaction. Record the
activation and its top-level transaction ID in the same transaction.
Activation commits before the registration can admit a handoff. Keep the supervisor's
binding available until the registration is retired, even after process exit
or supervisor restart. Repeating activation for the same registration cannot
change the binding or reactivate a retired registration.

The worker calls `admit_delivery_worker(handle)` in the final guard
transaction before signing and tenant locks. The routine takes the shared
fence, freshly checks open admission, and requires a committed live
activated registration bound to the caller's login and handle. Activation
from the guard's own top-level transaction is ineligible. Hold the fence through
the final guard commit. The routine grants no tenant access or authority to
change the gate. A worker tracks each in-flight handoff from before entering
the guard until the provider call returns or the worker abandons the send
with no continuation that can invoke the provider. The worker disables
new handoffs before reporting drain and never reuses a drained registration.
Restarts register again. Closure takes the exclusive fence and freezes a
snapshot of all activated live registrations across replicas and deployment
generations. Any instance admitted before closure is included. The same
closure transaction retires pending registrations, which had no authority
to admit handoffs. Activation racing closure either commits before the
snapshot and is included or is refused. Keep activated registrations in the
inventory until the database can retire them based on committed drain
evidence. Preserve the closed snapshot through subsequent configuration
revisions while the gate stays continuously closed.

The validator calls `read_delivery_drain(gate_revision, incident,
configuration_revision)` under the shared fence to read the exact closed
snapshot ID and its registration IDs. The validator independently verifies
drain or irreversible termination for each registration through the
deployment supervisor. Require authenticated per-process evidence bound to
the registration and the closed snapshot. A drain acknowledgment confirms
that the registration is permanently disabled on that process, even if a
planned abort later lets that process start using a fresh registration.
The supervisor binds registration
IDs to authenticated process instances and deployment generations. Use
that binding to verify the sender of each drain acknowledgment, even when
workers share a database login. A reported process ID or an acknowledgment
from another instance cannot establish drain. An expired lease, an empty
database activity view, or the absence of active provider calls cannot
establish quiescence.

The validator calls `record_delivery_drain(gate_revision, incident,
configuration_revision, snapshot_id, verified_registration_ids)` after
those checks. Under the exclusive fence this fixed routine freshly checks
the closed incident, revisions, and snapshot, and requires the verified set
to equal the snapshot exactly, with no missing, unknown, null, or duplicate
IDs. It records the result with the database's top-level transaction ID.
Even an empty snapshot requires an explicit record. The operator and runtime
cannot write or supply evidence. The phase-entry routine accepts a
matching record visible from an earlier committed transaction and rejects
one stamped with its own transaction ID. It retires covered live
registrations in the phase change transaction so old handles cannot admit
work after reopening. Repeat evidence checks after controller restart.
Keep the durable gate closed during deployment, including for replacement
workers. A planned abort before phase entry preserves in-flight attempts.
An instance that already stopped accepting handoffs stays stopped and must
register afresh before serving again. The validator can verify that the
old registration is permanently disabled when a later closure includes it.
The provider call remains outside the database transaction.

The controller marks the revision stable under the same fence
only after all changes complete and the intended deployment is observable.
The operator uses `configure_deployment` with the expected closed transition
revision, incident, current configuration revision, and requested phase
transition. Before beginning changes for either closure mode, the routine
acquires the exclusive fence, freshly checks the incident and revisions,
and verifies committed validator evidence covering every instance in the
bound inventory snapshot. For a planned drain it also uses the
system-scoped zero-started check across organizations described below.
Missing or mismatched drain evidence or a remaining started attempt in a
planned drain leaves the phase, revision, and evidence unchanged. A
remaining attempt can finish and planned abort stays available. Beginning
changes advances the revision and invalidates current evidence. If a
further configuration change is needed while the same gate remains
continuously closed, the validator must bind its drain evidence to the
new transition's current configuration revision before that transition. Completing changes requires the matching changing revision and
marks it stable. Stale requests leave the record unchanged. In any
transaction using both fences, take the maintenance fence first. Validation
and release hold the shared registry lock through commit. The gate owner
has schema usage and execution of the fixed lock-and-read and private
rotation routines. It has no direct registry table grants. The operator
has no execution grant on the registry rotation routine, directly or
through another role. Keep deployment changes serialized through the controller
until service resumes. An out-of-band or uncertain change requires another
revision and fresh validation before release.

Use a separate validator identity to check the intended serving release,
fleet, signing state, and effective privileges while public traffic is
paused. Under the exclusive fence, `begin_validation` checks the matching
closed incident and the stable configuration revision. It replaces any
earlier run and clears any pending release that reserved it in the same
transaction. It records a unique run ID, the current signing generation,
the deployment revision, and the database clock time before the probes.
The validator checks the observed deployment against the manifest for that
revision, including release and fleet identity. It records the result
via `finish_validation` with the incident, transition revision, and run ID.
Missing, failed, timed-out, or unverifiable checks cannot produce a successful
result. Completion holds the same fence, requires unchanged bindings and a
stable configuration, and records the result at most once per run. The gate
owner stores that result in the protected gate schema. Only the validator
can begin or finish validation. Only the operator can stage a release.
The validator, operator, and release login have no direct access to the
validation table.

First installation release, planned resume, and emergency reopen first stage
a release under the exclusive gate fence. Compare the successful validation result with the
current incident, transition revision, deployment revision, and signing
generation. Check for started attempts, then check live database time
against the original probe-start deadline. The transaction records the
pending release, stamps it with the database's current top-level transaction
ID, and reserves that result in the same write while admission stays closed.
Rollback leaves the gate unchanged.

The deployment controller requests confirmation through a private release
service entry point that accepts only the expected gate revision, incident,
and validation run ID. Authenticate and authorize the exact deployment
controller workload identity for this installation before opening a database
connection. Deny other identities, including authenticated internal workloads.
The service owns the exclusive database credential. It first executes the fixed
`reserve_release_attempt` statement in its own transaction. Under the exclusive
gate fence and a fresh read, the routine checks the staged identity and
deadline, requires committed staging, and creates one durable reservation
per staging. A uniqueness constraint binds the reservation to the staging
identity. Record the reservation's top-level transaction ID. Only the request
that creates it and receives a definite commit
acknowledgment may use the returned attempt ID. Never return the ID on an
existing reservation or expose it to callers. If the reservation outcome is
uncertain, do not dispatch confirmation.

The winning service request executes the fixed, parameterized
`confirm_release` statement once on a fresh, unshared connection with
implicit transaction completion. The service uses no automatic retries for
that statement. The operator and other callers cannot pass SQL, change
connection settings, manage either transaction, or connect with the release
credential.

Configure [PostgreSQL 17's `transaction_timeout`](https://www.postgresql.org/docs/17/runtime-config-client.html#GUC-TRANSACTION-TIMEOUT)
at five seconds for that login in the target database before the
confirmation transaction starts. Verify the effective setting on the
release connection and require the routine to observe a nonzero limit no
greater than five seconds. Require `max_prepared_transactions = 0` on the
protected database server and verify it at provisioning and startup.
Staging, validation, confirmation reservation, and confirmation use separate
transactions. The confirmation routine requires the recorded release login as
`session_user`, takes the same fence, and freshly reads the pending release
and its committed reservation. It requires a matching attempt ID and refuses
if either recorded transaction ID is missing or equals its current top-level
ID, including under a savepoint.
A matching pending row read from another transaction under READ COMMITTED
establishes that staging committed. Check database time after that read and
require it to be strictly before the original 60-second deadline. Recheck
the configuration phase, revisions, and signing generation while fenced.
Require the specified run to remain the current successful validation and
to be reserved by this pending release. Completion consumes the evidence, records the committed release identity
and its incident, staging and open gate revisions, deployment revision,
and signing generation. In the same transaction it records the open gate
revision with a durable admission pause bound to that release and its
deployment. The deadline bounds the observation of committed staging.
A timely observation authorizes only this bounded confirmation transaction. A confirmation that times out before committing
rolls back. The committed reservation remains spent even when confirmation
rolls back or never starts. Duplicate deliveries and restarted service
instances cannot obtain authority to confirm that staging.
After restart, timeout, or any uncertain outcome, keep ingress and consumers
paused while the operator reads `read_release_state()`. This fixed read-only
routine takes the shared gate fence and reads fresh committed state. It
returns the gate state, durable pause state, incident and transition revision, configuration phase
and revision, the current signing generation, and the pending or last
committed release identity and its bindings. For a pending release, also
return whether a reservation exists, omitting the attempt ID. Read the registry under its
shared lock after the gate fence. Return no tenant rows, credentials, or
probe details. The operator reads back the exact committed release. The independent
deployment validator starts a separate run using
`begin_resume_validation(open_revision, incident, release_id)`. Under the
exclusive gate fence this reads the committed paused release and captures
its deployment revision, signing generation, and authoritative fleet
revision and membership. After begin commits, probe that live fleet and
commit the result through
`finish_resume_validation(open_revision, incident, release_id, run_id, passed)`.
Finish rechecks the bindings under the fence and records a terminal result
for the current run. A new run supersedes older evidence. The 60-second
validity window starts at begin, using database time.

The operator requests each admission-resume action through the isolated
release service. The service authenticates and authorizes the deployment
controller workload before database access. Only the service can use the
recorded release login to execute these two signatures. Operator, validator,
and runtime logins have no direct or indirect execution path, including
through the generic operator transition or another privileged routine.

The service owns each transaction from start through commit or rollback.
Each action runs one fixed statement with implicit transaction completion
on a fresh, unshared service connection under READ COMMITTED, using the same five-second PostgreSQL
transaction timeout and prepared-transaction restriction as release
confirmation. Service callers supply typed identifiers only and cannot
control SQL, session settings, or transaction completion. Both routines verify the recorded release login as `session_user` and
require an effective nonzero timeout no greater than five seconds. The
service verifies that limit before dispatch. If the timeout, session, or transaction
boundary cannot be enforced, keep admission paused.

The first action calls
`stage_admission_resume(open_revision, incident, release_id, run_id)`.
Under the exclusive gate fence it checks the exact incident, open
revision, release identity, stable deployment revision, signing generation,
and fleet revision and membership. It requires successful, current, unused
validator evidence from an earlier committed transaction and checks its
freshness after acquiring the fence. The controller records fleet changes
under this fence before changing the serving fleet, so a change invalidates
prior evidence. The first action consumes the result and stages the
admission-resume request while leaving the pause set. It records the
evidence deadline and the request's top-level transaction ID, advances the
revision, and commits. Operator and release logins cannot record fleet
evidence. The validator cannot resume admission.

After staging commits, the service calls
`confirm_admission_resume(staged_revision, incident, release_id)`
at the staged revision in a separate transaction. Under the exclusive fence, it rechecks
all release and fleet bindings and the identity of the consumed validation.
It must observe the staged request in committed state and read database
time strictly before the recorded deadline. A missing transaction ID or
an ID equal to its own top-level transaction ID fails this check, including
under a savepoint. Only this observation can clear the pause and advance
the revision, effective when the second transaction commits. The deadline
bounds observation of the committed request. The fence holds through the
second commit and prevents intervening release or fleet changes. If the
first transaction commits too late, timed out, or its committed state cannot
be verified before expiry, the gate stays paused. Reconcile the committed
state through the fixed readback, then start a fresh fleet validation
at the current paused revision. A new validation run invalidates staged
admission requests. The readback includes the pending resume revision and
deadline and the effective admission state.

Ingress and every protected assessment consumer start paused until they
observe effective admission for their own deployment. The fixed gate read
treats a pending or confirmed release with its pause still set, missing
binding, or a mismatched deployment as closed to protected work. API and
worker operations enforce this in their fresh read under the existing
maintenance fence before runner reads or writes, issuance, delivery, or
scoring. No process-local flag or cached gate read grants admission. Keep
the pause through controller and replica restarts. Unrelated queue work
continues under its ordinary contract. If the
gate is closed, begin fresh validation before staging again, even if the
previous staging still appears fresh. Starting validation under the exclusive
fence invalidates the old pending release. If a confirmation wins the fence
and commits first, replacement validation rejects the stale closed
revision. Read the gate again and reconcile that committed release before
proceeding. An open state with a changed or unverifiable deployment requires a new closed
revision and fresh validation before traffic resumes. Configuration
cannot change under the exclusive fence during confirmation or admission
resume. Effective admission starts only after the second resume transition
commits. Planned abort
continues to use its existing pre-change checks and cannot clear a
confirmed release's pause. If observation is late or bindings have changed,
invalidate the pending release, leave admission closed, and require fresh
validation. Duplicate confirmations never reopen a different incident.
Refusal and rollback cannot open the gate. Use `VOLATILE` routines and hold
the fence through the transaction. For the zero-started check, the installer grants the
gate owner only `USAGE` on `public` and `SELECT (status)` on the assessment submissions
table. The transition establishes and verifies system scope internally for
that fixed check and restores the caller's scope when the routine exits.
The check runs with forced row-level security and exposes only whether a
started attempt exists. The operator, validator, and release logins have no direct privilege on
the submissions table. A direct call that cannot establish the required isolation,
scope, or visibility leaves the gate state, incident, and revision unchanged.

The installer checks owners, role attributes, protected schema and object
privileges, the exact executable signatures, and the queue-operation grants
before commit in protected-roles mode. Missing or inconsistent provisioning fails the installer.
Check relation and column grants, default privileges, role membership and
grants reachable through `SET ROLE`, in addition to direct privileges.

Version 1.1.0 does not read `VEYTOR_DATABASE_LAYOUT`. This paragraph describes a later release.

Set `VEYTOR_DATABASE_LAYOUT` explicitly to `protected` or `single-role`
in every serving deployment. In protected mode, provide an expected
installation ID from deployment configuration and compare it with the
installer's database-local binding, using the actual deployed identities.
The installer creates the immutable ID at provisioning. A missing, unreadable,
partial, or mismatched binding or protected schema prevents startup.
Protected API and worker startup also require a committed queue completion
record for that installation and cutover revision. Use a fixed read that
exposes only local queue readiness, independently of assessment admission.
Single-role mode requires the runner off, a readable tenant schema, and
verified absence of both local installation bindings and all protected schemas. A check error
prevents startup in either mode. Never select a layout by a failed lookup.
Protected mode uses the restricted Underway operations for registration,
enqueue, scheduling, and ordinary processing, including on API and worker
startup with the runner off. Verify effective privileges for those operations
and reject any effective direct read or write privilege on protected queue
data. Verify the protected deletion schema and privilege matrix below as
part of the same startup gate, even with the runner off. A failed check
prevents the API from serving and the worker from claiming work.
Single-role mode uses the
existing Underway adapter and verifies the local tenant schema and the
effective queue access required by that adapter. It requires no protected
routines. A failed check leaves the service paused. Repeat the
revoke and grant sequence in migrations that add or replace protected routines.

#### Single-role development and CI

The application owner, migration login, API login, and worker login can share
one non-superuser role with no `BYPASSRLS`. Leave the runner disabled and
leave the protected owners and deployment logins unprovisioned in this
topology. Run the normal tenant-schema migration for this database. It installs
the assessment tables and forced row-level security. Do not run the protected
installer. A tenant-schema-only fixture verifies that the local binding and
protected schemas are absent. Role names created for other databases do not select a layout.

#### Cut over from the legacy queue

Apply this procedure to every legacy-to-protected upgrade, from either a
single-role database or an existing split owner/runtime deployment. Before
allowing any active attempt to drain, stop new legacy claims, enqueue, and
scheduler writes across every producer, scheduler, and worker, including
ordinary automation workers. Establish and verify the storage handoff fence
for both legacy deletion consumers before draining either one. The deployment
must prevent further destructive provider requests from consumers that lack the
shared claim and per-request policy checks below, including workers with an
already committed read. Stop those workers and verify the fence before
allowing any remaining attempts to finish. Reconcile their unfinished
attempts separately. After permitted attempts finish, keep legacy processes
and connection pools stopped throughout the remainder of cutover.

For a single-role source, as the database administrator set the shared owner
role to `NOLOGIN` and commit. Allow future owner connections only from the migration environment using a
database authentication rule or equivalent managed access control. Drain or
terminate all sessions authenticated as that owner and verify that none
remains. Rotate the owner credential and keep it outside the serving fleet. Restore owner login only after the migration-only restriction
is active and old serving connections are gone. Verify that the serving
environment cannot reconnect as owner before granting installer memberships.

Keep the existing object-owning login as `migration_role`. Verify its
ownership of the existing application objects, Underway schema and queue
objects, and migration ledgers. Verify that it can grant the assessment
column access required by the installer. Reconcile inconsistent ownership
in the target database before migrating. Create a new non-owner runtime
login with separate credentials. Apply the production tenant and queue
grants and the tenant default privileges. Verify that the runtime cannot
assume the migration login or any protected owner.

For a split-role source, retain the migration login and verify the ownership
checks above. Fence or disable the old serving credentials, drain the old
sessions, and verify the legacy fleet cannot reconnect using them. Retain a
serving role only after old credentials are fenced, its direct queue read
and write privileges are revoked, and it can connect only from the replacement fleet.

For either source layout, fence legacy producers, schedulers, and new
worker claims before allowing a drain. A pre-fence claim alone does not
authorize a new provider call. Before any new deletion handoff during
drain, require independent authority for the original dispatch and a
current deletion decision for the same tenant and object. In both source
layouts, every erasure and scheduled deletion consumer allowed to run
during drain must enforce the shared per-object claim and the per-request
policy fence defined below, including on retries. Where the legacy worker
cannot enforce those checks, fence its storage handoffs and stop it before
permitting a drain. A claim fence or loss of database
access alone does not stop a worker that already read its work. Require
positive evidence that stopped workers cannot start another call, and
reconcile calls already handed to the provider before resolving the
affected obligations. Keep an uncertain provider outcome unresolved
until authoritative reconciliation. If claims cannot be fenced separately,
stop the legacy workers and reconcile unfinished attempts under the
migration identity. Verify the old fleet cannot claim, run, or retry
pending work after the fence, and that no legacy process or session can
write to the queue before reconciliation starts. Reconcile any remaining running tasks with the
migration identity while legacy workers remain fenced. Under
task-before-attempt locks, verify the running task's dispatch authority and
its heartbeat and attempt state against independent records before recovering
an abandoned attempt. Quarantine any running task whose state cannot be
verified. If heartbeat authority has not yet expired,
wait for it to expire. Close each abandoned attempt once without resetting
its budget. Make the task pending at the later of its original due time and
the time permitted by the ordinary failure retry policy when another attempt
is allowed. Apply the queue's terminal failure outcome when the budget is
exhausted. Preserve existing pending and delayed tasks. Before enabling
protected producers, consumers, or recovery sweeps, reconcile the
identity of every legacy task that can still dispatch while legacy writers
remain fenced. Decode the supported legacy input with the registered
queue's typed decoder. Verify tenant identity and producer authority separately. For each tenant
queue, require independently trusted provenance or domain state that
establishes committed authorization for the operation, organization,
typed work identity, and individual dispatch. Bind evidence to the original
task ID, or use a committed domain record that authorizes a bounded set of
identifiable dispatches. Record a unique evidence slot per dispatch under
the task lock in the promotion transaction. A slot authorizes at most one
task. Quarantine duplicates whose evidence cannot identify the original
dispatch. An existing organization or matching object alone does not
establish authority, including for organization-wide work. Under
the task lock, persist the verified identity and derive the matching worker
input. Preserve task IDs and independently verified schedules, retention,
attempt history, and remaining budgets. For each legacy dispatch, compare
the exact persisted values with trusted provenance or derive the expected
values from authoritative domain records and the registered queue's retry
policy. Verify the next eligible time, in-flight or completed attempt
history, and remaining budget before recovering or promoting the task.
Legacy queue rows may identify what needs verification. They cannot supply
that verification. Registered non-tenant queues use their own typed
contract for the same verification of scheduling and retry state.

Before fencing the legacy fleet, inventory registered queues and document
which independent records can establish each eligible dispatch's authority
and exact scheduling and retry state. Preserve an original only when the
queue's documented evidence can prove those facts. Quarantine and resolve
any unverified dispatch left after the claim fence. If work must finish
before cutover, use a fresh, authorized domain operation that establishes
current eligibility independently of the old dispatch and leaves the
legacy claim fence in place. For `privacy.delete_objects`, the legacy
producer records object-deletion obligations with the tenant erasure request
but does not record the dispatch receipt or retry history independently of
Underway. Retire any remaining unverified dispatch without importing its
attempt history or treating the unverified queue row as authority. Independently re-evaluate the committed
tenant erasure request and pending object-deletion obligations. An authorized
domain operation may create a bounded replacement for work that its current
policy permits. If policy or authorization cannot be established, record
the disposition without replacement and keep unresolved deletion obligations
visible for domain recovery. Carry that disposition forward per
organization, erasure request, and deletion obligation. In the protected
layout, the scheduled recovery sweep and consumer must verify independent
authority for each pending intent. An erasure-linked intent requires a
committed, completed erasure request for the same organization and a
matching obligation created by that authorized erasure. An intent without
a request requires the matching committed domain disposition that
authorizes deletion of that tenant's exact object for the registered
reason. The optional request link does not itself grant authority. Both
paths enforce current deletion policy and unresolved cutover restrictions.
The originating disposition or independently verified recovery evidence
must bind the organization, backend, storage authority, namespace, exact
key, and every immutable version or delete marker authorized for the
obligation. A key or a listing of its current contents cannot establish that
binding. When the complete destination and generation cannot be verified,
leave the obligation unresolved for domain recovery.

The originating domain operation records the full set of affected storage
references against the organization and disposition before removing their
source rows. For each reference, the protected inventory resolves every
required version and delete marker from the trusted record of object writes
and a complete authoritative backend inventory of the source-bound
destination. Check all pages and reconcile both sources. Listing results
establish inventory coverage only when independently bound to the authorized
object lineage. An unmatched result does not authorize removal. Use the same
disposition to fence new writes, including multipart completion, and reconcile
all previously admitted writes to a terminal outcome. Include any resulting
authorized generation before sealing the inventory. A late write for an
unrelated or replacement object does not expand deletion authority. Record
the inventory, its scope and completeness evidence durably, including a
verified empty inventory. Keep the obligation open until write settlement
and completeness are proven. Backends that cannot provide these guarantees
leave the affected work unresolved. Neither an empty listing nor a subset
of successful removals can prove completeness.

For request-less intents, reconcile by source producer and reason while
legacy writers remain fenced. Use committed tenant records or an
authenticated historical record of the source domain transaction that
binds the organization, exact object, reason, and intent. A replacement
needs the committed supersession of that object. A disposal needs the
authorized staff disposition. Rejected or reconciled uploads need the
committed rejection or expired-upload reconciliation of that same upload
intent, including the required settlement window for reconciliation.
The historical record can establish these facts after the producer
removes the source row. An absent row, a matching key, a queue payload,
or the intent's reason alone cannot establish them. If history cannot
prove the disposition, run the owning domain's authorized recovery
operation to establish a fresh disposition from affirmative evidence of
object ownership and current eligibility. It must check current
references, active uploads, and retention or hold restrictions before
recording authority. Otherwise leave the intent visible and unresolved.
Bind the verified or fresh disposition to the existing intent in one
transaction. Preserve its original due time, attempts and next retry
time, including any separate delayed intent for the same object.

In a protected installation, all application permanent deletion goes
through the protected dispatcher and its admitted request path. Give only
the dispatcher workload effective storage authority to remove an exact
object version or delete marker. Ordinary API and worker workloads must
lack that authority directly and through inherited or assumable identities,
shared credentials, callable services, and filesystem access. The
dispatcher accepts only admitted work and exposes no generic delete
operation. Verify effective permissions for the configured storage backend
before enabling destructive dispatch, including after a deployment or
credential change. A backend that cannot separate these privileges must
keep destructive dispatch disabled until that separation is established.

Both deletion paths use the same per-object claim. Before each destructive
provider request, acquire the tenant-scoped policy fence shared with
authority-revoking writes. In a separate READ COMMITTED statement after
acquiring the fence, read the claim and current eligibility. If allowed,
commit a durable admission bound to the tenant, canonical storage
destination, exact object version or delete marker, and a single dispatch
attempt. Select that version or marker only from the obligation's verified
authorization before admission. Resolve the destination from verified installation configuration.
Its identity covers the backend, storage authority and namespace, including
the bucket or filesystem root and tenant prefix, as applicable. Compare
the resolved destination with the source-authorized destination before
creating the admission. If they differ, send no destructive request and
leave the obligation unresolved. Bind consumption to the same destination. Before consumption and again at
handoff, verify the effective destination of the provider request against
the admission. Pin that destination through dispatch and reject any
redirect or fallback that changes it. The destructive operation must address the admitted immutable version or
delete marker, or enforce the admitted generation atomically as part of the
delete. A preceding metadata read cannot substitute for that condition.
Disable protected destructive dispatch on backends that cannot enforce the
condition. If the destination or generation cannot be verified or no longer matches,
keep the obligation for fenced reconciliation. A conditional request must
leave any replacement generation untouched. Dispatch only from a verified committed admission. Bind
that admission to one authenticated dispatcher
process instance and consume its right to dispatch durably before handing
off the request. Require current proof of possession of the instance
identity in the admission and consumption operations. A trusted workload
identity binding distinguishes concurrent instances using the same
database login and issues a new identity on restart. A caller-supplied
instance identifier or the database login alone does not prove ownership.
Reject a mismatched instance without changing or consuming the admission.
Each consumption allows at most one outbound destructive request. Disable
automatic retries for that request, including on an ambiguous transport
result. Keep an ambiguous disposition for fenced reconciliation. Any later
eligible retry needs a fresh policy decision, a new admission, and its own
definite consumption commit. The original dispatcher may hand off only after it receives a definite
successful commit result for consumption. After rollback, handoff
is forbidden. If the commit result is unknown, the dispatcher abandons that
handoff and stops any queued client send. Reconciliation reads committed
state under the fence and verifies the dispatcher can no longer send before
resolving the admission. Even a committed consumption observed after restart
does not permit replay. A prior read, an uncommitted admission and a version listing
confer no dispatch authority.

Policy writers and admission reconcilers acquire the same conflicting
policy fence before evaluating any policy change or admission disposition.
In separate READ COMMITTED statements after acquisition, read the current
admissions, pending restrictions, and effective policy. Use those committed
reads for the decision and hold the fence through commit. If fresh visibility
cannot be established, leave the policy and admission state unchanged and
return a retryable result without reporting that the restriction took effect.
Under the fence, an authorized conflicting policy change records a
durable pending restriction when an earlier admission is unresolved.
Commit that restriction before returning a retryable result. The policy
change cannot commit or report success while the earlier request
can still be dispatched or take effect at the provider. The pending restriction is bound to the tenant,
the affected policy scope, and the authorized operation. Repeating that
operation keeps the existing pending restriction. Every later admission
checks pending restrictions in its fresh read under the fence. Resolving the
earlier admission leaves the restriction in effect, including across
restart and cutover. The owning domain operation applies the restriction,
or explicitly resolves it after a fresh authorization and policy read
under the fence. Record the disposition and retire the pending record in
the same transaction as that decision. Each admitted provider request is
single-use and has a bounded execution deadline. The durable admission
survives connection loss, process restart and cutover. Resolve it only after
establishing the terminal outcome of every possibly
accepted request for the admission, or proving that no request left the
dispatcher and that it can no longer send. For an ambiguous handoff, require
provider-side evidence tied to that request and destination that the operation
has finished or can no longer take effect. Evidence for a different request
or destination leaves the admission unresolved. A client timeout, an empty local
queue, a restarted dispatcher, or an expired work lease does not establish a
terminal provider outcome. When authoritative evidence is unavailable, keep the
admission unresolved and keep conflicting policy writes fenced.

Record the terminal dispatch outcome separately from erasure completion.
Under the policy fence, persist verified removal evidence for each required
version or marker against its exact authorized destination and key. Retire
the obligation only when every required removal has durable evidence.
Terminal failure, no dispatch, and a partial set of verified removals leave
the remaining work outstanding across restart and cutover. Any eligible retry
for a remaining removal requires fresh policy authorization, admission, and
verified consumption.

For request-linked erasure, record the expected obligation set with the
anonymization transaction. Under the policy fence, derive request-level
storage completion from that set and the verified inventories and durable
removals for each member. The final completion write is idempotent and
commits with its audit event. A verified empty set can complete immediately.
An unknown set, unknown inventory, pending write, terminal failure, or
unverified removal leaves request-level storage completion unrecorded.

In the protected layout, the existing erasure receipt's status and timestamp
continue to report the scheduled request or database anonymization milestone.
Include `storage_status` (`pending` or `complete`) and a nullable
`storage_completed_at` as separate facts. Show the candidate the distinction
in the existing receipt without including object identifiers or storage
errors. Persist the receipt snapshot for the database anonymization milestone
in the same transaction as anonymization. If the authorized request is repeated
after anonymization, return the stored receipt for that milestone, including its
original storage fields. This is the protected receipt format.

During the fenced upgrade, record the legacy receipt format for each
tenant-scoped erasure request already completed by the source release. Use
the committed request identifier, completed status, and persisted completion
timestamp. The compatibility baseline is the source release's authorized retry
response from that committed row: `request_id`, `status: completed`, and
`erased_at`. The first immediate response can contain sub-microsecond
precision that the source release does not persist. Return the timestamp at
the precision and in the format of the source retry. Omit
`execute_after`, `storage_status`, and `storage_completed_at`, as the source
release did for completed erasures. The omitted storage fields carry no
claim of completion. A missing protected receipt snapshot does not select
the legacy format. Requests still scheduled at cutover use the protected
format when anonymization commits, with the existing due-date reevaluation
rules while they are scheduled.

Later storage reconciliation updates the operator projection and audit
without rewriting either receipt format.
Database anonymization still revokes portal sessions. The
receipt grants no access to the portal or to later status, and final
storage completion does not restore access. The authorized operator
projection reports the current request-level status and marks unresolved failures
as needing attention. The audit distinguishes database anonymization from
verified storage completion with a separate content-free completion event.
An unverified historical request has pending storage status until trusted
evidence establishes its completion.

Keep admissions, dispatch consumption, and pending restrictions in a
protected schema outside the application grants on `public`. The owner
is a dedicated NOLOGIN role with no membership or assumption path from
ordinary serving identities. Fixed, separately authorized operations cover
admission, consumption by the bound dispatcher, policy changes by the
owning domain, and reconciliation by a dedicated identity that can verify
the disposition. Bind every operation to the authenticated capability,
organization, and exact work identity. Neither a dispatcher nor an ordinary
serving login can resolve an uncertain admission.

The bootstrap records the dedicated deletion owner and reconciler in the
administrator-owned database-local deletion installation binding. It also records a protected
capability mapping keyed by authenticated database login and operation, with
a domain and authorized tenant scope for each policy writer or dispatcher.
Only the database administrator provisions these bindings during a fenced
installation or upgrade. The migration login reads and validates the binding
under the installer lock and creates deletion objects as the dedicated owner.
The reconciler uses a separate login. Serving identities cannot modify the
binding or assume the owner or reconciler. Install and validation retries
reuse the committed mapping. An absent, partial, or conflicting mapping fails
closed. Rebinding requires fenced reprovisioning and validation before any
affected service starts again. Apply this procedure to changes of the
mapping or effective grants, including removals, scope narrowing, and
replacement of existing tuples. Keep affected operations paused through
publication and verification. Drain and reconcile affected admissions
before reopening and keep old processes fenced. Validation and startup use
the same committed mapping and verify the actual login and its effective
privileges. Recovery must verify the current capability state before
either deletion dispatch or conflicting policy writes can resume. Agreement
between recovered grants and a recovered mapping does not prove currency.

Use one deletion privilege matrix for installer grants, deployment validation,
and protected startup. The protected migration must enumerate the exact
schema-qualified names and full argument signatures for these capabilities:

| Database login capability | Allowed deletion operations |
| --- | --- |
| Authorized deletion dispatcher | Admit an eligible request and consume its own committed dispatch authority |
| Authorized policy writer for the owning domain | Record a pending restriction or apply or explicitly resolve its authorized policy operation |
| Dedicated admission reconciler | Read the minimum disposition evidence and resolve a specific admission without changing pending restrictions |
| Any other login, including deployment validation and release | None |

On fresh installs and both legacy upgrades, grant and verify protected schema
usage for the dedicated owner, the recorded admission reconciler, and serving
logins with an active or grant-installed deletion capability. A serving login
receives the union of routine grants for its capabilities. Verify the
reconciler's effective schema usage and exact reconciliation routine allowlist
independently of the serving capability tuples. The reconciler has empty
dispatch and policy-write capability sets. Apply the same effective privilege
denials below to the reconciler. Deployment validation and the reconciliation
service each verify the complete reconciler privilege matrix before readiness.
A missing required privilege or any excess privilege keeps reconciliation
unavailable and leaves unresolved admissions fenced.
In addition to protected-schema access, the migration inventories every
persistent input used to authorize deletion and the operations that can
change it. Include candidate activity, candidate and business-unit country,
privacy profiles and retention or hold settings, request status, authority
and ownership records, and object references and upload state where they
affect eligibility. Include insertions, removals, cascades and indirect
writers as well as updates. Protected startup checks this inventory against
the installed database guards and effective grants. For inputs under
`public`, remove direct mutation authority over the affected inputs and
expose only the fixed, authorized domain operations that acquire the same
policy fence before their decision and hold it through commit. For operations
changing a shared policy input, cover every affected tenant within the
transaction and acquire their fences in a stable order. Preserve the tenant
and business-unit checks in those operations. Installation and startup must
reject any effective write path that can sidestep the fence, including
privileges inherited or assumable through other roles and PUBLIC.

Deny serving logins and the dedicated reconciler all direct relation and column
access in the deletion schema, object creation in that schema, and the ability
to assume its owner role. Across all schemas, deny indirect access to deletion
state outside the fixed routine allowlist for that login, including effective
access through views, materialized views, and privileged wrappers. Validate
these paths through direct, inherited, assumable, and PUBLIC grants at
deployment, at each protected API and worker startup even with the runner
disabled, and at reconciliation startup for the reconciler. Refuse readiness
if any path outside the login's allowlist is effective. Verify required
privileges and reject extra callable functions, procedures, or overloads
through direct, inherited, assumable, or PUBLIC grants. Check actual
deployed identities after fresh install and upgrade and at each protected
API and worker startup. Validation inspects privileges without receiving
deletion authority. Require the same protection before a legacy worker
can drain destructive calls. A single-role owner deployment
or other legacy fleet that cannot enforce it keeps destructive storage
access fenced until the protected path takes over.

Country Pack rules are part of the effective deletion policy. Store an
active immutable policy revision and digest for the installation in
protected database state. Bind it to the exact policy bundle, including
the retention and hold rules used by eligibility checks. Every admission,
dispatch consumption, and eligibility-changing write takes the shared
policy-revision fence before its tenant policy fence, then reads the
committed revision in a fresh statement. A process must verify that its
own policy bundle matches that revision. A missing revision, mismatch or
unreadable state keeps the operation closed. Bind each admission to the
verified revision. Keep reconciliations available through their separate
authorization while deletion is paused.

Activate a revision through an administrator-controlled, fenced deployment
transition. First commit a pause for new admissions, consumption and
eligibility-changing writes under the exclusive policy-revision fence.
Fence the old fleet's ability to hand off and verify no destructive
requests remain queued. Reconcile every outstanding admission using
verified dispositions. Activate the new revision under the exclusive
fence only while that pause is committed and the admission inventory
is resolved. Reopen the protected operations only after reading back
the committed revision and validating the deployed policy bundle.
Old processes remain ineligible even if they reconnect. Initialize the
first revision with admission paused and the same verification before first
release. Rollback of a policy bundle uses the same transition and a new
revision.

A successful deletion handoff also requires a durable admission and
consumption on every database node eligible for failover. Every protected
installation, including a standalone database, uses a durable journal
independent of the served database and its backup and restore lifecycle.
Before any guarded writes, the trusted transaction authority obtains the
database-assigned top-level transaction ID and registers the operation in
the journal. Cover admission, consumption, reconciliation, pending
restrictions, eligibility writes, policy revision transitions, and every
capability change that affects deletion authority. This includes onboarding,
grant changes, tuple replacement, scope narrowing, and removal. Verify
journal continuity through those changes before recovery releases either
guarded path. Keep the affected operations closed if the selected target
cannot prove it retains the current mapping and effective grants, even
when an older mapping and its grants agree.

The authenticated registration binds one operation ID to the installation,
writer epoch, timeline, eligible target set, top-level transaction ID,
authorized writer, policy scope, and digest of the canonical operation.
For a fixed domain operation with multiple guarded writes, the digest covers
the whole authorized operation and its scope. Each guarded path verifies
the matching registration against its actual transaction and operation at
the database boundary, before mutation. Compare the transaction ID against
PostgreSQL's top-level ID even inside savepoints. Refuse missing, stale,
mismatched, or reused registrations. A retry in a new transaction gets a
new registration and must respect the disposition of the previous attempt.

Write the protected marker with the operation ID and transaction binding
in the same rollback scope as all guarded effects. Invoke the fixed
operation within one atomic database scope. No partial effect may survive
without its marker or survive rollback of that marker. Keep each
registration single-use in the trusted transaction authority outside
the database savepoint, including when the operation rolls back. Enforce uniqueness on the operation
ID and on the installation, writer epoch, timeline, and top-level transaction
ID. No two independent operations may share a marker or a journal outcome.
Keep the eligible target set fixed within a writer epoch. Change that set
while both paths are fenced, after reconciling the old epoch and verifying
continuity on the new targets.

After commit, establish the outcome with the committed marker and record
a WAL watermark at or after that commit. Before reporting a policy outcome
as committed or releasing a provider request, verify every eligible
failover target has durably replayed that watermark and record the
verified outcome in the journal. A rollback can retire a registration
only with affirmative evidence of noncommit and that the transaction
cannot later commit. A committed top-level transaction can instead have an
affirmatively discarded operation. Establish that disposition only from
trusted, complete history of the exact original transaction, which proves
the top-level commit and that the marker and all guarded effects were
discarded together. If authenticated original transaction history is
incomplete, leave the registration unresolved even when the enclosing
commit is known and the replacement or restored database lacks a marker.
Keep both paths fenced across restart until disposition can be proved.
Verify the terminal history on the eligible targets and durably record the discarded disposition before
releasing the registration. Losing a response leaves the registration open
until the outcome is verified. A standalone deployment records the same
outcomes and local durable WAL watermarks in the independent journal.
It has no replica replay requirement. See PostgreSQL 17's
[transaction ID functions](https://www.postgresql.org/docs/17/functions-info.html#FUNCTIONS-PG-SNAPSHOT),
[WAL configuration](https://www.postgresql.org/docs/17/runtime-config-wal.html#GUC-SYNCHRONOUS-COMMIT)
and [synchronous replication](https://www.postgresql.org/docs/17/warm-standby.html#SYNCHRONOUS-REPLICATION).

The failover controller must fence the old writer epoch, the previous
primary, and dispatchers, including queued provider sends, before the
replacement can serve destructive storage traffic or conflicting policy
writes. Fence all journal writers for that epoch, including registration
and outcome writers, and obtain its authenticated final journal position
and digest from an independently durable, rollback-protected authority
outside the recovery domain of both the database and the journal. The
authority serializes epoch closure with journal appends and seals a
watermark that covers every registration and outcome accepted before
closure. Recover the complete journal through that watermark and verify
the epoch, sequence continuity, and digest against the seal. Refuse an
older readable copy even if its records agree with the database. A missing,
stale, or unverifiable seal keeps both paths closed. The independent
authority is also the source of the current epoch. Each epoch transition
atomically records its predecessor and the predecessor's seal, and carries
forward the authenticated outstanding registrations and provider handoffs
or references that provably enumerate them, before publishing the successor.
If continuity or the outstanding set cannot be established, the transition
cannot authorize recovery to reopen either path. On restart, read the
current epoch and verify its predecessor chain and outstanding obligations
against the authority. An older authentic seal cannot substitute for the
seal of the epoch identified by that chain. An empty recovery epoch does
not retire obligations inherited from its predecessors. Reconcile every
obligation against the replacement and the sealed journal's watermarks.
For a committed operation, verify its marker and effects in the accepted
database history and establish durability on the new eligible target set.
The independent authority atomically records the verified disposition and
retires the outstanding obligation. For a commit recovered after its epoch
was sealed, that same authority update must retain the authenticated binding
between the original registration and committed marker, the accepted database
lineage and timeline, and a durable replay watermark covering the commit.
Retirement ends reconciliation of the registration. Its evidence remains a
continuity requirement for every later recovery, including across epoch and
target changes. Each successor must carry forward those requirements or
authenticated references that enumerate them. Before reopening, under the
fence verify the current epoch, an empty verified outstanding set, and that
the replacement proves continuity through every retained recovery boundary.
Each replay proof must authenticate that boundary's accepted database lineage,
timeline, and replay watermark. It must also identify the selected target
database instance and the current recovery epoch, including the specific
restore or promotion of that instance, and attest that this target durably
contains the registered marker and guarded effects through the boundary.
Under the recovery fence, bind release to the current target instance,
restore or promotion identity, and recovery epoch from the independent
authority. Verify that identity on the actual live database connection used
for release, and require the replay evidence to match. Authenticate the
live instance through infrastructure evidence outside the restored database.
A hostname, lineage, or identifier copied from a backup cannot establish
this identity. Guarded dispatch and conflicting policy-write entry points
verify the current release and the same identity on their actual database
sessions before any guarded effect. Repeat the check on a new or
reconnected session and whenever the release epoch changes. Never transfer
a prior session's verification to a replacement connection. Missing,
unverifiable, or mismatched identity or release evidence keeps the affected
path closed. Reject an authentic proof from another boundary, target, or
prior restore or promotion, including one with the same lineage and replay
position.
Compare the complete boundary set used for that decision with the set
independently authenticated by the current authority. Missing, unexpected, or
unverifiable records keep both paths fenced across restart.
An empty outstanding set cannot authorize reopening when lineage, replay,
or marker evidence is missing or unverifiable.
Clear a registration as aborted only with trusted proof that the original
transaction could not have committed. Apply the committed-but-discarded
rule above only with its affirmative evidence. A missing marker on the replacement,
even if it satisfies every previously recorded watermark, is insufficient:
the original primary may have committed before the journal outcome was
recorded. If the outcome cannot be proved, keep both paths fenced across
restart until trusted recovery establishes it. Loss of the journal or
promotion or restore behind a verified watermark also keeps both paths
fenced. Reconcile outstanding provider handoffs before resuming. Never
treat a missing admission as permission to dispatch or relax a conflict,
and never replay a consumed dispatch after failover.

Apply the same closed recovery procedure before serving from a standalone
restore. Before exposing the restored database, fence destructive storage
access, queued provider sends, and conflicting policy writes outside the
restored state. Apply the same independently recorded epoch transition
with both paths closed. Compare the restored timeline and replay position
with the complete journal verified against the current predecessor chain
and reconcile inherited obligations before allowing a writer epoch to serve.
Prove the committed markers and their effects survived, using retained
WAL and trusted history to recover any missing committed state. Reconcile
every unresolved registration and provider handoff before reopening. A
backup that predates any required state, missing journal or WAL, or an
unprovable outcome keeps both paths closed across restart until independent
evidence establishes continuity. Do not use the restored database's own
health or a missing marker as proof that an operation never committed.

A committed restriction that precedes admission prevents that request.
A restriction pending behind one dispatch must be applied or reevaluated
before another destructive request can be admitted for the same scope.
Each version or delete-marker operation, including a retry, requires its own
new admission. An in-flight provider request cannot be recalled.
Missing or ambiguous authority, or a policy restriction, leaves the
obligation visible without dispatch or a storage call. Only a fresh authorized domain operation
may clear an unresolved restriction as part of recording its new decision.
Due time and backoff apply only after eligibility is established. A due
deletion alone does not recreate an old dispatch or reset its retry budget.
Quarantine unknown queues, invalid input, and rows with missing, ambiguous,
or mismatched identity, authority, schedule, or retry state in
durable migration state. A quarantined row cannot dispatch or authorize
replacement work. Keep protected serving paused until the migration operator
records a resolution for each row from trusted evidence. Verify the original
for promotion, or retire it explicitly and regenerate work only when an
authorized domain operation establishes its current eligibility. During
cutover, only the migration identity can invoke the fixed reconciliation
operation that writes this authorized replacement while serving is closed.
Commit retirement, any replacement enqueue, and its recorded identity together
under the original task lock. Retry by reading that disposition.
After interruption, recheck committed reconciliations and continue under
the legacy write fence. Persist an incomplete queue cutover record against
the installation and cutover revision before any protected startup. The
installer preserves that record on retry. Only the migration identity can
complete cutover. Under the exclusive cutover fence it verifies no unresolved
quarantine, no legacy running tasks, valid identities and dispatch authority
for all eligible work, verified scheduling and retry state, and the legacy
write fence. It commits completion for
that installation and revision before protected serving starts. On a fresh
database the installer may complete the initial record after verifying an
empty queue and the protected grants. Provisioning an upgrade never implies
completion.

Use the same bootstrap, `ats-api migrate`, and `ats-api provision-assessment`
command as for a fresh protected installation. To resume after interruption,
keep the legacy credentials fenced and inspect the durable installation
binding, ownership and migration ledgers before restarting provisioning.
For either legacy layout, the database administrator applies the full
bootstrap if both installation bindings are absent and their new role
and schema names are unused. Keep both fences in place while provisioning
the deletion roles, schema, and approved capability rows. If the assessment
binding already exists without the deletion binding, apply only the
deletion role, schema, membership, and binding statements from the bootstrap
as one administrator transaction. If the deletion binding already exists,
read back the recorded identities, compare the exact capability rows to the
approved deployment, and reconcile ownership and effective grants under
the same fences. Never recreate an existing identity on retry. Verify the
retained migration owner and replacement serving identities against the
target database in every case. Stop on inconsistent or partial state. Recheck the reconciled queue under the legacy
fence, resume migrations from their ledger, and rerun the installer while
the fleet is paused. It preserves the existing incident and signing state.
Rotate from generation zero only if signing is still uninitialized. Otherwise
verify the committed fingerprint and origin against the intended configuration.
Read the phase and revision before marking the installation stable or
retrying validation and staging. Recover first release using
`read_release_state()` and the same rules as a planned resume or emergency
reopen. A pending release left across restart requires fresh validation
and staging. If confirmation already committed, verify that exact release
and the current deployment before lifting maintenance. Enable public runner traffic and
scoring only after both admission-resume transitions have committed and
the fixed readback confirms effective admission.

Single-role CI verifies forced row-level security, cross-tenant denial, normal
template behavior, the disabled-runner responses and absence of issuance side
effects. Run enabled runner, rotation, and maintenance-gate journeys in a
separate PostgreSQL fixture with the production role split, including the
non-owner runtime, operator, and validator identities. That fixture verifies a fresh
install and upgrades from both already-migrated source layouts with tenant
rows. With the runner off, start the API and a worker on each configured
layout and verify registration, scheduling, and ordinary job processing. For
each upgrade, verify that the retained owner can run migrations and grant
the required column privilege, the migration ledger and tenant rows survive
cutover, and the replacement runtime can perform tenant-scoped operations
with forced row-level security. Confirm that an ordinary job queued before
each cutover is reconciled. For every positive original-job preservation
fixture, identify the source release and producer and name the records
that release actually emits independently of the dispatch row for authority,
original scheduling, and retry state. Exercise both source layouts with
real producer output. Where that evidence exists, carry delayed tasks
for two organizations in one tenant queue across cutover. Verify that
recovery preserves the original IDs, creates no duplicate, and runs
only the authorized work in each organization when due. Verify an
unproven duplicate cannot reuse the original evidence. Where the source
lacks that evidence, exercise quarantine and explicit retirement or
separately authorized replacement. Assert that an unresolved row is
never claimed or used as authority for replacement. This applies to the
legacy per-organization retention and deletion sweep producers, which
do not emit independent per-dispatch schedule or attempt history. After provisioning, restart the protected
API and ordinary worker with the runner off and unresolved quarantine.
Verify startup and direct fixed queue operations refuse admission until
cutover completion commits. Interrupt replacement creation before commit
and verify the disposition and enqueue roll back together. Verify recovery
preserves any independently verified originals and their schedules. In each source layout,
enqueue `privacy.delete_objects` through the actual legacy erasure producer
and let the legacy worker record a retry. Use only evidence the legacy
deployment actually records. Exercise retirement without promotion of that
dispatch, and verify that a separate currently authorized domain operation
is the only path to a replacement. Cover both eligible and ineligible
replacement, preserve the underlying deletion obligations, and verify that
interruption and restart cannot duplicate replacement work or leave protected
startup enabled before cutover commits. In each source layout, test the
drain with an unverified dispatch both pending and already claimed but
awaiting storage handoff. Verify the fence prevents new claims and the
worker cannot begin a storage call for either dispatch. Exercise
reconciliation of a call already handed off and of an uncertain result
before resolving the affected obligations. After cutover, run the ordinary scheduled deletion sweep and consumer for an
eligible erasure-linked intent and a still-due restricted intent. Use a
positive historical request-less recovery fixture only for an identified
source release whose real producer persists independently verifiable evidence
of the disposition. With the current source, carry a request-less intent
alone across each layout. Verify that it remains unresolved with no storage
call until separate authorized domain recovery records a fresh disposition
on the same intent. Verify that recovery preserves the due time, attempts
and backoff and that the restricted intent stays visible without dispatch.

Verify both orders around provider handoff. If the policy change commits
first, no destructive request can be sent. In a separate contention case,
hold the fence with an uncommitted admission and observe the policy writer
waiting on another connection. Commit the admission, then verify the writer
observes it, commits a pending restriction, and returns a retryable result
without applying the policy. After authorized reconciliation, restart a
consumer before the writer retries and verify it sends no destructive
requests. Separately verify that a waiting reconciler uses the newly
committed admission and leaves any pending restriction in place.
If admission commits first,
terminate the fence-holding database session before handoff and verify the
policy writer commits a pending restriction before returning a retryable
result. Keep the policy change itself uncommitted while the request could
still be sent. Fence the old dispatcher and prove that it cannot send
afterward, then reconcile the admission. Before the policy writer retries,
restart the consumer with due work and verify it sends zero destructive
requests. Verify that a successful policy retry replaces the pending
restriction atomically with the committed policy state. Check that ordinary
serving identities cannot directly mutate or remove any protected admission,
consumption, or restriction record, including through inherited grants or
role assumption. On fresh install and each upgrade, independently check
unexpected relation, column, and routine privileges, including inherited
and assumable grants. After successful validation, restart the API and an
ordinary worker with the runner off and verify startup rejects each excess
privilege. Restore the matrix and verify both start without granting deletion
authority to the validator. Also verify that termination before admission
commits gives no dispatch authority, and that an ambiguous provider result cannot permit
an unauthorized retry.
In each source layout reconcile
an abandoned in-flight ordinary attempt with retries remaining and one
with its budget exhausted. Verify their history and retry times or terminal
outcomes, and that the fenced legacy worker and scheduler cannot write.
Verify the protected serving login has no effective direct queue reads or
writes, including column-specific grants and role assumption. Verify startup
and deployment validation reject a surviving legacy read grant. Verify a
bound recovery sweep receives only eligibility for its authorized queue,
organization, and work identity. Hold queue and operation constant and verify
a scoped login cannot read another organization's eligibility. Verify a
dedicated, explicitly fleet-bound recovery identity can cover both organizations
in its own queue, and verify a missing binding denies access. For enqueue, use two organizations
with valid work identities in the same queue. Verify a scoped producer and
a scoped recovery login can enqueue in their bound organization and are
denied for the other. Hold queue and operation constant. For a shared
producer, verify that a trusted tenant operation commits business and queue
state together, rolls both back together, and cannot enqueue for the other
organization. Reject proof missing or bound to a different producer,
organization, queue, work identity, or transaction. Verify each denial leaves
both organizations' business and queue state unchanged. With an otherwise claimable tenant task in the same queue, verify a scoped
worker receives no payload or lease outside its scope. Repeat with an expired
lease eligible for reclaim. For claim and reclaim separately, keep the
scoped worker's transaction open while an authorized worker on a separate
connection acquires the out-of-scope task and attempt locks without waiting.
Verify unchanged out-of-scope rows before the authorized worker proceeds.
For renewal, completion, failure, and deferral, use an otherwise current
lease with a login whose scope excludes the task's organization. Keep the
refused transaction open and verify that an authorized worker on another
connection acquires both rows without waiting. Verify both rows are unchanged
before that worker proceeds and that the corresponding in-scope operation
succeeds. For claim, reclaim, renewal, completion, failure, and deferral,
also run a held-lock case. Independently vary the organization within the
same queue and the queue within the same organization, with an eligible
target and current lease where required. On a separate authorized
connection hold the target task lock, then repeat with only the target
attempt lock held. In each case require the denied call to return its normal
scope denial while the lock is still held, without a lock timeout, payload,
lease, or state change. Keep the post-refusal lock checks. Verify independently
supplied worker scope or work identity is rejected. Verify permitted enqueue
and claim deliver exactly the authorized organization and typed work identity
to the handler, and inconsistent stored input cannot dispatch. Verify that an
existing task's input and retention stay fixed
through the queue routines. Verify that completion, renewal, failure, and
deferral with an invalid, expired, or superseded lease leave the current
task and its attempt unchanged, and that the current holder can complete
valid work. For each of renewal, completion, failure, and deferral, use
separate connections to hold a mutation lock until the previously valid
lease expires. After releasing the lock, verify refusal and that neither
row changed.
Check privilege inheritance, role assumption, and default and existing
object grants. Try a reconnecting old pool during the final drain and after
owner login is restored for migrations. Verify its connections fail and no
old serving session survives into protected provisioning. Exercise direct operator calls at
REPEATABLE READ and SERIALIZABLE and verify that neither changes the gate.
Under READ COMMITTED, verify that a caller waiting on the fence observes a
committed started submission in a different organization, cannot reopen with
it present, and can reopen after cancellation commits and current deployment
validation succeeds. With zero started attempts, exercise a direct reopen
before validation, after failure, after expiry, and with another revision's
result. Verify the gate stays closed in each case. Verify the operator cannot
record validation and the validator cannot transition the gate. Refuse a
delayed completion after the release or signing state changes, and a second
completion for the same run. Verify that late completion cannot refresh the
60-second window. Exercise the full successful planned upgrade: close,
drain, pause, deploy, validate the new revision, resume, and admit a new
start. Require zero started attempts and valid deployment evidence before
planned resume and refuse planned abort after deployment changes begin.
Verify direct operator execution of the private rotation routine is denied
and the gate entry point refuses rotation during a stable planned drain.
Verify that rotation in the transaction that began the changing revision
is refused, including at a savepoint, with the signing generation unchanged.
Commit the changing revision, rotate in a separate transaction, and verify
that planned abort remains refused. Verify first-install rotation succeeds
only after the closed installation state commits. Verify that release
confirmation in the staging transaction is refused. Commit staging at or
after expiry and verify that admission stays closed after restart. Commit
staging and reserve its attempt while fresh, then hold the maintenance fence
on another connection.
Begin confirmation before expiry, release the fence at the deadline or
later, and verify that the fresh fenced read leaves admission closed.
Verify confirmation records only the same fenced revision after commit and
that rollback keeps it closed. With the production grants and release
entry point, verify direct operator confirmation is denied and callers
cannot control the release session or transaction. Verify a different
authenticated workload is denied before database access and leaves admission
closed. Run concurrent duplicate requests against one staging and verify
only the reservation winner can dispatch confirmation. Verify that confirmation
in the reservation transaction is refused. In the database fixture,
hold the release statement after a timely observation through the five-second
timeout. Verify termination and rollback. Restart the controller before it
records the outcome and check through the operator recovery routine that
fresh validation and staging are required even while the old pending row
is fresh. Redeliver the request before replacement validation and verify the
committed reservation prevents another confirmation. Repeat with a service
restart after reservation commit and before confirmation dispatch. Separately
drop the response after confirmation commits. Restart an API replica and
assessment consumers before controller reconciliation. Verify that runner
writes, issuance, delivery and scoring remain fenced even with matching
local signing settings. Request the service's admission-resume staging action with current bindings
and separately absent, failed, uncommitted, or stale fleet evidence. Verify
each refusal leaves the revision and pause unchanged. Verify a fleet change
invalidates earlier evidence. Read back the exact release and commit
successful validator evidence for the matching fleet. Verify admission
stays closed when the first resume call commits and until the second
fenced call observes it before expiry and commits effective admission.
Start the first call near the end of the evidence window. Hold it past
expiry without exceeding the transaction timeout, then commit. Verify both
an API replica and an assessment consumer remain paused, including after
restart. Observe the request at the exact deadline and verify refusal.
Use two connections to hold the exclusive fence until after expiry while
the second action is already waiting. Verify that its first fenced read
rejects the expired request and that the staged revision and pause persist
across restart. After each legacy upgrade layout, use the release service
with production grants to deny an authenticated non-controller workload
independently at each resume entry point. Supply current evidence for staging
and a valid committed request for confirmation. Verify each denial happens
before database access and leaves the evidence, revision, and pause
unchanged. With production grants, also deny both resume actions to the
direct operator login, including through the generic dispatcher. Start the
second service-owned transaction with a valid request and hold it after
the fenced observation but before commit until its five-second timeout.
Verify rollback, the unchanged staged revision, and closed API and worker
admission after restart. Verify callers cannot change the service's timeout
or transaction boundary.
Repeat with rollback, and verify fresh evidence can recover without
reusing the expired request. Once the reservation commits, keep the
original service request live while restarting the controller. Use barriers
to force both exclusive-fence orders between confirmation and replacement
validation. For confirmation first, pause the restarted controller after
its fenced read returns closed and it chooses replacement validation for
that revision. Let confirmation commit, then attempt replacement using
the earlier revision. Verify refusal with the gate, release, and validation
state unchanged. Require the controller to read and verify the exact
winning release and its bindings before unpausing. If
replacement validation commits first, the original request cannot open
admission or modify the replacement state. Verify the protected deployment
rejects a missing or excessive timeout and enabled prepared transactions. Interrupt
cutover after bootstrap and after provisioning in each legacy layout. Verify
that recovery preserves the binding, incident, queue history, and committed
signing generation and leaves admission closed through first release staging.
Independently delay the zero-started check to expiry and verify that only
fresh validation can release the incident.
Directly abort a
matching planned drain with an active untimed attempt and confirm its status
and deadline are preserved. Verify stale or wrong-incident requests cannot
change either gate. Check that the routine restores the caller's original scope. On one PostgreSQL cluster, provision an
enabled installation, migrate a separate tenant-schema-only database, and
provision another enabled database with distinct roles. Use the documented
bootstrap, `ats-api migrate`, and `ats-api provision-assessment` entry points
in each protected database, then verify that the two
protected layouts use their own roles, that neither installation's roles
have privileges on the other's protected objects, and that enabled startup
refuses missing or partial local provisioning.

For a planned upgrade, reject new starts across all replicas with the maintenance retry
response. Close the durable start gate under the exclusive database fence described in
ATS-011 §7.6 before counting active attempts. The fence waits for previously admitted
starts to commit or roll back. Keep saves, submits, status reads, and finalization
available for existing attempts, including untimed ones. Wait until all started attempts
have reached a terminal state and their admitted writes have finished. If the drain cannot
finish in the maintenance window, defer the upgrade. Reopen only the matching
planned drain under the fence. The planned-abort operation rejects emergency
incidents and any planned drain that has entered deployment changes.
After a successful drain, keep the start gate closed, pause the fleet as
described below, and perform the upgrade. Once changes are complete, validate
the new deployment and invoke planned resume for the matching incident.
Never cancel attempts as part of a planned resume.

Before changing the schema or reapplying grants, pause runner requests, invitation
issuance, and every signing-dependent worker across all replicas, including previous
releases. Drain in-flight work or stop it with its database work rolled back and
unacknowledged jobs retained for retry. Runner ingress in maintenance returns the retry
response specified in ATS-011 §7.5.

For an emergency pause, use the interruption procedure in ATS-011 §7.6. Close
the durable assessment gate under the exclusive fence. If the outage prevents that
write, keep runner ingress and scoring consumers stopped during recovery until the
closed gate is confirmed. Record the incident identifier. Cancel all remaining
started attempts through tenant-scoped cancellation, without scoring them. Revoke
runner access immediately. Preserve answers and their saved timestamp under an
applicable legal hold, including when no erasure request exists yet. Normal
erasure clears them when policy permits. Preserve terminal results. Keep runner
requests and signing-dependent work paused through the privilege checks below.

For first installation, a completed planned upgrade, or emergency recovery, restore and
validate the serving routes while maintenance mode still controls traffic.
The validator records the successful result before the deployment operator
explicitly releases the matching installation incident, resumes the matching
planned incident, or reopens the matching emergency incident. The database stages the release and verifies the zero-started condition.
Only committed outcomes count toward a completed drain or emergency
cancellation. Confirm the committed pending release within the original
validation window, in a new transaction, before opening admission. After
restart or an uncertain result, read the durable gate, incident, and
release status before lifting maintenance mode. Resume ingress and consumers
only after confirmation, successful post-confirmation fleet validation,
and both admission-resume transitions have committed for the same release.
The second transition must observe the first commit within the validation
window.
Read back effective admission before exposing traffic. Keep rollback API replicas and
workers paused unless they enforce the current gate contract. Keep the overdue
monitor and its independent stale-sample alert running throughout maintenance.
Verify that the alert expires health during database unavailability without another
database read.

After fresh setup and each upgrade, compare effective privileges with an allowlist for
every deployed API and worker identity. Enumerate the registry and gate schemas' routines by
qualified name and full argument signature, including overloads and procedures. Resolve
effective privileges through direct, inherited, assumable, and PUBLIC grants. Use the exact schema-qualified signatures in the installer SQL above as the
single matrix for provisioning and effective-privilege checks. A separate
API or ordinary worker gets both runtime lock-and-read signatures. A bound
delivery worker gets those and the two marked delivery-worker signatures.
The validator gets pending-registration lookup and activation, drain lookup
and recording, and both validation and resume validation begin and finish. The operator gets the gate lock-and-read, transition, configuration,
rotation, and release recovery signatures. The release login gets only
the release reservation and confirmation and the two admission-resume signatures
in the protected schemas. Only the gate owner
gets the registry rotation signature through the grant shown above. A runtime login combines permissions only for its
recorded capabilities. Compare each login's full set, including required
signatures, against the same matrix at startup and deployment validation. Verify schema usage, deny direct protected
table access and object creation for those logins, and deny inheritance or
assumption of privileged roles by runtime identities. An additional callable signature or any other failed check keeps all
entry points paused. Apply the separate protected deletion privilege matrix
above in the same startup and deployment validation. To enable the runner on
a single-role installation, first configure
separate runtime, registry owner, and maintenance roles.

## Portal credential migration cutover

When upgrading across [`20261219000000_portal_credential_email.sql`](../../migrations/20261219000000_portal_credential_email.sql),
schedule an API maintenance window. The migration invalidates all existing candidate portal
links and sessions. Candidates must request a new magic link after the upgrade.

1. Stop routing new requests to every old API instance. Drain all in-flight requests, including
   portal sign-in and staff candidate updates. Disable automatic restarts of the old release and
   confirm every old API process has exited before starting the migration.
2. With the API stopped, back up the database. [Roll back](#roll-back) restores this backup.
3. Run the new release's `ats-api migrate` as the database owner. Confirm it succeeds and apply
   the post-upgrade grants above. Keep API traffic stopped if this step fails.
4. Start only the new API version with the API role and `VEYTOR_MIGRATE_ON_START=false`. Keep
   public traffic paused and use a private route to run the checks against the new instances.
   When the checks pass, route traffic only to the new version. Keep the old version stopped.
   It does not enforce the new portal credential binding and cannot safely serve against the
   migrated database.

### Verify the upgrade

Rehearse the cutover in staging and repeat these checks during the deployment with a test
candidate and mailboxes you control. Before the cutover, keep one unused magic link and one
signed-in session. Verify that the session can read `GET /v1/portal/me` and that neither
credential will expire during the checks. After starting the new API, check these outcomes
before restoring traffic.

1. The old link fails with HTTP 400 and problem type `invalid-token` on
   `POST /v1/portal/sessions`. The old session receives HTTP 401 on `GET /v1/portal/me`.
2. Request and redeem a fresh magic link for the candidate's current address. Verify that the
   new session receives HTTP 200 on `GET /v1/portal/me`. Request a second link and leave it unused.
3. As staff, correct the candidate's email to a second test mailbox and confirm the update
   succeeds. Verify that the unused link now receives HTTP 400 `invalid-token` and the signed-in
   session receives HTTP 401. Request and redeem a link at the corrected address and verify the
   resulting session receives HTTP 200.

Record the API versions, migration result, and check outcomes without saving tokens or cookies.
Keep traffic paused if any check fails.

### Roll back

The migration is one transaction. If `ats-api migrate` fails, the schema and every existing
credential stay as they were: repair the cause and run it again. Keep the old release stopped
until it succeeds, because the old release is only safe against the old schema.

After the migration succeeds, the old release cannot serve the database: it stores credentials
without the email digest, which the new schema refuses. To stay on the new schema, deploy a fixed
forward release. To roll back instead, keep public traffic paused and:

1. Stop every new API instance and confirm that its process has exited.
2. Restore the backup taken at step 2 of the cutover.
3. The restore brings back the portal links and sessions that existed at the backup. One of them
   can belong to an address that the candidate no longer has, and the old release does not check
   that. Delete all of them before the old release starts. As the database owner, run:

   ```sql
   TRUNCATE portal_links, portal_sessions;
   ```

   Use `TRUNCATE`: both tables force row-level security, so a plain `DELETE` by the owner
   removes no rows and reports no error.
4. Start the old release.

Candidates request a new magic link after the upgrade and after a rollback: no portal link or
session issued before the cutover works after either one.

When you rehearse the rollback, take the backup while the unused link and the signed-in session of
[Verify the upgrade](#verify-the-upgrade) still exist. The old release also refuses an expired
credential, so a refusal alone does not show that the `TRUNCATE` ran. Before the old release
starts, check that both tables are empty. Row-level security hides every row from the owner, so
lift it for the owner in a transaction that you roll back. As the database owner, run:

```sql
BEGIN;
ALTER TABLE portal_links NO FORCE ROW LEVEL SECURITY;
ALTER TABLE portal_sessions NO FORCE ROW LEVEL SECURITY;
SELECT (SELECT count(*) FROM portal_links) AS links,
       (SELECT count(*) FROM portal_sessions) AS sessions;
ROLLBACK;
```

Both counts must be 0. After the old release starts, the old link must fail on
`POST /v1/portal/sessions` and the old session must receive HTTP 401 on `GET /v1/portal/me`.

## Team writes and invitation email: supported deployment, lock timeout, and cutover

API keys and invitations write under one lock per organization (`organizations` row, `FOR NO KEY
UPDATE`). A write that takes it re-reads its caller, and an invitation email is sent between two
short transactions, never while the lock is held (ADR 0007). Three rules follow for a deployment.

- **Supported topology.** One PostgreSQL primary per Veytor deployment, and one database on it.
  No writable clone of the primary exists; keeping it that way is your duty. The API connects to
  PostgreSQL directly: no session-affine or transaction-pooling proxy sits between them, because
  the guarded transactions rely on `SET TRANSACTION` and `SET LOCAL` of one connection.
- **`VEYTOR_DB_LOCK_TIMEOUT_MS`** (default `2000`) bounds every lock wait of those writes. A
  request that does not get a lock in time rolls back, stores nothing, and answers a retryable
  `503` with a `Retry-After` of the timeout rounded up to whole seconds. Raise it only when the
  team and key writes of one organization queue behind each other for longer than that.
- **`VEYTOR_EMAIL_SEND_DEADLINE_SECS`** (default `30`, at least `1`) bounds the whole send of one
  invitation email, retries included. The send runs with no transaction open and no lock held, so
  this wait never blocks another team write. A send that is not done in time answers `502
  upstream-failed` and stores nothing.
- **Cutover: stop, then start.** A release that contains the invitation changes (ATS-001 S8a3)
  is deployed stop-then-start: every old API process has exited before a process of the new
  release accepts invitation writes. The previous release resent invitations without the
  organization lock and without the version check of the new one, so an old and a new process
  must never serve invitation writes together. A rolling deploy of this release is not supported.
  The release adds one migration, a plain index on `invitations (organization_id, email,
  created_at DESC)`; it stays applied if you roll back, and the previous binary does not embed it.

## Connections

One API process opens three connection pools with the same `DATABASE_URL`:

- the API's own, of `VEYTOR_DB_MAX_CONNECTIONS` (default 10);
- the job workers', of 203;
- one connection that polls for the live pipeline boards.

The workers' pool keeps up to 101 connections while idle: one notification listener for each job
worker (up to 57 workers), and an advisory lock and a listener for each scheduler of a scheduled job
(up to 22 schedulers). The other 102 serve the jobs that run: 18 of them are sized for the match
score and explanation jobs, 4 for the talent profile refresh, 2 for Google Indexing, 4 for the spam
detector, and 64 for
webhook delivery. A worker process makes up to 32 webhook attempts at once, and each holds its
task's connection until the endpoint answers, for at most 10 seconds, and uses a second one for its
own short transactions. The workers have their own pool, so they never take a connection that the
API's requests need, and its size does not follow `VEYTOR_DB_MAX_CONNECTIONS`.

With `TALENT_INDEX_EXECUTOR=inprocess`, a process that builds or drops a talent pool index opens one
more connection outside these pools for as long as that takes.

One API process therefore opens up to `VEYTOR_DB_MAX_CONNECTIONS` + 204 connections: 214 with the
default. Builds of `main` before commit bedfa6c3 opened up to `VEYTOR_DB_MAX_CONNECTIONS` + 97.
Size the server's `max_connections` for that per API process, counting the old and the new
processes together during a rolling deploy, plus your other clients (the owner role that
migrates, backups, monitoring), plus the connections the server reserves
(`superuser_reserved_connections`, 3 by default, and `reserved_connections`). For example, two
API processes with the default pool, deployed one at a time, need 3 × 214 = 642 connections, plus
the other clients, plus 3. Already one process with the default pool needs more than PostgreSQL's
usual `max_connections` of 100, so raise it before you start the release. A
process whose pools can open more than the server gives an ordinary role logs one warning when it
starts, with both numbers; it counts only itself.

## Stored stage counts of the pipeline board

The board reads the number of applications of each stage from
`pipeline_stage_count_entries`, not from `applications`. Triggers on `applications` write each
change in the transaction that makes it, and a job of the workers folds a job's rows into one per
stage every minute. While the workers are stopped the counts stay exact and only the board gets
slower.

A **data-only restore** that runs with triggers enabled counts every application twice: the
restored rows of the table, and the rows the triggers write while `applications` is loaded. Run
the rebuild below after such a restore, and whenever a stored count differs from a recount. A
full restore of schema and data needs nothing, because it creates the triggers after the data.

### Rebuild the counts

Run this as the role that owns the tables, or as the API role. It blocks writes to
`applications` and folds until it commits; reads go on. It is one transaction, and it may be run
again.

<!-- rebuild-stage-counts -->

```sql
BEGIN ISOLATION LEVEL READ COMMITTED;
SELECT set_config('talvoro.system_access', 'on', true);
-- Writers of applications first, the order in which they lock the two tables. The second lock
-- keeps a running fold from adding a row that the delete below would not see.
LOCK TABLE applications IN SHARE ROW EXCLUSIVE MODE;
LOCK TABLE pipeline_stage_count_entries IN SHARE ROW EXCLUSIVE MODE;
DELETE FROM pipeline_stage_count_entries;
INSERT INTO pipeline_stage_count_entries
    (organization_id, business_unit_id, job_id, stage_id, delta, folded)
SELECT organization_id, business_unit_id, job_id, current_stage_id, count(*), true
FROM applications
GROUP BY organization_id, business_unit_id, job_id, current_stage_id;
COMMIT;
```

## AI audit log: encoding version 2

From this release, new rows of the AI audit log use encoding version 2. Existing rows stay as they
are. An instance of an earlier release cannot read version 2 and reports such a row as
`row_hash_mismatch`, although nothing was changed. On a row with no usage record, its reads,
verification, and export fail instead. Stop every old instance before you start the new release,
and run `POST /v1/ai-audit-logs/verify` or a compliance export only after all instances are
upgraded.

## Checking an install

Connected as the API role, this query must return no rows:

```sql
SELECT table_name, privilege_type
FROM information_schema.role_table_grants
WHERE grantee = current_user
  AND table_name IN ('privacy_consents', 'audit_logs', 'ai_scoring_audit_logs')
  AND privilege_type IN ('UPDATE', 'DELETE', 'TRUNCATE');
```

The API's startup log shows the same thing: with the roles above, it logs no warning about the
append-only tables.

### Stage-entry email delivery

Application intake and stage moves store one automation run per email and enqueue the
stage-entry task in the same transaction. The worker claims each run before sending and
records its result using the claim token. Each run has at most five send attempts. Two live
deliveries cannot send the same run concurrently. A periodic recovery job re-enqueues lost
tasks when unfinished work is older than 15 minutes.

Delivery is at least once for runs that can be sent and the provider accepts. If a claim
expires before its result is written, a retry may repeat an email. The run ID is the
idempotency key for every attempt, so providers that honor it can suppress duplicates.
SMTP recipients may receive duplicates. Erasure skips pending and claimed runs. An email
that has already been handed to a provider cannot be recalled, and the audit trail records
both successful sends and potentially incomplete delivery during erasure.

## Re-scoring after a change of the match settings

A save that changes how a job is scored re-scores every application of that job that has a score.
The save itself answers at once, and the workers do the rest in the background. Until an
application is scored again, the matches page counts it as pending and does not rank it.

The time grows with the number of scored applications. Each API process re-scores two applications
at a time. The volume runs, each on one machine with 4 CPUs that also ran PostgreSQL and the load
generator, re-scored 51 to 57 a second (51.5 for a single save, measured over five minutes). These
times are calculated from that rate:

| Scored applications in the job | Until every score is current |
| ---: | ---: |
| 1,000 | about 20 seconds |
| 10,000 | about 3 minutes |
| 120,000 | about 35 to 40 minutes |

Expect other times on other hardware. All organizations share the queue, so a change on a very
large job can also delay the re-score of another job. Change the settings of a very large job when
nobody needs its ranking for a while. Nothing has to be restarted or repaired while the scores
settle.

## Rebuilding the ranking state

`application_ranking_states` holds, per application, the facts the ranked list of a job reads
(ADR 0016 A11). Database triggers keep it, and it holds only copies of data stored elsewhere.
Compute it again after a data-only restore, after an identity digest key is retired, or when a
comparison finds a difference.

A data-only restore must load with triggers off (`pg_restore --data-only --disable-triggers` as a
superuser, or `SET session_replication_role = replica` in the session that loads). With triggers
on, they write `application_ranking_states` rows while the other tables load, and these collide
with the restored ones.

Run this as the database owner, in one transaction:

```sql
BEGIN;
SET LOCAL talvoro.system_access = 'on';
-- Every address is checked again by the worker. Until then it counts as a previous address.
UPDATE candidate_documents SET under_previous_address = NULL
WHERE under_previous_address IS NOT NULL AND channel IN ('fast_apply', 'inbound_email');
SELECT veytor_refresh_ranking_states(organization_id, array_agg(DISTINCT candidate_id))
FROM applications
GROUP BY organization_id;
COMMIT;
```

The worker task `matching.record_addresses` then fills the addresses, 500 candidates a minute.
Scores from Fast Apply and inbound email resumes are listed again as it reaches them.

The upgrade that adds the table starts the same way, with no address checked. Until the task has
checked a stored resume, some applications are in neither list and in no count. A candidate whose
check fails is logged and skipped, and the task tries it again on its next run.
