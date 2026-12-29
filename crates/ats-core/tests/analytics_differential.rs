//! PostgreSQL against `ReferenceNaiveAnalyticsFold` over generated histories, and the funnel
//! bounds (analytics spec §10).

use std::collections::BTreeMap;

use ats_core::analytics::reference::{
    Application, Approval, Candidate, Consent, FoldInput, Job, Opening, PrivacyRequest, Stage,
    fold, seed, snapshot_at, units,
};
use ats_core::analytics::{
    Dashboard, DashboardRequest, DrilldownRequest, Measure, MetricValue, Period, Widget, dashboard,
    decode_cursor, drilldown,
};
use ats_core::db;
use ats_core::ids::JobId;
use ats_core::repo::applications::Cursor;
use ats_core::testing::TestDatabase;
use jiff::{Timestamp, ToSpan};
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use sqlx::PgPool;
use uuid::Uuid;

/// The requested period is March 2026; the histories start before it and end after it.
const FROM: &str = "2026-03-01";
const TO: &str = "2026-03-31";
const AS_OF: &str = "2026-04-10T12:00:00Z";

async fn database() -> (TestDatabase, PgPool) {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    (database, pool)
}

fn as_of() -> Timestamp {
    AS_OF.parse().unwrap()
}

/// Times with the period's edges over-represented.
fn time() -> impl Strategy<Value = Timestamp> {
    let edge = prop_oneof![
        Just("2026-03-01T00:00:00Z"),
        Just("2026-02-28T23:59:59.999999Z"),
        Just("2026-03-31T23:59:59.999999Z"),
        Just("2026-04-01T00:00:00Z"),
        Just(AS_OF),
        Just("2026-04-09T12:00:00Z"),
    ]
    .prop_map(|text| text.parse::<Timestamp>().unwrap());
    let any = (0_i64..100 * 86_400, 0_i64..2).prop_map(|(seconds, half)| {
        "2026-01-20T00:00:00Z".parse::<Timestamp>().unwrap()
            + seconds.seconds()
            + (half * 500_000).microseconds()
    });
    prop_oneof![1 => edge, 4 => any]
}

/// Kind, status, creation, due date, completion and origin of a privacy request.
type RequestSpec = (
    &'static str,
    &'static str,
    Timestamp,
    Timestamp,
    Timestamp,
    Option<&'static str>,
);

/// The stages of a job: the defaults in some order, custom stages, and archived ones.
#[derive(Debug, Clone)]
struct JobSpec {
    unit: usize,
    status: &'static str,
    opened: Option<Timestamp>,
    /// `(default key or a custom stage, archived)`, in board order.
    active: Vec<(Option<&'static str>, bool)>,
    openings: Vec<(&'static str, Timestamp, Timestamp)>,
    approvals: Vec<(&'static str, Timestamp)>,
}

fn job_spec() -> impl Strategy<Value = JobSpec> {
    let defaults = Just(vec!["applied", "screening", "interview", "offer"]).prop_shuffle();
    let ordered = prop_oneof![
        3 => Just(vec!["applied", "screening", "interview", "offer"]),
        1 => defaults,
    ];
    let active = (
        ordered,
        proptest::collection::vec((0_usize..5, any::<bool>()), 0..3),
        proptest::collection::vec(prop::bool::weighted(0.15), 6),
    )
        .prop_map(|(keys, custom, archived)| {
            let mut stages: Vec<Option<&'static str>> = keys.into_iter().map(Some).collect();
            for (at, _) in custom {
                stages.insert(at.min(stages.len()), None);
            }
            stages
                .into_iter()
                .enumerate()
                .map(|(i, key)| (key, archived.get(i).copied().unwrap_or(false)))
                .collect()
        });
    let opening = (
        prop_oneof![Just("open"), Just("filled"), Just("cancelled")],
        time(),
        time(),
    );
    (
        0_usize..2,
        prop_oneof![Just("open"), Just("draft"), Just("closed"), Just("filled")],
        proptest::option::of(time()),
        active,
        proptest::collection::vec(opening, 0..3),
        proptest::collection::vec(
            (prop_oneof![Just("approved"), Just("rejected")], time()),
            0..2,
        ),
    )
        .prop_map(
            |(unit, status, opened, active, openings, approvals)| JobSpec {
                unit,
                status,
                opened: if matches!(status, "open" | "filled") {
                    opened.or(Some("2026-02-01T00:00:00Z".parse().unwrap()))
                } else {
                    opened
                },
                active,
                openings,
                approvals,
            },
        )
}

#[derive(Debug, Clone)]
struct ApplicationSpec {
    job: usize,
    source: &'static str,
    created: Timestamp,
    /// Stage picks (any stage, so backward moves and skips) with their times, so a move lands on
    /// a period edge as often as a creation does.
    moves: Vec<(usize, Timestamp)>,
    hired_at_creation: bool,
    anonymized: Option<Timestamp>,
    retention: Timestamp,
    consents: Vec<(
        &'static str,
        &'static str,
        i32,
        Timestamp,
        Option<Timestamp>,
    )>,
    requests: Vec<RequestSpec>,
}

fn application_spec() -> impl Strategy<Value = ApplicationSpec> {
    let consent = (
        prop_oneof![
            Just("ai_scoring"),
            Just("interview_recording"),
            Just("talent_pool")
        ],
        prop_oneof![3 => Just("granted"), 1 => Just("withdrawn"), 1 => Just("expired")],
        1_i32..3,
        time(),
        proptest::option::of(time()),
    );
    let request = (
        prop_oneof![
            Just("export"),
            Just("erasure"),
            Just("human_review"),
            Just("dispute")
        ],
        prop_oneof![Just("open"), Just("scheduled"), Just("completed")],
        time(),
        time(),
        time(),
        prop_oneof![Just(None), Just(Some("portal_export")), Just(Some("staff"))],
    );
    (
        (
            0_usize..3,
            prop_oneof![
                Just("staff"),
                Just("career_site"),
                Just("job_board"),
                Just("referral")
            ],
            time(),
            proptest::collection::vec(
                (prop_oneof![2 => 0_usize..16, 1 => Just(usize::MAX)], time()),
                0..5,
            ),
            prop::bool::weighted(0.08),
        ),
        proptest::option::weighted(0.15, time()),
        time(),
        proptest::collection::vec(consent, 0..5),
        proptest::collection::vec(request, 0..3),
    )
        .prop_map(
            |(
                (job, source, created, moves, hired_at_creation),
                anonymized,
                retention,
                consents,
                requests,
            )| {
                ApplicationSpec {
                    job,
                    source,
                    created,
                    moves,
                    hired_at_creation,
                    anonymized,
                    retention,
                    consents,
                    requests,
                }
            },
        )
}

#[derive(Debug, Clone)]
struct History {
    jobs: Vec<JobSpec>,
    applications: Vec<ApplicationSpec>,
    deletions: Vec<Timestamp>,
}

fn history() -> impl Strategy<Value = History> {
    (
        proptest::collection::vec(job_spec(), 1..4),
        proptest::collection::vec(application_spec(), 0..12),
        proptest::collection::vec(time(), 0..3),
    )
        .prop_map(|(jobs, applications, deletions)| History {
            jobs,
            applications,
            deletions,
        })
}

/// The minimum notice versions are one global row per country and purpose, so every case uses
/// the same ones: 2 for `talent_pool`, 1 otherwise.
fn minimums() -> BTreeMap<&'static str, i32> {
    BTreeMap::from([("talent_pool", 2)])
}

fn build(history: &History) -> FoldInput {
    let mut input = FoldInput {
        units: vec![Uuid::new_v4(), Uuid::new_v4()],
        minimum_notice: minimums(),
        ..FoldInput::default()
    };
    let mut job_stages: Vec<Vec<Uuid>> = Vec::new();
    for (j, spec) in history.jobs.iter().enumerate() {
        let id = Uuid::new_v4();
        input.jobs.push(Job {
            id,
            unit: input.units[spec.unit],
            title: format!("Job {}", (j + 1) % 3),
            status: spec.status,
            opened_at: spec.opened,
        });
        let mut ids = Vec::new();
        for (i, (key, archived)) in spec.active.iter().enumerate() {
            let stage = Uuid::new_v4();
            ids.push(stage);
            input.stages.push(Stage {
                id: stage,
                job: id,
                category: "active",
                default_key: *key,
                name: key.is_none().then(|| format!("Custom {i}")),
                position: format!("{}", (b'B' + i as u8) as char),
                archived: *archived,
            });
        }
        for (category, position) in [("hired", "x"), ("rejected", "y")] {
            let stage = Uuid::new_v4();
            ids.push(stage);
            input.stages.push(Stage {
                id: stage,
                job: id,
                category,
                default_key: Some(category),
                name: None,
                position: position.to_owned(),
                archived: false,
            });
        }
        job_stages.push(ids);
        for (status, created_at, filled_at) in &spec.openings {
            input.openings.push(Opening {
                job: id,
                status,
                created_at: *created_at,
                filled_at: (*status == "filled").then_some(*filled_at),
            });
        }
        for (decision, decided_at) in &spec.approvals {
            input.approvals.push(Approval {
                job: id,
                decision,
                decided_at: *decided_at,
            });
        }
    }
    for spec in &history.applications {
        let job = spec.job % input.jobs.len();
        let stages = &job_stages[job];
        let candidate = Uuid::new_v4();
        input.candidates.push(Candidate {
            id: candidate,
            unit: input.jobs[job].unit,
            anonymized_at: spec.anonymized,
            retention_until: spec.retention,
        });
        // Creation enters the first stage of the board, or the hired stage.
        let first = if spec.hired_at_creation {
            stages[stages.len() - 2]
        } else {
            stages[0]
        };
        let mut moves = vec![(first, spec.created)];
        let mut later: Vec<_> = spec
            .moves
            .iter()
            .filter(|(_, at)| *at > spec.created)
            .collect();
        later.sort_by_key(|(_, at)| *at);
        later.dedup_by_key(|(_, at)| *at);
        for (pick, at) in later {
            // `usize::MAX` is the hired stage, so hires are common.
            let stage = match *pick {
                usize::MAX => stages[stages.len() - 2],
                pick => stages[pick % stages.len()],
            };
            moves.push((stage, *at));
        }
        input.applications.push(Application {
            id: Uuid::new_v4(),
            job: input.jobs[job].id,
            candidate,
            source: spec.source,
            moves,
        });
        let mut used = std::collections::BTreeSet::new();
        for (purpose, action, notice_version, occurred_at, expires_at) in &spec.consents {
            if used.insert((*purpose, *occurred_at)) {
                input.consents.push(Consent {
                    id: Uuid::new_v4(),
                    candidate,
                    purpose,
                    action,
                    notice_version: *notice_version,
                    occurred_at: *occurred_at,
                    // A talent pool grant always expires.
                    expires_at: (*action == "granted")
                        .then(|| {
                            expires_at.or_else(|| {
                                (*purpose == "talent_pool")
                                    .then(|| "2027-01-01T00:00:00Z".parse().unwrap())
                            })
                        })
                        .flatten(),
                });
            }
        }
        let mut erasure = false;
        for (kind, status, created_at, due_at, completed_at, origin) in &spec.requests {
            // Only an erasure is scheduled, and a candidate has at most one.
            if *kind == "erasure" && std::mem::replace(&mut erasure, true) {
                continue;
            }
            let status = if *status == "scheduled" && *kind != "erasure" {
                "open"
            } else {
                status
            };
            input.requests.push(PrivacyRequest {
                id: Uuid::new_v4(),
                candidate,
                kind,
                status,
                created_at: *created_at,
                due_at: *due_at,
                completed_at: (status == "completed").then_some(*completed_at),
                origin: origin.filter(|_| *kind == "export"),
            });
        }
    }
    if let Some(erasure) = input.requests.iter().find(|r| r.kind == "erasure") {
        let erasure = erasure.id;
        input.object_deletions = history.deletions.iter().map(|at| (erasure, *at)).collect();
    }
    input
}

fn requests(input: &FoldInput) -> Vec<DashboardRequest> {
    let period = Period::resolve(
        Some(FROM.parse().unwrap()),
        Some(TO.parse().unwrap()),
        as_of(),
    )
    .unwrap();
    let mut requests: Vec<DashboardRequest> = Dashboard::ALL
        .into_iter()
        .map(|dashboard| DashboardRequest {
            dashboard,
            units: units(input),
            period,
            job: None,
            feedback_sla_hours: ats_core::analytics::DEFAULT_FEEDBACK_SLA_HOURS,
        })
        .collect();
    requests.extend(input.jobs.iter().map(|job| DashboardRequest {
        dashboard: Dashboard::JobsFunnel,
        units: units(input),
        period,
        job: Some(JobId::from_uuid(job.id)),
        feedback_sla_hours: ats_core::analytics::DEFAULT_FEEDBACK_SLA_HOURS,
    }));
    // One unit alone, so the unit filter is part of what is compared.
    requests.push(DashboardRequest {
        dashboard: Dashboard::Executive,
        units: units(input)[..1].to_vec(),
        period,
        job: None,
        feedback_sla_hours: ats_core::analytics::DEFAULT_FEEDBACK_SLA_HOURS,
    });
    requests
}

/// Spec §10, funnel bounds.
fn assert_funnel_bounds(widgets: &[Widget], applications_received: Option<i64>) {
    let bounded = |value: &str| {
        let value: f64 = value.parse().unwrap();
        (0.0..=100.0).contains(&value)
    };
    for widget in widgets {
        match widget {
            Widget::Funnel { bars, .. } => {
                for pair in bars.windows(2) {
                    assert!(pair[1].reached <= pair[0].reached, "{bars:?}");
                }
                for bar in bars.iter().take(bars.len().saturating_sub(1)) {
                    assert_eq!(bar.passthrough_rate.is_none(), bar.reached == 0, "{bars:?}");
                    if let Some(rate) = bar.passthrough_rate {
                        assert!(bounded(&rate.to_string()), "{bars:?}");
                    }
                }
                if let (Some(received), Some(applied)) = (
                    applications_received,
                    bars.iter()
                        .find(|b| b.key == "applied" && b.stage_id.is_none()),
                ) {
                    assert_eq!(applied.reached, received);
                }
            }
            Widget::Breakdown { rows, .. } => {
                for row in rows {
                    for key in [
                        "passthrough_to_interview",
                        "conversion_rate",
                        "share_of_hires",
                        "on_time_rate",
                    ] {
                        if let Some(MetricValue::Decimal(Some(rate))) = row.values.get(key) {
                            assert!(bounded(&rate.to_string()), "{key} {row:?}");
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

/// Every drillable number, with the request that lists what is behind it.
fn drillable(request: &DashboardRequest, widgets: &[Widget]) -> Vec<(DrilldownRequest, i64)> {
    let ask = |widget: &str, bar: &str, measure: Measure, total: i64| {
        (
            DrilldownRequest {
                filters: request.clone(),
                widget: widget.to_owned(),
                bar: bar.to_owned(),
                measure: Some(measure),
                cursor: None,
                limit: 2,
            },
            total,
        )
    };
    let mut asks = Vec::new();
    for widget in widgets {
        match widget {
            Widget::Funnel { key, bars } => {
                for (i, bar) in bars.iter().enumerate() {
                    asks.push(ask(key, &bar.key, Measure::Reached, bar.reached));
                    if let Some(next) = bars.get(i + 1) {
                        asks.push(ask(key, &bar.key, Measure::MovedOn, next.reached));
                        asks.push(ask(
                            key,
                            &bar.key,
                            Measure::DidNotMoveOn,
                            bar.reached - next.reached,
                        ));
                    }
                }
            }
            Widget::Breakdown {
                key,
                rows,
                drillable: true,
            } => {
                for row in rows {
                    for measure in [
                        Measure::Applications,
                        Measure::ReachedInterview,
                        Measure::Hires,
                    ] {
                        let listed = match (key.as_str(), measure) {
                            ("jobs", Measure::ReachedInterview) => false,
                            ("hires_by_source", m) => m == Measure::Hires,
                            _ => true,
                        };
                        if let (true, Some(MetricValue::Count(total))) =
                            (listed, row.values.get(measure.as_str()))
                        {
                            asks.push(ask(key, &row.key, measure, *total));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    asks
}

#[test]
fn postgres_matches_the_reference_fold() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (database, pool) = runtime.block_on(database());
    let mut runner = TestRunner::new(Config {
        cases: 160,
        ..Config::default()
    });
    runner
        .run(&history(), |history| {
            let input = build(&history);
            runtime.block_on(async {
                let scope = seed(&pool, &input).await.unwrap();
                let mut snapshot = snapshot_at(&pool, &scope, as_of()).await.unwrap();
                for request in requests(&input) {
                    let expected = fold(&input, &request, as_of());
                    let before = snapshot.statements();
                    let actual = dashboard(&mut snapshot, &request).await.unwrap();
                    prop_assert_eq!(&actual, &expected, "{:?}", request);
                    prop_assert!(
                        snapshot.statements() - before <= actual.len() as u32,
                        "one statement per widget"
                    );
                    let received = actual.iter().find_map(|w| match w {
                        Widget::Kpi {
                            key,
                            value: MetricValue::Count(n),
                            ..
                        } if key == "applications_received" => Some(*n),
                        _ => None,
                    });
                    assert_funnel_bounds(&actual, received);
                }
                snapshot.finish().await.unwrap();
                Ok(())
            })
        })
        .unwrap();
    runtime.block_on(pool.close());
    drop(database);
}

/// Spec §7.9: the list behind a number holds exactly that many applications, over every
/// drillable widget, bar, and measure, paged two at a time.
#[test]
fn every_drilldown_lists_as_many_applications_as_its_number() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (database, pool) = runtime.block_on(database());
    let mut runner = TestRunner::new(Config {
        cases: 8,
        ..Config::default()
    });
    runner
        .run(&history(), |history| {
            let input = build(&history);
            runtime.block_on(async {
                let scope = seed(&pool, &input).await.unwrap();
                let mut snapshot = snapshot_at(&pool, &scope, as_of()).await.unwrap();
                for request in requests(&input) {
                    let widgets = dashboard(&mut snapshot, &request).await.unwrap();
                    for (mut ask, total) in drillable(&request, &widgets) {
                        let mut seen = std::collections::BTreeSet::new();
                        let mut previous = None;
                        loop {
                            let before = snapshot.statements();
                            let page = drilldown(&mut snapshot, &ask).await.unwrap();
                            // The bar with its page, and the stages of a job's funnel.
                            prop_assert!(snapshot.statements() - before <= 2, "{:?}", &ask);
                            prop_assert_eq!(page.total, total, "{:?}", &ask);
                            for item in &page.items {
                                let key = (item.event_at, item.application_id);
                                prop_assert!(previous < Some(key), "ordered: {:?}", &ask);
                                previous = Some(key);
                                seen.insert(item.application_id);
                            }
                            match page.next_cursor {
                                Some(next) => ask.cursor = decode_cursor(&next),
                                None => break,
                            }
                        }
                        prop_assert_eq!(seen.len() as i64, total, "{:?}", &ask);

                        // A page past the end has no items and still has the number.
                        ask.cursor = Some(Cursor {
                            entered_at: "9999-01-01T00:00:00Z".parse().unwrap(),
                            application: Uuid::max(),
                        });
                        let past = drilldown(&mut snapshot, &ask).await.unwrap();
                        prop_assert_eq!(past.total, total, "{:?}", &ask);
                        prop_assert!(past.items.is_empty() && past.next_cursor.is_none());
                    }
                }
                snapshot.finish().await.unwrap();
                Ok(())
            })
        })
        .unwrap();
    runtime.block_on(pool.close());
    drop(database);
}
