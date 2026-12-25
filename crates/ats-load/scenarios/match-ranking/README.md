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

Each operation runs on its own, one after the other, with 50 concurrent sessions and no think time:
the API logs the same route for the four kinds of ranking read, so a mixed run could not tell them
apart. Each phase restarts the API and reads its own log. `--operations` is shared equally among the
eight operations. `match_settings_save` runs last, because every save that changes the settings makes
the stored scores stale; its sessions alternate between two sets of weights. The `ranking_scored_*` operations read the second
job. The run compares every stored ranking state of both jobs with the full rule (ADR 0016 A11) before
the save phase, while the scores are current, and again after the load. It fails on a difference,
and when the first comparison finds a job with no scored row.

## Where the time goes

Each operation also runs with one session (50 requests, the API logging its statements), and each
read once more with one session after the criterion is renamed in SQL, as right after a criteria
edit. The background tasks that the saves leave are dropped before the save runs with one session.
For each pass the report gives the CPU of each process per request, the time the database's
backends spent running and waiting (`pg_stat_activity`, looked at every 20 ms), and the time of
each statement. The pass with all the sessions is the one the budgets judge; the looks at the
backends run beside it.

## Run

```sh
cargo build --release -p ats-api -p ats-load
DATABASE_URL=postgres://… target/release/ats-load run match-ranking --api-bin target/release/ats-api
```
