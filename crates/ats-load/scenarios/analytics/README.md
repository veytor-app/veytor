# Scenario: analytics

The dashboards and the drill-down (docs/specs/recruiting-analytics-and-spam-clusters.md §10).

## Dataset

The pipeline board's reference dataset (`../pipeline-board/seed.sql`), then `seed.sql`: two
transitions per application that left `applied` and one for the others, one approval and two
openings (one filled) per job, two consent grants for one candidate in five, and one completed
export request for one candidate in a hundred. One application in ten has an offer (accepted,
declined, sent, or withdrawn, with its approval), and one in ten a booked scheduling link with one
interview, confirmed or cancelled. The scorecards are those of the board's seed.

The period is fixed, 2025-12-01 to 2026-11-30 (365 days, around every seeded row), over every unit.

## Load profile

1. **Each dashboard alone**, then **the drill-down alone**: one session, 100 requests each, in an
   API process of its own, so each has its own request log. The drill-down takes the first page of
   the organization funnel's `applied` and `screening` bars, of the `staff` source, of the large
   job's `applied` bar, and of the offer funnel's `created` bar, in turn.
2. **The board under analytics:** the pipeline board scenario's paced mix (50 people, one request
   each every 10 seconds, 3,000 requests), while 5 more sessions read the dashboards in a closed
   loop. The board's own budgets apply and judge it (without `live_delivery`, which needs the live
   writer's run). There is no pass without a pause.

`--operations` changes the board's part only.
