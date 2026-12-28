---
status: proposed
---

# Migration importer: the upload, the planner, and a commit that does what a staff user would do

The spec `docs/specs/migration-importer.md` (revision 63 and later, §11.2) leaves three architecture decisions to an ADR: A1 (the commit worker), A2 (the existing write functions without automations) and A4 (the upload and the parser). This ADR answers them. The spec owns product behaviour and follows this ADR on these contracts. No other ADR changes: ADR 0003 (`TenantTx`), ADR 0004 (erasure, the candidate lock), ADR 0008 §2 and §3 (transactional enqueue, lock order), ADR 0009 (pipeline events), ADR 0010 (identity keys) and ADR 0014 A5 (uploads) apply as they are.

The guiding rule is the spec's: an import does what a staff user would do who types each row into Veytor. So the importer gets no write path of its own.

## Decision

### A1. The jobs and the commit worker

- **Four queues:** `imports.inspect`, `imports.dry_run`, `imports.commit` and the scheduled `imports.sweep`. A payload is the organization, the batch and the revision it was queued for, and nothing else. In the protected layout of ADR 0008 §2 each queue is bound like every other: the API login enqueues the first three on the tenant connection of the request, and the worker login claims all four and enqueues `imports.commit` for its continuation.
- **Scope and principal.** Each job is one named function of `ats_core::imports`, which mints the `TenantScope` of the payload's organization, as `pipeline::automations::run_transition` does. A batch of another organization is then not found under row-level security, and the job does nothing. Writes carry the committing user as actor (`CreatedBy::User`). No session is involved.
- **Authorization per row.** Each row transaction reads that the user is active and still holds `imports.manage`, `candidates.manage` and `applications.manage` in the unit, through the function the API uses. It takes no lock for this: a revocation takes effect from the next row on. It also reads that the unit is not archived, the same way: an import may do only what its user could do, and an archived unit answers `404` to them.
- **One row, one guarded transaction.** The planner runs again inside it, on what the locks show. The locks follow ADR 0008 §3, outermost first:
  1. for a new candidate, the unit row `FOR SHARE` (its retention setting);
  2. the candidate rows the row names, in ascending ID order: `FOR UPDATE` for a joined candidate, which the row writes, and `FOR KEY SHARE` for one it only names, such as the holder of a key. A row the preview refused takes only these `FOR KEY SHARE` locks and the batch;
  3. when the row names a job and creates or joins a candidate: the job gate, shared (ADR 0005 §1), then the job row, then the first active stage and the target stage, the rows `FOR SHARE`;
  4. the number lock of the phone, when one is added;
  5. **the batch row `FOR NO KEY UPDATE`, last.**

  Holders are found without a lock, locked, and read again. When they changed, or a unique index fires, the transaction rolls back and the row is decided once more. A second collision leaves the row to the job's retry.
- **The batch comes last because an erasure takes the candidate first.** With the batch first, an import and an erasure of the same person could wait for each other. Under the batch lock the row checks that the batch is still `committing`, without a stop request and before `expires_at`; otherwise it rolls back.
- **The claim is the row's outcome.** The last write is `UPDATE import_rows SET committed_action … WHERE committed_action IS NULL`. When it changes no row, another delivery wrote it, and the transaction rolls back. So a restart and a duplicate delivery write each row once, with no lease.
- **Progress.** A run takes the first 200 rows without an outcome, in line order, and enqueues its continuation in the transaction of its last row. `processed_rows` is raised in each row's transaction, under the batch lock.
- **One commit per unit:** a partial unique index on `(organization_id, business_unit_id) WHERE status = 'committing'`. Its violation is `409 import-in-progress`.
- **A lost job never blocks a unit.** `imports.sweep` runs every 5 minutes. It ends as `failed` with `job_failed` a batch in `inspecting`, `validating` or `committing` that has no live task and has not changed for 15 minutes, and expires due batches. The user imports the same file again, and the applied lines are skipped.
- **One function ends a batch.** `imports::finish(tx, batch, status)` sets the status, the counts and the purge in one transaction. The worker, the sweep, a cancel and an erasure all call it. An erasure holds the batch lock, so no row is in flight, and it ends a committing batch at once.
- **Finding the batches that name a candidate.** `import_batch_candidates` has one row for each batch and candidate that a row of the batch names as target, result or conflict. Its primary key starts with the organization, the unit and the candidate. An array with a GIN index does not work here: `@>` is not leakproof, so under forced row-level security no query can use the index. The erasure locks those batches in ascending ID order, and the end of a batch deletes its links.
- **Digests.** `file_digest` and `mapping_digest` are HMACs under `DigestKeys::organization_key` with the new labels `import-file` and `import-mapping`. The mapping is serialized from its Rust type with sorted maps, after defaults are filled in and with the effective format, encoding and delimiter.

### A2. The existing functions, with two switches

- **What moves.** Creating a candidate and adding a key are today route handlers of `ats-api` (`create_candidate`, `update_candidate`). Their transaction bodies move to `ats_core::candidates::write`: conflicts, the insert or update, the audit rows, the privacy notice and the key change notice. The routes and the importer call the same functions, which return what is left to send after the commit. The change moves code and alters no answer: the existing route tests stay as they are.
- **Automations.** `pipeline::applications::Dispatch` gets a third value, `Skip`: no automation run and no job, and the application is stored with `automations_held = false`. `Move` gets the same choice. **`Hold` is not used:** the board shows a held application as unconfirmed, and a later release would run the automations. With `Skip`, a later move by a person runs the automations of the stage it enters, as usual.
- **Activity.** Today every one of these functions sets the candidate's last activity to the time of the write. They get an explicit choice: `Now` (every existing caller), `At(time)` for a candidate the import creates from a dated row, and `Keep` for a merge, which leaves `last_activity_at` and `retention_until` untouched. `repo::candidates::update` also uses its activity argument as the time of the write, for number marks, screening and offer links. The two become separate arguments, so an old date never reaches those.
- **Pipeline events stay ordinary.** Each row records its events in its own transaction, as ADR 0009 §2 and §3 require. We rejected one event per job at the end: until then an open board would say it is live while it is stale. The cost is bounded, because the hub merges the events of one poll by job and kind, and the board has one refresh running and at most one waiting.
- **Two transitions.** An application is created in the first active stage and then moved to the mapped stage, as a person would do it, in one transaction. The history reads the same as for a typed row.
- **Sending.** The notice email is enqueued in the row's transaction. The phone notice and the key change notice get their first turn after the commit, through the existing functions, and their existing sweeps cover a crash in between.

### A4. The upload and the parser

- **The parser reads from a byte source.** `ats_core::imports::reader` takes a `BufRead` and the limits of §6.1, and yields columns, records or one typed error. It never asks for the whole file. Its caller may hold the file, because the object store reads and writes whole objects and the file is at most 25 MiB.
- **Memory is bounded by admission, not by the file.** Before the API reads the body of an upload, it takes an upload place: at most 4 at a time per process and 2 per organization. These places are the importer's own, so an import never takes those of resumes and applications. The place is held until the bytes are dropped, also when the client leaves during the store write. The body must arrive within 5 minutes. The API validates at most 2 uploads at a time per process. An upload that waits for a place or for its validation waits up to 5 seconds and then gets the retryable `503`, as does one whose body takes too long. An upload beyond the waiting places gets that `503` at once. Each import queue runs one task at a time per worker process. Parsing runs on the blocking pool, never on an async thread.
- **Order of an upload:** take an upload place, read the body under the limits, validate it, take the staff upload permit, commit the orphan row, `PUT`, and then one transaction that locks the orphan row, inserts the batch, enqueues `imports.inspect` and removes the orphan row. This is ADR 0014 A5. A file that fails the validation never reaches the store.
- **Content kinds.** `ContentKind` gets `Csv` and `Json`. They have no signature, so the store only checks that the bytes are text without a `NUL`; the parser is the real check. No route serves an import file back.
- **The preview is computed outside the write.** `imports.dry_run` parses and validates, looks up the keys in one read snapshot and plans. Then one transaction locks the candidates the plan names, then the batch, checks status and revision, and replaces the rows with set-based statements of 1,000 rows each.

### Budgets

The volume run gets an import scenario: 50,000 rows into an empty unit with one job, and the same file again.

| Step | Budget |
| :--- | :--- |
| Dry run, from the claim to `previewed` | 2 minutes |
| Commit, all rows | 30 minutes |
| Any single write transaction of the importer | 3 seconds |

- These are targets. The first run of the scenario met them on an 8-CPU host: dry run 2 seconds, commit 11 minutes, longest write transaction 1.8 seconds. It needed two indexes for lookups that the ranking and re-score triggers make for each row written; without them the commit read every row of the organization for each row and took 41 minutes.
- The third one protects others: a long write transaction delays the live boards of every tenant (ADR 0009 §2). If it is missed, boards show `delayed` and recover.
- The empty unit matters. A bulk load into tables without statistics once ran for hours, because the planner chose bad plans for the foreign keys. Rows are therefore never committed in one large transaction, and no trigger is ever disabled.

## Consequences

- **S1** delivers the tables, the reader, the planner, inspection, the dry run, `finish`, the sweep and the erasure provider. **S2** delivers the moved functions, the two switches, the commit worker and the volume scenario.
- **An old file can bring back a person who was erased.** Veytor keeps no list of erased people, so it cannot detect this. The user confirms that they removed them, and the audit log records it. A suppression list is Phase 2 in the spec.
- **A revoked user's import stops at the next row.** The rows written before that stay, as rows typed by that user would.
- **An open board refreshes for as long as an import writes to its job.**

## Required tests

- An import row and an erasure of the same candidate, in both orders, on two connections: both end, and no value of the candidate stays in the batch.
- Two deliveries of one commit job at the same time write each row once.
- A row rolled back after its domain writes leaves no candidate, event, audit row or job.
- After an import, a person's move runs the automations of the new stage, and the import itself ran none.
- A merge leaves `last_activity_at` and `retention_until` unchanged. A dated new candidate with an application keeps the row's date.
- A batch whose task was lost ends as `failed`, and the unit can commit again.
- A subscriber of the board receives an event for an imported application while the import still runs.
