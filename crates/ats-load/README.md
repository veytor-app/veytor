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
3. Starts N sessions, each a closed loop with no think time and no `sleep`, choosing operations from
   a seeded generator (SplitMix64) until a **fixed number of operations** is done, then checks that
   every response was the expected `2xx`.
4. Reads the server-side latency of every request from the API's `request` log line: the time from
   receiving the request to the response being ready, by route template and status, never a path
   value or PII. The percentiles (nearest rank) are computed in process.
5. Compares the p95 of each operation with `scenarios/<name>/budgets.json`, and the Heap Fetches of the
   board's counts that still read an index with `max_heap_fetch_percent`.
6. Compares the stored count of every job and stage with a full recount of `applications`.
7. Reports the CPU time that the API, PostgreSQL (every `postgres` process of the machine) and
   `ats-load` each used during the load, in seconds and as a share of the machine's CPUs.
8. Writes a JSON report and a Markdown summary naming the runner (`ATS_LOAD_RUNNER`, the OS, the
   architecture, and the CPU count) it measured on.

The run fails (exit 1) on a missed budget, on any error, when the API's log lacks a request the sessions
sent, when the Heap Fetches of such a count exceed the limit, when a stored stage count differs from a
recount, or when a scorecard counter differs from a recount of the panel rows. Exit 3 is a failure of the harness itself.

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
`--db-connections` (the API's pool, default 20) change the run; a run with other numbers is a
measurement, not the scenario.

## Paced mode

`pipeline-board` and `match-ranking` also run a paced load: 50 people, one request each every 5
seconds, 10 requests a second in all. It is extra information, with no budget and no verdict: its
errors are shown and do not fail the run. A request is timed by the client from its planned start,
so a late answer does not hide the wait of the next request. The report gives p50, p95 and the
CPU share of each process.

- `match-ranking` paces each operation alone, with as many requests as its pass without a pause:
  the reads before the save phase, the save after it.
- `pipeline-board` paces the board's mix after everything that is judged, with at most 3,000
  requests. The CPU share is that of the mix. `live_delivery` is not paced.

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
