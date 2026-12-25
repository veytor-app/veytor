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

After the phases, the API runs once more until the fan-out of the last save has paged all 120,000
applications (240 batches of at most 500). The run fails when that takes more than 10 minutes.

## Run

```sh
cargo build --release -p ats-api -p ats-load
DATABASE_URL=postgres://… target/release/ats-load run match-ranking --api-bin target/release/ats-api
```
