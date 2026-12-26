# Scenario: pipeline-board

The first scenario of the volume harness (docs/specs/pipeline-and-scorecards.md §7.9, ADR 0008 §6).

## Reference dataset (`seed.sql`)

- One organization, one business unit, one user, and one administrator API key for the run (the key is
  new for every run and only its hash is stored).
- The **large job**: the six default stages and 120,000 applications. Rows 0 to 99,999 are in
  `screening`; the 20,000 after them are 4,000 each in `applied`, `interview`, `offer`, `hired`, and
  `rejected`.
- 50 **other jobs** of 1,000 applications each; the stage cycles through the six stages by row index.
- One candidate per application with a generated name (accented letters) and a generated
  `@volume.example.test` email. No real person's data.
- **Ties.** In the large job, every application whose row index is a multiple of ten shares its
  `stage_entered_at` with the 99 others of the same thousand (row index divided by 1,000), as a bulk
  move leaves them. A thousand never crosses a stage boundary, so the 100 tied rows are in one stage.
  The other jobs have no ties.
- Not seeded: `stage_transitions` (history is not read by the board). Panel rows are seeded; see
  "Panel rows" below.

## The partition

The **row index** `i` of an application is its position in `created_at` order within its job (the
seed sets `created_at` to the fixed base plus `i` seconds). **A session moves only the applications of
the large job whose row index `i` has `i % 50 = s`**, where `s` is the session's index. So no two
sessions race on one card. (The spec's "application ID modulo 50" is not defined for a UUID; the seeded
row index is the deterministic stand-in.) The sessions move only applications that start in an active
stage; moves go between the four active stages (the hired and rejected stages are terminal).

## Load profile

The run has this order:

1. Live delivery (below).
2. **The paced mix, judged:** 50 people, one request each every 10 seconds, 3,000 requests.
3. The heap-fetch check and both recounts.
4. **The pass without a pause:** 50 sessions in closed loops, 20,000 operations by default (400 per
   session). Its latencies are not judged. Its errors fail the run.
5. Both recounts again.

Each operation: 90% a read, 10% a move.

- A read is a **board load** or a **column page**, in equal parts; one read in ten is on one of the 50
  other jobs.
- A column page picks one of the six stages in equal parts, then a depth: the first page, or after one
  of the cursors the run took every 250 cards of the large job's column (every 50 of an other job's),
  in equal parts. A cursor is only a position, so it stays valid while cards move.
- A move is a **single move**, or, one in ten, a **bulk move of 100** (100 distinct applications of the
  session's partition, each with its own `from_stage_id`).
- Pages hold 50 cards (the API's default).

## Budgets (`budgets.json`)

| Operation | p95 |
| :--- | ---: |
| `board_load` | 150 ms |
| `column_page` | 50 ms |
| `single_move` | 75 ms |
| `bulk_move` | 500 ms |

## Counts

The board reads each stage's `application_count` from the stored changes (ADR 0008 §6). After the
paced pass, and again after the pass without a pause, the run compares the stored count of every job and stage with a full recount of
`applications` and fails on any difference.

The matched count of a filtered board is still counted at read time, and must stay an index-only scan
for time bounds alone (bounds that include every
application of the large job, `applications_board_idx`) and for `scorecards=pending`
(`applications_board_requested_idx`). The check reads the plan of the production filtered board of the
large job (`EXPLAIN (ANALYZE)`, no parallel workers) once per case, after the paced pass. It does not vacuum
first: what autovacuum has not yet cleaned counts. The heap fetches are reported beside the rows
counted and never fail the run; a plan that is no longer an index-only scan does.

## What is measured

The latency is the one the API logs, from the request reaching the logging layer to the response being
ready. The API builds every response of this scenario in memory, so this is the time to the last byte
up to the write of the socket. The run shares its machine with the API and PostgreSQL; the report names
it, because a latency means nothing without its machine. The API's pool is 20 connections (the default
is 10) against 50 people, or 50 sessions without a pause.

## Panel rows

10% of the cards (every application whose row index `i` has `i % 10 = 3`, in every job) hold one
scorecard row of the unit's user in the card's stage: `requested` when `i % 20 = 3`, `submitted` when
`i % 20 = 13`. That is 17,000 rows, 8,500 of each. The seed sets `scorecards_requested` and
`scorecards_submitted` of those applications from a recount. After the load, the run recounts the rows
of every application and fails when any counter differs. Moves never write scorecard rows, so a
difference means a move changed a counter.

### Live and filtered reads

Before the mixed passes, four cookie sessions subscribe to the large job. A single
writer moves 100 distinct applications, waiting for every subscriber on each
move. The runner pairs the API's commit acknowledgement timestamp with each
frame's arrival on the same machine. It requires 400 matching deliveries, with
a p95 of at most 1,000 ms. A missing or out-of-order move fails the run.
The runner reloads current stages before starting the paced mix.

Half the reads in the mix use the ordinary budgets. The other half
alternate between accent-insensitive name search and a scorecard status filter.
The API logs a boolean for this classification and never logs search text.
The filtered p95 limits are 300 ms for boards and 200 ms for column pages.
