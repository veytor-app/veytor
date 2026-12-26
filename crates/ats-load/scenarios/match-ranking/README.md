# match-ranking

The read and save budgets of the resume matching spec §6.8.

## Dataset

Two open jobs of 120,000 applications each in one organization. The first holds 100,000 with a
current evaluation, 10,000 pending (consented, with a resume and no parse) and 10,000 not scored (no
consent); every application of the second is scored. Candidates hold one resume each: a quarter came
through Fast Apply and a quarter by inbound email, with the digests of their addresses under the
run's key, and the rest were uploaded by staff. The fake provider is configured, so the API has an
embedding model; no request reaches a provider during the read phases.

## Load

Each operation runs on its own, one after the other: the API logs the same route for the four kinds
of ranking read, so a mixed run could not tell them apart. Each pass restarts the API and reads its
own log. `--operations` is shared equally among the eight operations. Each is **judged on its paced
pass**: 50 people, one request each every 10 seconds. It then runs with 50 sessions and no think
time, whose latencies are not judged and whose errors fail the run. `match_settings_save` runs last,
because every save that changes the settings makes the stored scores stale; its sessions alternate
between two sets of weights. The `ranking_scored_*` operations read the second job. The run compares
every stored ranking state of both jobs with the full rule (ADR 0016 A11) before the save phase,
while the scores are current, and again after the load. It fails on a difference, and when the first
comparison finds a job with no scored row.

## The 120 s phase after the paced save

After the paced `match_settings_save`, the API runs once more for 120 s with no request. The report
and the summary give the re-score children its workers finished a second, and the children pending
before and after. No budget judges it. A run with `--hold-tasks on` has no such phase.

## Where the time goes

Each operation also runs with one session (50 requests, the API logging its statements), and each
read once more with one session after the criterion is renamed in SQL, as right after a criteria
edit. The background tasks that the saves leave are dropped before the save runs with one session.
For each pass other than the paced one the report gives the CPU of each process per request, the time the database's
backends spent running and waiting (`pg_stat_activity`, looked at every 20 ms), and the time of
each statement. 

After the phases, the API runs once more, takes one new save, and runs until the fan-out of the last save has paged all 120,000
applications (240 batches of at most 500). The run fails when that takes more than 10 minutes.

## Run

```sh
cargo build --release -p ats-api -p ats-load
DATABASE_URL=postgres://… target/release/ats-load run match-ranking --api-bin target/release/ats-api
```
