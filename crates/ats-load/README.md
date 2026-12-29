# ats-load: the shared volume harness

`ats-load` measures the built API on a seeded reference dataset. It is shared infrastructure:
every epic that has a volume budget adds a scenario (ATS-004 S6 and S7, then ATS-005 and ATS-006).
It is never part of the pull request gate and never an `#[ignore]` test: `.github/workflows/volume.yml`
runs it on a schedule and on demand. A green run of every scenario of an epic on the release commit
is a release criterion of that epic.

## What a run does

1. Starts the release `ats-api` binary on a loopback port, which migrates a **new, empty** database.
2. Seeds the scenario's profile in SQL (`scenarios/<name>/seed.sql`). Every value derives from a
   row index, never from a clock or `random()`, so every run seeds the same rows. The run vacuums
   the big tables, as a restored production database would be.
3. Drives the load the budgets judge, **50 people at work**: each sends one request every 10
   seconds and their starts are spread evenly, 5 requests a second in all. The planned start of a
   request does not move when an earlier answer is late. Operations come from a seeded generator
   (SplitMix64) until a **fixed number of operations** is done, and every response must be the
   expected `2xx`. No request is retried.
4. Reads the server-side latency of every request from the API's `request` log line: the time from
   receiving the request to the response being ready, by route template and status, never a path
   value or PII. The percentiles (nearest rank) are computed in process.
5. Compares the p95 of each operation in that paced pass with `scenarios/<name>/budgets.json`, and
   reports the Heap Fetches of the board's counts that still read an index beside the rows counted.
   That figure never fails the run.
6. Compares the stored count of every job and stage with a full recount of `applications`.
7. Reports the CPU time that the API, PostgreSQL (every `postgres` process of the machine) and
   `ats-load` each used during the load, in seconds and as a share of the machine's CPUs.
8. Writes a JSON report and a Markdown summary naming the runner (`ATS_LOAD_RUNNER`, the OS, the
   architecture, and the CPU count) it measured on.

The run fails (exit 1) on a missed budget, on any error in any pass, when the API's log lacks a request the sessions
sent, when such a count is no longer an index-only scan, when a stored stage count differs from a
recount, when a stored ranking state differs from the full rule, when the fan-out of the last save takes
over 10 minutes, or when a scorecard counter differs from a recount of the panel rows. Exit 3 is a failure of the harness itself.

```sh
cargo build --release -p ats-api -p ats-load
DATABASE_URL=postgres://… target/release/ats-load run pipeline-board \
  --api-bin target/release/ats-api --report report.json --summary summary.md
```

Create the role `talvoro_search_owner` before the database migrates, as
[`docs/deployment/database.md`](../../docs/deployment/database.md) says. Without it a search runs under
row-level security without its trigram index, and the run measures that slow path. The workflow checks
the owner of the search function before the load.

Use a new database for every run: the API stores its identity digest key in the database, and the seed
refuses a database that holds it already. `--operations`, `--sessions`, `--seed`, `--listen-addr`, and
`--db-connections` (the API's pool, default 20) change the run. `--operations` sizes the pass
without a pause (the board's paced pass takes at most 3,000 of them); `--sessions` changes only the
pass without a pause; a run with other numbers is a
measurement, not the scenario.

## The pass without a pause

`pipeline-board` and `match-ranking` also drive N sessions (50) in closed loops with no think time,
after the paced pass. It shows how the API behaves at the limit of the machine. Its latencies are
reported and not judged. Its errors still fail the run.

The report also times each request of the paced pass from its planned start, as the client saw it,
so that a late answer does not hide the wait of the next one. That time is not judged.

## Lock waits of the settings save

While the paced `match_settings_save` of `match-ranking` runs, a sampler looks every 20 ms for
backends that wait for a lock and records who blocks them (`pg_blocking_pids`): the row waited for,
both statements, and the age of the blocker's transaction. Two flags narrow a local measurement,
and a run that uses them is not the scenario:

- `--only <operation>` runs just the paced pass of one `match-ranking` operation. A run with
  `--only match_settings_save` measures no settle rate of the re-score children.
- `--hold-tasks on` delays every task the paced save enqueues by a day, with a trigger in the
  throwaway database, so the save runs as it ships while no worker takes its tasks.

## Adding a scenario

1. `scenarios/<name>/seed.sql`, `budgets.json`, and a `README.md` that states the dataset, the load
   profile, and every choice the spec leaves open.
2. A module in `src/scenario/` with the operations (name, method, route template as the API logs it),
   the session loop, and any check beyond latency.
3. A budget for every operation, and no budget for an operation the scenario does not run: the run
   fails on either.
4. A job of its own in `volume.yml`.

## Scenarios

- `pipeline-board`: ATS-004 §7.9. See `scenarios/pipeline-board/README.md`.
- `analytics`: ATS-016 §10. See `scenarios/analytics/README.md`.
- `imports`: ADR 0024, "Budgets". One person, one file of 50,000 rows; its steps are timed, not paced. See
  `scenarios/imports/README.md`.
