//! PostgreSQL against `ReferenceNaiveAnalyticsFold` over generated histories, and the funnel
//! bounds (analytics spec §10).

use std::collections::BTreeMap;

use ats_core::analytics::reference::{
    Application, Approval, Candidate, Consent, Event, FoldInput, Job, Link, Offer, Opening,
    PrivacyRequest, Stage, fold, seed, snapshot_at, units,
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
    detail: Option<&'static str>,
    offers: Vec<OfferSpec>,
    links: Vec<LinkSpec>,
}

/// An offer: its last state and the times it could have, from which `offers` keeps those the
/// state has.
#[derive(Debug, Clone)]
struct OfferSpec {
    /// `draft`, `pending_approver`, `approved`, `sent_to_candidate`, `accepted`, `declined`, or
    /// `withdrawn`.
    status: &'static str,
    /// Created, submitted, approved, sent, expiring, answered, withdrawn.
    times: [Timestamp; 7],
    reason: Option<&'static str>,
    /// A revision that was approved and then edited or left.
    earlier: Option<(bool, Timestamp)>,
    /// A withdrawn offer was sent, or only approved.
    sent: bool,
}

#[derive(Debug, Clone)]
struct LinkSpec {
    status: &'static str,
    created: Timestamp,
    expires: Timestamp,
    /// Booked at, end of the slot, and the cancellation of each booking.
    bookings: Vec<(Timestamp, Timestamp, &'static str, Timestamp)>,
}

fn offer_spec() -> impl Strategy<Value = OfferSpec> {
    (
        prop_oneof![
            1 => Just("draft"),
            1 => Just("pending_approver"),
            1 => Just("approved"),
            2 => Just("sent_to_candidate"),
            2 => Just("accepted"),
            2 => Just("declined"),
            1 => Just("withdrawn"),
        ],
        proptest::array::uniform7(time()),
        proptest::option::of(prop_oneof![Just("compensation"), Just("personal")]),
        proptest::option::weighted(0.3, (any::<bool>(), time())),
        any::<bool>(),
    )
        .prop_map(|(status, times, reason, earlier, sent)| OfferSpec {
            status,
            times,
            reason,
            earlier,
            sent,
        })
}

fn link_spec() -> impl Strategy<Value = LinkSpec> {
    let booking = (
        time(),
        time(),
        prop_oneof![
            Just("candidate"),
            Just("rescheduled"),
            Just("staff"),
            Just("candidate_erased")
        ],
        time(),
    );
    (
        prop_oneof![
            Just("open"),
            Just("booked"),
            Just("cancelled"),
            Just("expired"),
            Just("completed")
        ],
        time(),
        time(),
        proptest::collection::vec(booking, 0..3),
    )
        .prop_map(|(status, created, expires, bookings)| LinkSpec {
            status,
            created,
            expires,
            bookings,
        })
}

/// The offers of the last application: every one but the last has ended.
fn offers(input: &mut FoldInput, specs: &[OfferSpec]) {
    let application = input.applications.last().expect("an application");
    let (application, job) = (application.id, application.job);
    for (i, spec) in specs.iter().enumerate() {
        let status = match spec.status {
            "declined" | "withdrawn" => spec.status,
            _ if i + 1 < specs.len() => "withdrawn",
            status => status,
        };
        let [
            created,
            submitted,
            approved,
            sent,
            expires,
            answered,
            withdrawn,
        ] = spec.times;
        let was_sent = matches!(status, "sent_to_candidate" | "accepted" | "declined")
            || (status == "withdrawn" && spec.sent);
        let approved = (was_sent || status == "approved").then_some(approved);
        let mut approvals = Vec::new();
        if let Some((fully, at)) = spec.earlier {
            let decision = if fully { "approved" } else { "superseded" };
            approvals.push((1, Some(decision), Some(at)));
        }
        if let Some(at) = approved {
            approvals.push((2, Some("approved"), Some(at)));
        }
        let opening = Uuid::new_v4();
        input.openings.push(Opening {
            id: opening,
            job,
            status: "cancelled",
            created_at: created,
            filled_at: None,
        });
        input.offers.push(Offer {
            id: Uuid::new_v4(),
            application,
            opening,
            status,
            created_at: created,
            submitted_at: (status != "draft").then_some(submitted),
            approved_at: approved,
            approvals,
            sent_at: was_sent.then_some(sent),
            expires_at: was_sent.then_some(expires),
            answered_at: matches!(status, "accepted" | "declined").then_some(answered),
            withdrawn_at: (status == "withdrawn").then_some(withdrawn),
            decline_reason: spec.reason.filter(|_| status == "declined"),
        });
    }
}

/// The links of the last application: one at most is live, and only its last booking.
fn interviews(input: &mut FoldInput, specs: &[LinkSpec]) {
    let application = input.applications.last().expect("an application").id;
    let grid = |at: Timestamp| {
        Timestamp::from_second(at.as_second().div_euclid(900) * 900).expect("a time on the grid")
    };
    for (i, spec) in specs.iter().enumerate() {
        let id = Uuid::new_v4();
        let status = match spec.status {
            "open" | "booked" if i > 0 => "completed",
            status => status,
        };
        input.links.push(Link {
            id,
            application,
            status,
            created_at: spec.created,
            expires_at: spec.expires,
        });
        for (j, (booked_at, ends_at, reason, cancelled_at)) in spec.bookings.iter().enumerate() {
            let last = j + 1 == spec.bookings.len();
            let kept = last && !matches!(status, "cancelled" | "open");
            input.events.push(Event {
                link: id,
                booked_at: *booked_at,
                ends_at: grid(*ends_at),
                cancelled: (!kept).then_some((*reason, *cancelled_at)),
            });
        }
    }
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
        (
            proptest::option::of(prop_oneof![Just("indeed"), Just("linkedin"), Just("a-1")]),
            proptest::collection::vec(offer_spec(), 0..3),
            proptest::collection::vec(link_spec(), 0..3),
        ),
    )
        .prop_map(
            |(
                (job, source, created, moves, hired_at_creation),
                anonymized,
                retention,
                consents,
                requests,
                (detail, offers, links),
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
                    detail,
                    offers,
                    links,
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
                id: Uuid::new_v4(),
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
            detail: spec.detail.filter(|_| spec.source == "job_board"),
            moves,
        });
        offers(&mut input, &spec.offers);
        interviews(&mut input, &spec.links);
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
    requests.extend([1, 336].map(|hours| DashboardRequest {
        dashboard: Dashboard::Interviews,
        units: units(input),
        period,
        job: None,
        feedback_sla_hours: hours,
    }));
    requests.extend(
        [Dashboard::Offers, Dashboard::Sourcing].map(|dashboard| DashboardRequest {
            dashboard,
            units: units(input)[..1].to_vec(),
            period,
            job: None,
            feedback_sla_hours: ats_core::analytics::DEFAULT_FEEDBACK_SLA_HOURS,
        }),
    );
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
                                // The offer funnel lists offers.
                                let row = item.offer_id.unwrap_or(item.application_id);
                                let key = (item.event_at, row);
                                prop_assert!(previous < Some(key), "ordered: {:?}", &ask);
                                previous = Some(key);
                                seen.insert(row);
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

fn kpi<'a>(widgets: &'a [Widget], wanted: &str) -> (&'a MetricValue, Option<i64>, Option<i64>) {
    widgets
        .iter()
        .find_map(|widget| match widget {
            Widget::Kpi {
                key,
                value,
                numerator,
                denominator,
                ..
            } if key == wanted => Some((value, *numerator, *denominator)),
            _ => None,
        })
        .unwrap()
}

fn outcome(widgets: &[Widget], row: &str) -> i64 {
    let rows = widgets
        .iter()
        .find_map(|widget| match widget {
            Widget::Breakdown { key, rows, .. } if key == "offer_outcomes" => Some(rows),
            _ => None,
        })
        .unwrap();
    match rows.iter().find(|r| r.key == row).unwrap().values["offers"] {
        MetricValue::Count(n) => n,
        _ => panic!("a count"),
    }
}

/// One application with one offer sent on 2 March that expires at noon on 9 March.
fn one_offer(status: &'static str) -> FoldInput {
    let at = |text: &str| text.parse::<Timestamp>().unwrap();
    let (unit, job, stage, candidate, application, opening) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let created = at("2026-03-02T00:00:00Z");
    FoldInput {
        units: vec![unit],
        jobs: vec![Job {
            id: job,
            unit,
            title: "Engineer".to_owned(),
            status: "open",
            opened_at: Some(created),
        }],
        stages: vec![Stage {
            id: stage,
            job,
            category: "active",
            default_key: Some("offer"),
            name: None,
            position: "b".to_owned(),
            archived: false,
        }],
        candidates: vec![Candidate {
            id: candidate,
            unit,
            anonymized_at: None,
            retention_until: at("2028-01-01T00:00:00Z"),
        }],
        applications: vec![Application {
            id: application,
            job,
            candidate,
            source: "staff",
            detail: None,
            moves: vec![(stage, created)],
        }],
        openings: vec![Opening {
            id: opening,
            job,
            status: "open",
            created_at: created,
            filled_at: None,
        }],
        offers: vec![Offer {
            id: Uuid::new_v4(),
            application,
            opening,
            status,
            created_at: created,
            submitted_at: Some(created),
            approved_at: Some(created),
            approvals: vec![(1, Some("approved"), Some(created))],
            sent_at: Some(created),
            expires_at: Some(at("2026-03-09T12:00:00Z")),
            answered_at: None,
            withdrawn_at: (status == "withdrawn").then(|| at("2026-03-03T00:00:00Z")),
            decline_reason: None,
        }],
        ..FoldInput::default()
    }
}

/// Spec §6.6: expiry is derived at `as_of`; a resend revives, a withdrawal is no answer.
#[tokio::test]
async fn an_offer_expires_at_expires_at_and_a_resend_revives_it() {
    let (database, pool) = database().await;
    let at = |text: &str| text.parse::<Timestamp>().unwrap();
    let march = |as_of: Timestamp| {
        Period::resolve(
            Some(FROM.parse().unwrap()),
            Some(TO.parse().unwrap()),
            as_of,
        )
        .unwrap()
    };
    let read = async |input: &FoldInput, scope: &ats_core::tenancy::TenantScope, now: &str| {
        let mut snapshot = snapshot_at(&pool, scope, at(now)).await.unwrap();
        let request = DashboardRequest {
            dashboard: Dashboard::Offers,
            units: units(input),
            period: march(as_of()),
            job: None,
            feedback_sla_hours: ats_core::analytics::DEFAULT_FEEDBACK_SLA_HOURS,
        };
        let widgets = dashboard(&mut snapshot, &request).await.unwrap();
        snapshot.finish().await.unwrap();
        widgets
    };

    let input = one_offer("sent_to_candidate");
    let scope = seed(&pool, &input).await.unwrap();
    let before = read(&input, &scope, "2026-03-09T11:59:59.999999Z").await;
    assert_eq!(outcome(&before, "expired"), 0);
    assert_eq!(
        kpi(&before, "offer_acceptance_rate"),
        (&MetricValue::Decimal(None), Some(0), Some(0))
    );
    for now in ["2026-03-09T12:00:00Z", "2026-03-09T12:00:00.000001Z"] {
        let after = read(&input, &scope, now).await;
        assert_eq!(outcome(&after, "expired"), 1, "{now}");
        assert_eq!(
            kpi(&after, "offer_acceptance_rate"),
            (&MetricValue::Decimal("0.00".parse().ok()), Some(0), Some(1))
        );
    }

    // A resend gives the offer a new expiry in the future.
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(scope.organization_id().to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let resent =
        sqlx::query("UPDATE job_offers SET expires_at = '2026-03-20T00:00:00Z' WHERE id = $1")
            .bind(input.offers[0].id)
            .execute(&mut *tx)
            .await
            .unwrap();
    assert_eq!(resent.rows_affected(), 1);
    tx.commit().await.unwrap();
    let revived = read(&input, &scope, "2026-03-10T00:00:00Z").await;
    assert_eq!(outcome(&revived, "expired"), 0);

    let input = one_offer("withdrawn");
    let scope = seed(&pool, &input).await.unwrap();
    let withdrawn = read(&input, &scope, "2026-03-10T00:00:00Z").await;
    assert_eq!(outcome(&withdrawn, "withdrawn"), 1);
    assert_eq!(outcome(&withdrawn, "expired"), 0);
    assert_eq!(kpi(&withdrawn, "offer_acceptance_rate").2, Some(0));

    pool.close().await;
    drop(database);
}

/// Two offers of one application with one `created_at`: the offer ID is the tie-break of the
/// order and of the cursor, so a page break between them loses neither.
#[tokio::test]
async fn the_offer_funnel_pages_two_offers_of_one_application() {
    let (database, pool) = database().await;
    let mut input = one_offer("sent_to_candidate");
    let opening = Uuid::new_v4();
    input.openings.push(Opening {
        id: opening,
        ..input.openings[0].clone()
    });
    input.offers.push(Offer {
        id: Uuid::new_v4(),
        opening,
        status: "declined",
        answered_at: Some(input.offers[0].created_at),
        ..input.offers[0].clone()
    });
    let scope = seed(&pool, &input).await.unwrap();
    let mut snapshot = snapshot_at(&pool, &scope, as_of()).await.unwrap();
    let mut ask = DrilldownRequest {
        filters: DashboardRequest {
            dashboard: Dashboard::Offers,
            units: units(&input),
            period: Period::resolve(
                Some(FROM.parse().unwrap()),
                Some(TO.parse().unwrap()),
                as_of(),
            )
            .unwrap(),
            job: None,
            feedback_sla_hours: ats_core::analytics::DEFAULT_FEEDBACK_SLA_HOURS,
        },
        widget: "offer_funnel".to_owned(),
        bar: "created".to_owned(),
        measure: None,
        cursor: None,
        limit: 1,
    };
    let mut listed = Vec::new();
    loop {
        let page = drilldown(&mut snapshot, &ask).await.unwrap();
        assert_eq!(page.total, 2);
        listed.extend(page.items.iter().map(|item| item.offer_id.unwrap()));
        match page.next_cursor {
            Some(next) => ask.cursor = decode_cursor(&next),
            None => break,
        }
    }
    let mut offers: Vec<Uuid> = input.offers.iter().map(|offer| offer.id).collect();
    offers.sort_unstable();
    assert_eq!(listed, offers);
    snapshot.finish().await.unwrap();
    pool.close().await;
    drop(database);
}
