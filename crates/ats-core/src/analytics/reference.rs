//! `ReferenceNaiveAnalyticsFold` (spec §10; ADR 0021 A2): every metric of the dashboards as a
//! plain fold over typed rows, and the seeding that writes the same rows to PostgreSQL.
//!
//! The fold shares with the queries only [`Decimal2::from_ratio`] (whose SQL twin is
//! `veytor_round2`, compared by its own test) and the calendar of the weekly series.

use std::collections::{BTreeMap, BTreeSet};

use jiff::{Timestamp, ToSpan};
use sqlx::PgPool;
use uuid::Uuid;

use super::dashboards::{ORGANIZATION_BARS, weeks};
use super::{
    AnalyticsSnapshot, BreakdownRow, Dashboard, DashboardRequest, Decimal2, FunnelBar, MeasureUnit,
    MetricValue, SeriesPoint, Widget,
};
use crate::db::DbError;
use crate::ids::{BusinessUnitId, OrganizationId};
use crate::tenancy::{SystemTx, TenantScope};

/// A country no pack serves, so the minimum notice versions the seeding writes for it change no
/// other test's data.
pub const TEST_COUNTRY: &str = "XA";

#[derive(Debug, Clone)]
pub struct Job {
    pub id: Uuid,
    pub unit: Uuid,
    pub title: String,
    pub status: &'static str,
    pub opened_at: Option<Timestamp>,
}

#[derive(Debug, Clone)]
pub struct Stage {
    pub id: Uuid,
    pub job: Uuid,
    pub category: &'static str,
    pub default_key: Option<&'static str>,
    pub name: Option<String>,
    pub position: String,
    pub archived: bool,
}

#[derive(Debug, Clone)]
pub struct Candidate {
    pub id: Uuid,
    pub unit: Uuid,
    pub anonymized_at: Option<Timestamp>,
    pub retention_until: Timestamp,
}

#[derive(Debug, Clone)]
pub struct Application {
    pub id: Uuid,
    pub job: Uuid,
    pub candidate: Uuid,
    pub source: &'static str,
    /// The job board of a `job_board` application.
    pub detail: Option<&'static str>,
    /// The stages entered with their times, in time order; the first is the creation.
    pub moves: Vec<(Uuid, Timestamp)>,
}

#[derive(Debug, Clone)]
pub struct Opening {
    pub id: Uuid,
    pub job: Uuid,
    /// `open`, `filled`, or `cancelled`.
    pub status: &'static str,
    pub created_at: Timestamp,
    /// Set exactly when `status` is `filled`.
    pub filled_at: Option<Timestamp>,
}

#[derive(Debug, Clone)]
pub struct Approval {
    pub job: Uuid,
    pub decision: &'static str,
    pub decided_at: Timestamp,
}

#[derive(Debug, Clone)]
pub struct Consent {
    pub id: Uuid,
    pub candidate: Uuid,
    pub purpose: &'static str,
    pub action: &'static str,
    pub notice_version: i32,
    pub occurred_at: Timestamp,
    pub expires_at: Option<Timestamp>,
}

#[derive(Debug, Clone)]
pub struct PrivacyRequest {
    pub id: Uuid,
    pub candidate: Uuid,
    pub kind: &'static str,
    pub status: &'static str,
    pub created_at: Timestamp,
    pub due_at: Timestamp,
    pub completed_at: Option<Timestamp>,
    pub origin: Option<&'static str>,
}

/// An offer with the history of its approvals.
#[derive(Debug, Clone)]
pub struct Offer {
    pub id: Uuid,
    pub application: Uuid,
    /// The opening it holds, one of [`FoldInput::openings`] of the job.
    pub opening: Uuid,
    pub status: &'static str,
    pub created_at: Timestamp,
    pub submitted_at: Option<Timestamp>,
    pub approved_at: Option<Timestamp>,
    /// `(revision, decision, decided_at)` of each approver's row.
    pub approvals: Vec<(i32, Option<&'static str>, Option<Timestamp>)>,
    pub sent_at: Option<Timestamp>,
    pub expires_at: Option<Timestamp>,
    pub answered_at: Option<Timestamp>,
    pub withdrawn_at: Option<Timestamp>,
    pub decline_reason: Option<&'static str>,
}

#[derive(Debug, Clone)]
pub struct Link {
    pub id: Uuid,
    pub application: Uuid,
    pub status: &'static str,
    pub created_at: Timestamp,
    pub expires_at: Timestamp,
}

#[derive(Debug, Clone)]
pub struct Event {
    pub link: Uuid,
    pub booked_at: Timestamp,
    /// On the 15-minute grid.
    pub ends_at: Timestamp,
    /// Set exactly when the event is cancelled.
    pub cancelled: Option<(&'static str, Timestamp)>,
}

/// The status and the times of a scorecard: all that analytics reads of one. [`seed`] does not
/// write these; only the scorecard tests may write that table.
#[derive(Debug, Clone)]
pub struct Scorecard {
    pub application: Uuid,
    pub requested_at: Timestamp,
    pub submitted_at: Option<Timestamp>,
}

/// The rows of one organization.
#[derive(Debug, Clone, Default)]
pub struct FoldInput {
    pub units: Vec<Uuid>,
    pub jobs: Vec<Job>,
    pub stages: Vec<Stage>,
    pub candidates: Vec<Candidate>,
    pub applications: Vec<Application>,
    pub openings: Vec<Opening>,
    pub approvals: Vec<Approval>,
    pub offers: Vec<Offer>,
    pub links: Vec<Link>,
    pub events: Vec<Event>,
    pub scorecards: Vec<Scorecard>,
    pub consents: Vec<Consent>,
    pub requests: Vec<PrivacyRequest>,
    /// The due times of pending object deletions, each with the erasure request that wrote it.
    pub object_deletions: Vec<(Uuid, Timestamp)>,
    /// The minimum notice version of a purpose in [`TEST_COUNTRY`].
    pub minimum_notice: BTreeMap<&'static str, i32>,
}

const PURPOSES: [&str; 3] = ["ai_scoring", "interview_recording", "talent_pool"];
const KINDS: [&str; 4] = ["export", "erasure", "human_review", "dispute"];
const DEFAULT_KEYS: [&str; 4] = ["applied", "screening", "interview", "offer"];

fn seconds(from: Timestamp, to: Timestamp) -> i128 {
    i128::from(to.as_microsecond() - from.as_microsecond()).div_euclid(1_000_000)
}

fn rate(numerator: i64, denominator: i64) -> Option<Decimal2> {
    Decimal2::from_ratio(i128::from(numerator) * 100, i128::from(denominator))
}

fn median(mut values: Vec<i128>, unit: i128) -> Option<Decimal2> {
    values.sort_unstable();
    let n = values.len();
    if n == 0 {
        return None;
    }
    Decimal2::from_ratio(values[(n - 1) / 2] + values[n / 2], 2 * unit)
}

fn duration(key: &str, unit: MeasureUnit, values: Vec<i128>) -> Widget {
    let size = if unit == MeasureUnit::Hours {
        3_600
    } else {
        86_400
    };
    let count = values.len() as i64;
    let mean = Decimal2::from_ratio(values.iter().sum(), i128::from(count) * size);
    Widget::Duration {
        key: key.to_owned(),
        unit,
        median: median(values, size),
        mean,
        count,
    }
}

fn percent(key: &str, numerator: usize, denominator: usize) -> Widget {
    Widget::Kpi {
        key: key.to_owned(),
        value: MetricValue::Decimal(rate(numerator as i64, denominator as i64)),
        unit: MeasureUnit::Percent,
        numerator: Some(numerator as i64),
        denominator: Some(denominator as i64),
    }
}

fn breakdown(key: &str, rows: Vec<BreakdownRow>, drillable: bool) -> Widget {
    Widget::Breakdown {
        key: key.to_owned(),
        rows,
        drillable,
    }
}

fn kpi(key: &str, value: usize) -> Widget {
    Widget::Kpi {
        key: key.to_owned(),
        value: MetricValue::Count(value as i64),
        unit: MeasureUnit::Count,
        numerator: None,
        denominator: None,
    }
}

fn row(key: &str, label: Option<String>, values: Vec<(&str, MetricValue)>) -> BreakdownRow {
    BreakdownRow {
        key: key.to_owned(),
        label,
        values: values
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect(),
    }
}

fn count(value: usize) -> MetricValue {
    MetricValue::Count(value as i64)
}

/// The columns of a row of `sources` and of `job_boards`.
fn source_values(of_row: &[&Progress], all_hires: i64) -> Vec<(&'static str, MetricValue)> {
    let applications = of_row.len() as i64;
    let interview = of_row.iter().filter(|p| p.rank >= Some(3)).count();
    let hires = of_row.iter().filter(|p| p.hired).count();
    vec![
        ("applications", MetricValue::Count(applications)),
        ("reached_interview", count(interview)),
        ("hires", count(hires)),
        (
            "conversion_rate",
            MetricValue::Decimal(rate(hires as i64, applications)),
        ),
        (
            "share_of_hires",
            MetricValue::Decimal(rate(hires as i64, all_hires)),
        ),
    ]
}

/// What one application of the cohort reached.
struct Progress<'a> {
    application: &'a Application,
    created_at: Timestamp,
    hired: bool,
    furthest: Option<String>,
    rank: Option<usize>,
}

struct Fold<'a> {
    input: &'a FoldInput,
    units: BTreeSet<Uuid>,
    from: Timestamp,
    end: Timestamp,
    as_of: Timestamp,
}

impl<'a> Fold<'a> {
    fn job(&self, id: Uuid) -> &'a Job {
        self.input
            .jobs
            .iter()
            .find(|job| job.id == id)
            .expect("the job of a row")
    }

    fn stage(&self, id: Uuid) -> &'a Stage {
        self.input
            .stages
            .iter()
            .find(|stage| stage.id == id)
            .expect("the stage of a move")
    }

    fn candidate(&self, id: Uuid) -> &'a Candidate {
        self.input
            .candidates
            .iter()
            .find(|candidate| candidate.id == id)
            .expect("the candidate of a row")
    }

    fn included(&self, job: Uuid) -> bool {
        self.units.contains(&self.job(job).unit)
    }

    fn in_period(&self, at: Timestamp) -> bool {
        at >= self.from && at < self.end && at <= self.as_of
    }

    /// The default stage key a stage counts as, `applied` 1 to `hired` 5 (spec §6.5).
    fn rank(&self, stage: &Stage) -> Option<usize> {
        let key_rank = |key: &str| DEFAULT_KEYS.iter().position(|k| *k == key).map(|i| i + 1);
        match stage.category {
            "hired" => Some(5),
            "active" => Some(
                self.input
                    .stages
                    .iter()
                    .filter(|d| {
                        d.job == stage.job && d.category == "active" && d.position <= stage.position
                    })
                    .filter_map(|d| {
                        let rank = key_rank(d.default_key?)?;
                        Some((d.id == stage.id, d.position.clone(), rank))
                    })
                    .max()
                    .map_or(1, |(_, _, rank)| rank),
            ),
            _ => None,
        }
    }

    fn cohort(&self, job: Option<Uuid>) -> Vec<Progress<'a>> {
        self.input
            .applications
            .iter()
            .filter(|a| self.included(a.job) && job.is_none_or(|job| job == a.job))
            .filter_map(|application| {
                let created_at = application.moves.first()?.1;
                if !self.in_period(created_at) {
                    return None;
                }
                let entered: Vec<&Stage> = application
                    .moves
                    .iter()
                    .filter(|(_, at)| *at >= self.from && *at <= self.as_of)
                    .map(|(stage, _)| self.stage(*stage))
                    .collect();
                Some(Progress {
                    application,
                    created_at,
                    hired: entered.iter().any(|s| s.category == "hired"),
                    furthest: entered
                        .iter()
                        .filter(|s| s.category == "active")
                        .map(|s| s.position.clone())
                        .max(),
                    rank: entered.iter().filter_map(|s| self.rank(s)).max(),
                })
            })
            .collect()
    }

    /// The applications whose first hire is in the period, with that time.
    fn hires(&self) -> Vec<(&'a Application, Timestamp)> {
        self.input
            .applications
            .iter()
            .filter(|a| self.included(a.job))
            .filter_map(|application| {
                let hired_at = application
                    .moves
                    .iter()
                    .filter(|(stage, at)| {
                        self.stage(*stage).category == "hired"
                            && *at < self.end
                            && *at <= self.as_of
                    })
                    .map(|(_, at)| *at)
                    .min()?;
                (hired_at >= self.from).then_some((application, hired_at))
            })
            .collect()
    }

    fn fill_seconds(&self, job: Option<Uuid>) -> Vec<i128> {
        self.input
            .openings
            .iter()
            .filter(|o| self.included(o.job) && job.is_none_or(|job| job == o.job))
            .filter(|o| o.status == "filled")
            .filter_map(|o| {
                let filled_at = o.filled_at.filter(|at| self.in_period(*at))?;
                let approved = self
                    .input
                    .approvals
                    .iter()
                    .filter(|a| a.job == o.job && a.decision == "approved")
                    .map(|a| a.decided_at)
                    .min()
                    .or(self.job(o.job).opened_at);
                let start = approved.map_or(o.created_at, |at| at.max(o.created_at));
                Some(seconds(start, filled_at))
            })
            .collect()
    }

    fn organization_funnel(&self) -> Widget {
        let cohort = self.cohort(None);
        let reached: Vec<i64> = (1..=5)
            .map(|k| cohort.iter().filter(|p| p.rank >= Some(k)).count() as i64)
            .collect();
        Widget::Funnel {
            key: "funnel".to_owned(),
            bars: ORGANIZATION_BARS
                .iter()
                .enumerate()
                .map(|(i, key)| FunnelBar {
                    key: (*key).to_owned(),
                    stage_id: None,
                    label: None,
                    reached: reached[i],
                    passthrough_rate: reached.get(i + 1).and_then(|next| rate(*next, reached[i])),
                })
                .collect(),
        }
    }

    fn job_funnel(&self, job: Uuid) -> Widget {
        let cohort = self.cohort(Some(job));
        let mut stages: Vec<&Stage> = self
            .input
            .stages
            .iter()
            .filter(|s| s.job == job)
            .filter(|s| s.category == "hired" || (s.category == "active" && !s.archived))
            .collect();
        stages.sort_by_key(|s| (s.category == "hired", s.position.clone()));
        let reached: Vec<i64> = stages
            .iter()
            .map(|s| {
                cohort
                    .iter()
                    .filter(|p| {
                        p.hired
                            || (s.category == "active"
                                && p.furthest.as_ref().is_some_and(|f| *f >= s.position))
                    })
                    .count() as i64
            })
            .collect();
        Widget::Funnel {
            key: "funnel".to_owned(),
            bars: stages
                .iter()
                .enumerate()
                .map(|(i, s)| FunnelBar {
                    key: s
                        .default_key
                        .map_or_else(|| s.id.to_string(), str::to_owned),
                    stage_id: Some(s.id),
                    label: s.name.clone(),
                    reached: reached[i],
                    passthrough_rate: reached.get(i + 1).and_then(|next| rate(*next, reached[i])),
                })
                .collect(),
        }
    }

    fn weekly(&self, request: &DashboardRequest, key: &str, times: Vec<Timestamp>) -> Widget {
        Widget::Series {
            key: key.to_owned(),
            unit: MeasureUnit::Count,
            points: weeks(request.period)
                .map(|(monday, partial)| {
                    let start = monday
                        .to_zoned(jiff::tz::TimeZone::UTC)
                        .expect("midnight UTC")
                        .timestamp();
                    let value = times
                        .iter()
                        .filter(|at| **at >= start && **at < start + (7 * 24).hours())
                        .count() as i64;
                    SeriesPoint {
                        week_start: monday.to_string(),
                        partial,
                        value,
                    }
                })
                .collect(),
        }
    }

    fn executive(&self, request: &DashboardRequest) -> Vec<Widget> {
        let open_jobs = self
            .input
            .jobs
            .iter()
            .filter(|j| j.status == "open" && self.units.contains(&j.unit))
            .count();
        let cohort = self.cohort(None);
        let hires = self.hires();
        vec![
            kpi("open_jobs", open_jobs),
            kpi("applications_received", cohort.len()),
            kpi("hires", hires.len()),
            duration(
                "time_to_hire",
                MeasureUnit::Days,
                hires
                    .iter()
                    .map(|(a, at)| seconds(a.moves[0].1, *at))
                    .collect(),
            ),
            duration("time_to_fill", MeasureUnit::Days, self.fill_seconds(None)),
            self.acceptance_rate(),
            self.organization_funnel(),
            self.weekly(
                request,
                "applications_per_week",
                cohort.iter().map(|p| p.created_at).collect(),
            ),
            self.weekly(
                request,
                "hires_per_week",
                hires.iter().map(|(_, at)| *at).collect(),
            ),
        ]
    }

    fn jobs_funnel(&self, job: Option<Uuid>) -> Vec<Widget> {
        let funnel = match job {
            Some(job) => self.job_funnel(job),
            None => self.organization_funnel(),
        };
        let cohort = self.cohort(None);
        let mut rows: Vec<(usize, &str, Uuid, BreakdownRow)> = self
            .input
            .jobs
            .iter()
            .filter(|j| self.units.contains(&j.unit))
            .filter_map(|j| {
                let of_job: Vec<&Progress> = cohort
                    .iter()
                    .filter(|p| p.application.job == j.id)
                    .collect();
                if j.status != "open" && of_job.is_empty() {
                    return None;
                }
                let interview = of_job.iter().filter(|p| p.rank >= Some(3)).count();
                let open = self
                    .input
                    .openings
                    .iter()
                    .filter(|o| o.job == j.id && o.status == "open")
                    .count();
                let values = vec![
                    ("status", MetricValue::Text(j.status.to_owned())),
                    ("applications", count(of_job.len())),
                    ("hires", count(of_job.iter().filter(|p| p.hired).count())),
                    (
                        "passthrough_to_interview",
                        MetricValue::Decimal(rate(interview as i64, of_job.len() as i64)),
                    ),
                    (
                        "time_to_fill",
                        MetricValue::Decimal(median(self.fill_seconds(Some(j.id)), 86_400)),
                    ),
                    ("open_openings", count(open)),
                ];
                Some((
                    of_job.len(),
                    j.title.as_str(),
                    j.id,
                    row(&j.id.to_string(), Some(j.title.clone()), values),
                ))
            })
            .collect();
        rows.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)).then(a.2.cmp(&b.2)));
        rows.truncate(500);
        vec![
            funnel,
            Widget::Breakdown {
                key: "jobs".to_owned(),
                rows: rows.into_iter().map(|r| r.3).collect(),
                drillable: true,
            },
        ]
    }

    fn sourcing(&self) -> Vec<Widget> {
        let cohort = self.cohort(None);
        let all_hires = cohort.iter().filter(|p| p.hired).count() as i64;
        let sources: BTreeSet<&str> = cohort.iter().map(|p| p.application.source).collect();
        let mut rows = Vec::new();
        let mut by_source = Vec::new();
        for source in sources {
            let of_source: Vec<&Progress> = cohort
                .iter()
                .filter(|p| p.application.source == source)
                .collect();
            let hires = of_source.iter().filter(|p| p.hired).count();
            by_source.push(row(source, None, vec![("hires", count(hires))]));
            rows.push(row(source, None, source_values(&of_source, all_hires)));
        }
        let boards: BTreeSet<(bool, Option<&str>)> = cohort
            .iter()
            .filter(|p| p.application.source == "job_board")
            .map(|p| (p.application.detail.is_none(), p.application.detail))
            .collect();
        let boards = boards
            .into_iter()
            .map(|(_, board)| {
                let of_board: Vec<&Progress> = cohort
                    .iter()
                    .filter(|p| {
                        p.application.source == "job_board" && p.application.detail == board
                    })
                    .collect();
                row(
                    board.unwrap_or("(unknown)"),
                    board.map(str::to_owned),
                    source_values(&of_board, all_hires),
                )
            })
            .collect();
        vec![
            breakdown("sources", rows, true),
            breakdown("hires_by_source", by_source, true),
            breakdown("job_boards", boards, true),
        ]
    }

    fn application(&self, id: Uuid) -> &'a Application {
        self.input
            .applications
            .iter()
            .find(|application| application.id == id)
            .expect("the application of a row")
    }

    fn offers(&self) -> impl Iterator<Item = &'a Offer> {
        self.input
            .offers
            .iter()
            .filter(|offer| self.included(self.application(offer.application).job))
    }

    fn during(&self, at: Option<Timestamp>) -> Option<Timestamp> {
        at.filter(|at| self.in_period(*at))
    }

    /// The offers that ended in the period: accepted, declined, expired, withdrawn.
    fn outcomes(&self) -> [usize; 4] {
        let ended = |status: &str, at: fn(&Offer) -> Option<Timestamp>| {
            self.offers()
                .filter(|o| o.status == status && self.during(at(o)).is_some())
                .count()
        };
        [
            ended("accepted", |o| o.answered_at),
            ended("declined", |o| o.answered_at),
            ended("sent_to_candidate", |o| o.expires_at),
            ended("withdrawn", |o| o.withdrawn_at),
        ]
    }

    fn acceptance_rate(&self) -> Widget {
        let [accepted, declined, expired, _] = self.outcomes();
        percent(
            "offer_acceptance_rate",
            accepted,
            accepted + declined + expired,
        )
    }

    /// When the offer was approved: now, or in the latest revision every approver approved.
    fn approved(offer: &Offer) -> Option<Timestamp> {
        offer.approved_at.or_else(|| {
            let revisions: BTreeSet<i32> = offer.approvals.iter().map(|a| a.0).collect();
            revisions.into_iter().rev().find_map(|revision| {
                let of_revision = || offer.approvals.iter().filter(move |a| a.0 == revision);
                of_revision()
                    .all(|a| a.1 == Some("approved"))
                    .then(|| of_revision().filter_map(|a| a.2).max())
                    .flatten()
            })
        })
    }

    fn offers_dashboard(&self) -> Vec<Widget> {
        let offers_row = |key: &str, offers: usize| row(key, None, vec![("offers", count(offers))]);
        let cohort: Vec<&Offer> = self
            .offers()
            .filter(|o| self.in_period(o.created_at))
            .collect();
        let reached = [
            cohort.len(),
            cohort
                .iter()
                .filter(|o| Self::approved(o).is_some())
                .count(),
            cohort.iter().filter(|o| o.sent_at.is_some()).count(),
            cohort.iter().filter(|o| o.status == "accepted").count(),
        ];
        let bars = ["created", "approved", "sent", "accepted"]
            .iter()
            .enumerate()
            .map(|(i, key)| FunnelBar {
                key: (*key).to_owned(),
                stage_id: None,
                label: None,
                reached: reached[i] as i64,
                passthrough_rate: reached
                    .get(i + 1)
                    .and_then(|next| rate(*next as i64, reached[i] as i64)),
            })
            .collect();
        let outcomes = ["accepted", "declined", "expired", "withdrawn"]
            .iter()
            .zip(self.outcomes())
            .map(|(key, offers)| offers_row(key, offers))
            .collect();
        let mut reasons = BTreeMap::new();
        for offer in self
            .offers()
            .filter(|o| o.status == "declined" && self.during(o.answered_at).is_some())
        {
            *reasons
                .entry(offer.decline_reason.unwrap_or("unspecified"))
                .or_insert(0) += 1;
        }
        let approval: Vec<i128> = self
            .offers()
            .filter_map(|o| Some(seconds(o.submitted_at?, self.during(o.approved_at)?)))
            .collect();
        let answer: Vec<i128> = self
            .offers()
            .filter(|o| matches!(o.status, "accepted" | "declined"))
            .filter_map(|o| Some(seconds(o.sent_at?, self.during(o.answered_at)?)))
            .collect();
        vec![
            self.acceptance_rate(),
            Widget::Funnel {
                key: "offer_funnel".to_owned(),
                bars,
            },
            breakdown("offer_outcomes", outcomes, false),
            breakdown(
                "decline_reasons",
                reasons
                    .into_iter()
                    .map(|(reason, offers)| offers_row(reason, offers))
                    .collect(),
                false,
            ),
            duration("approval_time", MeasureUnit::Hours, approval),
            duration("time_to_answer", MeasureUnit::Days, answer),
        ]
    }

    fn interviews(&self, sla_hours: u16) -> Vec<Widget> {
        let link = |id: Uuid| {
            self.input
                .links
                .iter()
                .find(|link| link.id == id)
                .expect("the link of an event")
        };
        let included = |application: Uuid| self.included(self.application(application).job);
        let events: Vec<&Event> = self
            .input
            .events
            .iter()
            .filter(|e| included(link(e.link).application))
            .collect();
        let booked = events
            .iter()
            .filter(|e| self.in_period(e.booked_at))
            .count();
        let held = events
            .iter()
            .filter(|e| e.cancelled.is_none() && self.in_period(e.ends_at))
            .count();
        let mut cancelled = BTreeMap::new();
        for (reason, at) in events.iter().filter_map(|e| e.cancelled) {
            if self.in_period(at) {
                *cancelled.entry(reason).or_insert(0) += 1;
            }
        }
        let links: Vec<&Link> = self
            .input
            .links
            .iter()
            .filter(|l| included(l.application))
            .collect();
        let to_booking: Vec<i128> = links
            .iter()
            .filter_map(|l| {
                let first = events
                    .iter()
                    .filter(|e| e.link == l.id)
                    .map(|e| e.booked_at)
                    .min()?;
                self.in_period(first).then(|| seconds(l.created_at, first))
            })
            .collect();
        let expiring: Vec<&&Link> = links
            .iter()
            .filter(|l| l.expires_at >= self.from && l.expires_at < self.end)
            .collect();
        let expired = expiring.iter().filter(|l| l.status == "expired").count();

        let cards: Vec<&Scorecard> = self
            .input
            .scorecards
            .iter()
            .filter(|s| included(s.application))
            .collect();
        let sla = i128::from(sla_hours) * 3_600;
        let tally = |cards: &[&Scorecard]| {
            let requested = cards
                .iter()
                .filter(|s| self.in_period(s.requested_at))
                .count();
            let latencies: Vec<i128> = cards
                .iter()
                .filter_map(|s| Some(seconds(s.requested_at, self.during(s.submitted_at)?)))
                .collect();
            let within = latencies.iter().filter(|l| **l <= sla).count();
            let overdue = cards
                .iter()
                .filter(|s| {
                    s.submitted_at.is_none()
                        && s.requested_at + i64::from(sla_hours).hours() < self.as_of
                })
                .count();
            (requested, latencies, within, overdue)
        };
        let (requested, latencies, within, overdue) = tally(&cards);
        let submitted = latencies.len();
        let mut jobs: Vec<(usize, &str, Uuid, BreakdownRow)> = self
            .input
            .jobs
            .iter()
            .filter_map(|job| {
                let of_job: Vec<&Scorecard> = cards
                    .iter()
                    .copied()
                    .filter(|s| self.application(s.application).job == job.id)
                    .collect();
                let (requested, latencies, within, overdue) = tally(&of_job);
                if requested + latencies.len() + overdue == 0 {
                    return None;
                }
                let values = vec![
                    ("requested", count(requested)),
                    ("submitted", count(latencies.len())),
                    (
                        "within_sla_rate",
                        MetricValue::Decimal(rate(within as i64, latencies.len() as i64)),
                    ),
                    ("overdue", count(overdue)),
                ];
                Some((
                    requested,
                    job.title.as_str(),
                    job.id,
                    row(&job.id.to_string(), Some(job.title.clone()), values),
                ))
            })
            .collect();
        jobs.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)).then(a.2.cmp(&b.2)));
        vec![
            kpi("interviews_booked", booked),
            kpi("interviews_held", held),
            breakdown(
                "interviews_cancelled",
                cancelled
                    .into_iter()
                    .map(|(reason, n)| row(reason, None, vec![("interviews", count(n))]))
                    .collect(),
                false,
            ),
            duration("link_to_booking", MeasureUnit::Hours, to_booking),
            percent("links_expired_rate", expired, expiring.len()),
            kpi("feedback_requested", requested),
            duration("feedback_latency", MeasureUnit::Hours, latencies),
            percent("feedback_within_sla_rate", within, submitted),
            kpi("feedback_overdue", overdue),
            breakdown(
                "feedback_by_job",
                jobs.into_iter().map(|r| r.3).collect(),
                false,
            ),
        ]
    }

    /// The shared active-consent predicate at `as_of` over the latest row of the pair.
    fn consent_active(&self, candidate: &Candidate, purpose: &str) -> bool {
        let latest = self
            .input
            .consents
            .iter()
            .filter(|c| c.candidate == candidate.id && c.purpose == purpose)
            .max_by_key(|c| (c.occurred_at, c.id));
        latest.is_some_and(|c| {
            c.action == "granted"
                && c.expires_at.is_none_or(|at| at > self.as_of)
                && c.notice_version >= self.input.minimum_notice.get(purpose).copied().unwrap_or(1)
                && candidate.anonymized_at.is_none()
                && !self.input.requests.iter().any(|r| {
                    r.candidate == candidate.id && r.kind == "erasure" && r.status == "scheduled"
                })
        })
    }

    fn talent_privacy(&self) -> Vec<Widget> {
        let candidates: Vec<&Candidate> = self
            .input
            .candidates
            .iter()
            .filter(|c| self.units.contains(&c.unit))
            .collect();
        let day_ago = self.as_of - 24.hours();
        let pool = candidates
            .iter()
            .filter(|c| {
                c.anonymized_at.is_none()
                    && self.consent_active(c, "talent_pool")
                    && self.consent_active(c, "ai_scoring")
            })
            .count();
        let consents = PURPOSES
            .iter()
            .map(|purpose| {
                let rows = |action: &str| {
                    count(
                        self.input
                            .consents
                            .iter()
                            .filter(|c| {
                                c.purpose == *purpose
                                    && c.action == action
                                    && self.in_period(c.occurred_at)
                                    && self.units.contains(&self.candidate(c.candidate).unit)
                            })
                            .count(),
                    )
                };
                let active = candidates
                    .iter()
                    .filter(|c| self.consent_active(c, purpose))
                    .count();
                row(
                    purpose,
                    None,
                    vec![
                        ("active", count(active)),
                        ("granted", rows("granted")),
                        ("withdrawn", rows("withdrawn")),
                        ("expired", rows("expired")),
                    ],
                )
            })
            .collect();
        let requests: Vec<&PrivacyRequest> = self
            .input
            .requests
            .iter()
            .filter(|r| self.units.contains(&self.candidate(r.candidate).unit))
            // An unfinished self-service download is no request of the organization.
            .filter(|r| r.status != "open" || r.origin != Some("portal_export"))
            .collect();
        let by_kind = KINDS
            .iter()
            .map(|kind| {
                let of_kind: Vec<&&PrivacyRequest> =
                    requests.iter().filter(|r| r.kind == *kind).collect();
                let completed: Vec<_> = of_kind
                    .iter()
                    .filter(|r| {
                        r.status == "completed"
                            && r.completed_at.is_some_and(|at| self.in_period(at))
                    })
                    .collect();
                let on_time = completed
                    .iter()
                    .filter(|r| r.completed_at.is_some_and(|at| at <= r.due_at))
                    .count();
                let open = of_kind.iter().filter(|r| r.status == "open");
                row(
                    kind,
                    None,
                    vec![
                        (
                            "opened",
                            count(
                                of_kind
                                    .iter()
                                    .filter(|r| self.in_period(r.created_at))
                                    .count(),
                            ),
                        ),
                        ("completed", count(completed.len())),
                        ("open", count(open.clone().count())),
                        (
                            "overdue",
                            count(open.filter(|r| r.due_at < self.as_of).count()),
                        ),
                        (
                            "on_time_rate",
                            MetricValue::Decimal(rate(on_time as i64, completed.len() as i64)),
                        ),
                    ],
                )
            })
            .collect();
        vec![
            kpi("talent_pool_size", pool),
            Widget::Breakdown {
                key: "consents".to_owned(),
                rows: consents,
                drillable: false,
            },
            Widget::Breakdown {
                key: "privacy_requests".to_owned(),
                rows: by_kind,
                drillable: false,
            },
            kpi(
                "legal_holds",
                requests
                    .iter()
                    .filter(|r| r.kind == "erasure" && r.status == "scheduled")
                    .count(),
            ),
            kpi(
                "anonymized",
                candidates
                    .iter()
                    .filter(|c| c.anonymized_at.is_some_and(|at| self.in_period(at)))
                    .count(),
            ),
            kpi(
                "retention_backlog",
                candidates
                    .iter()
                    .filter(|c| c.anonymized_at.is_none() && c.retention_until < day_ago)
                    .count(),
            ),
            kpi(
                "object_deletion_backlog",
                self.input
                    .object_deletions
                    .iter()
                    .filter(|(_, at)| *at < day_ago)
                    .count(),
            ),
        ]
    }
}

/// `ReferenceNaiveAnalyticsFold`: the widgets of `request` over the rows of `input`.
pub fn fold(input: &FoldInput, request: &DashboardRequest, as_of: Timestamp) -> Vec<Widget> {
    let fold = Fold {
        input,
        units: request.units.iter().map(|unit| unit.as_uuid()).collect(),
        from: request.period.from_instant(),
        end: request.period.end(),
        as_of,
    };
    match request.dashboard {
        Dashboard::Executive => fold.executive(request),
        Dashboard::JobsFunnel => fold.jobs_funnel(request.job.map(|job| job.as_uuid())),
        Dashboard::Sourcing => fold.sourcing(),
        Dashboard::TalentPrivacy => fold.talent_privacy(),
        Dashboard::Interviews => fold.interviews(request.feedback_sla_hours),
        Dashboard::Offers => fold.offers_dashboard(),
    }
}

/// Writes the rows of `input` as a new organization, with direct SQL in one system
/// transaction, and returns a scope for it.
pub async fn seed(pool: &PgPool, input: &FoldInput) -> Result<TenantScope, DbError> {
    let organization = Uuid::new_v4();
    let at = "2020-01-01T00:00:00Z";
    let actor = serde_json::json!({ "kind": "user", "id": Uuid::nil() });
    let text = |t: Timestamp| t.to_string();
    let optional = |t: Option<Timestamp>| t.map(|t| t.to_string());
    let unit_of_job: BTreeMap<Uuid, Uuid> = input.jobs.iter().map(|j| (j.id, j.unit)).collect();
    let unit_of_candidate: BTreeMap<Uuid, Uuid> =
        input.candidates.iter().map(|c| (c.id, c.unit)).collect();
    let mut tx = SystemTx::begin(pool).await?;

    sqlx::query(
        "INSERT INTO organizations (id, slug, name, created_at) \
         VALUES ($1, $2, 'Fold Organization', $3::text::timestamptz)",
    )
    .bind(organization)
    .bind(format!("fold-{}", organization.simple()))
    .bind(at)
    .execute(tx.conn())
    .await?;
    for unit in &input.units {
        sqlx::query(
            "INSERT INTO business_units (id, organization_id, name, country_code, currency_code, \
             distance_unit, created_at) \
             VALUES ($1, $2, $1::text, $3, 'USD', 'km', $4::text::timestamptz)",
        )
        .bind(unit)
        .bind(organization)
        .bind(TEST_COUNTRY)
        .bind(at)
        .execute(tx.conn())
        .await?;
    }
    for purpose in PURPOSES {
        let minimum = input.minimum_notice.get(purpose).copied().unwrap_or(1);
        sqlx::query(
            "INSERT INTO consent_notice_minimums (country_code, purpose, min_version) \
             VALUES ($1, $2, $3) ON CONFLICT (country_code, purpose) DO NOTHING",
        )
        .bind(TEST_COUNTRY)
        .bind(purpose)
        .bind(minimum)
        .execute(tx.conn())
        .await?;
    }
    for job in &input.jobs {
        sqlx::query(
            "INSERT INTO jobs (id, organization_id, business_unit_id, status, title, \
             location_country_code, currency, created_by, created_at, updated_at, opened_at, \
             closed_at, filled_at) \
             VALUES ($1, $2, $3, $4, $5, 'US', 'USD', $6, $7::text::timestamptz, \
             $7::text::timestamptz, $8::text::timestamptz, \
             CASE WHEN $4 = 'closed' THEN $7::text::timestamptz END, \
             CASE WHEN $4 = 'filled' THEN $7::text::timestamptz END)",
        )
        .bind(job.id)
        .bind(organization)
        .bind(job.unit)
        .bind(job.status)
        .bind(&job.title)
        .bind(&actor)
        .bind(at)
        .bind(optional(job.opened_at))
        .execute(tx.conn())
        .await?;
    }
    for stage in &input.stages {
        sqlx::query(
            "INSERT INTO pipeline_stages (id, organization_id, business_unit_id, job_id, \
             category, default_key, name, position, archived_at, created_at, updated_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, \
             CASE WHEN $9 THEN $10::text::timestamptz END, $10::text::timestamptz, \
             $10::text::timestamptz)",
        )
        .bind(stage.id)
        .bind(organization)
        .bind(unit_of_job[&stage.job])
        .bind(stage.job)
        .bind(stage.category)
        .bind(stage.default_key)
        .bind(&stage.name)
        .bind(&stage.position)
        .bind(stage.archived)
        .bind(at)
        .execute(tx.conn())
        .await?;
    }
    for candidate in &input.candidates {
        let anonymized = candidate.anonymized_at.is_some();
        sqlx::query(
            "INSERT INTO candidates (id, organization_id, business_unit_id, full_name, email, \
             created_by, last_activity_at, retention_until, anonymized_at, created_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7::text::timestamptz, $8::text::timestamptz, \
             $9::text::timestamptz, $7::text::timestamptz)",
        )
        .bind(candidate.id)
        .bind(organization)
        .bind(candidate.unit)
        .bind((!anonymized).then(|| format!("Candidate {}", candidate.id.simple())))
        .bind((!anonymized).then(|| format!("{}@example.test", candidate.id.simple())))
        .bind(&actor)
        .bind(at)
        .bind(text(candidate.retention_until))
        .bind(optional(candidate.anonymized_at))
        .execute(tx.conn())
        .await?;
    }
    // A referral application names a link of its own job, so one referrer has a link per job.
    let referrer = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO users (id, organization_id, email, display_name, org_role, status, \
         created_at) VALUES ($1, $2, 'referrer@example.test', 'Referrer', 'member', 'active', \
         $3::text::timestamptz)",
    )
    .bind(referrer)
    .bind(organization)
    .bind(at)
    .execute(tx.conn())
    .await?;
    let mut referral_links = BTreeMap::new();
    for job in &input.jobs {
        let link = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO referral_links (id, organization_id, business_unit_id, job_id, \
             referrer_user_id, code, created_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7::text::timestamptz)",
        )
        .bind(link)
        .bind(organization)
        .bind(job.unit)
        .bind(job.id)
        .bind(referrer)
        .bind(&link.simple().to_string()[..22])
        .bind(at)
        .execute(tx.conn())
        .await?;
        referral_links.insert(job.id, link);
    }
    for application in &input.applications {
        let unit = unit_of_job[&application.job];
        let Some(((current, entered), (_, created))) =
            application.moves.last().zip(application.moves.first())
        else {
            continue;
        };
        sqlx::query(
            "INSERT INTO applications (id, organization_id, business_unit_id, job_id, \
             candidate_id, current_stage_id, source, stage_entered_at, created_at, updated_at, \
             created_by, referral_link_id, source_detail) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8::text::timestamptz, $9::text::timestamptz, \
             $8::text::timestamptz, $10, $11, $12)",
        )
        .bind(application.id)
        .bind(organization)
        .bind(unit)
        .bind(application.job)
        .bind(application.candidate)
        .bind(current)
        .bind(application.source)
        .bind(text(*entered))
        .bind(text(*created))
        .bind(&actor)
        .bind((application.source == "referral").then(|| referral_links[&application.job]))
        .bind(application.detail)
        .execute(tx.conn())
        .await?;
        let mut from = None;
        for (stage, moved_at) in &application.moves {
            sqlx::query(
                "INSERT INTO stage_transitions (id, organization_id, business_unit_id, job_id, \
                 application_id, from_stage_id, to_stage_id, moved_by, moved_at) \
                 VALUES (gen_random_uuid(), $1, $2, $3, $4, $5, $6, $7, $8::text::timestamptz)",
            )
            .bind(organization)
            .bind(unit)
            .bind(application.job)
            .bind(application.id)
            .bind(from)
            .bind(stage)
            .bind(&actor)
            .bind(text(*moved_at))
            .execute(tx.conn())
            .await?;
            from = Some(*stage);
        }
    }
    for opening in &input.openings {
        sqlx::query(
            "INSERT INTO job_openings (id, organization_id, business_unit_id, job_id, status, \
             created_at, filled_at, cancelled_at) \
             VALUES ($7, $1, $2, $3, $4, $5::text::timestamptz, \
             $6::text::timestamptz, CASE WHEN $4 = 'cancelled' THEN $5::text::timestamptz END)",
        )
        .bind(organization)
        .bind(unit_of_job[&opening.job])
        .bind(opening.job)
        .bind(opening.status)
        .bind(text(opening.created_at))
        .bind(optional(opening.filled_at))
        .bind(opening.id)
        .execute(tx.conn())
        .await?;
    }
    seed_offers(&mut tx, organization, referrer, input, &unit_of_job).await?;
    seed_interviews(&mut tx, organization, referrer, input, &unit_of_job).await?;
    for approval in &input.approvals {
        sqlx::query(
            "INSERT INTO job_approvals (id, organization_id, business_unit_id, job_id, \
             submitted_by, submitted_at, headcount, currency, rules_version, decision, \
             decided_by, decided_at, comment) \
             VALUES (gen_random_uuid(), $1, $2, $3, $4, $5::text::timestamptz, 1, 'USD', '1', \
             $6, $4, $5::text::timestamptz, 'Reason')",
        )
        .bind(organization)
        .bind(unit_of_job[&approval.job])
        .bind(approval.job)
        .bind(&actor)
        .bind(text(approval.decided_at))
        .bind(approval.decision)
        .execute(tx.conn())
        .await?;
    }
    for consent in &input.consents {
        sqlx::query(
            "INSERT INTO privacy_consents (id, organization_id, business_unit_id, candidate_id, \
             purpose, action, notice_pack_id, notice_version, notice_sha256, locale, source, \
             expires_at, occurred_at) \
             VALUES ($1, $2, $3, $4, $5, $6, 'us', $7, repeat('a', 64), 'en-US', 'portal', \
             $8::text::timestamptz, $9::text::timestamptz)",
        )
        .bind(consent.id)
        .bind(organization)
        .bind(unit_of_candidate[&consent.candidate])
        .bind(consent.candidate)
        .bind(consent.purpose)
        .bind(consent.action)
        .bind(consent.notice_version)
        .bind(optional(consent.expires_at))
        .bind(text(consent.occurred_at))
        .execute(tx.conn())
        .await?;
    }
    for request in &input.requests {
        sqlx::query(
            "INSERT INTO privacy_requests (id, organization_id, business_unit_id, candidate_id, \
             kind, status, requested_by, due_at, execute_after, created_at, completed_at, origin) \
             VALUES ($1, $2, $3, $4, $5, $6, 'candidate', $7::text::timestamptz, \
             CASE WHEN $6 = 'scheduled' THEN $7::text::timestamptz END, $8::text::timestamptz, \
             $9::text::timestamptz, $10)",
        )
        .bind(request.id)
        .bind(organization)
        .bind(unit_of_candidate[&request.candidate])
        .bind(request.candidate)
        .bind(request.kind)
        .bind(request.status)
        .bind(text(request.due_at))
        .bind(text(request.created_at))
        .bind(optional(request.completed_at))
        .bind(request.origin)
        .execute(tx.conn())
        .await?;
    }
    for (request, due_at) in &input.object_deletions {
        sqlx::query(
            "INSERT INTO object_deletions (id, organization_id, erasure_request_id, object_key, \
             created_at, due_at, reason) \
             VALUES (gen_random_uuid(), $1, $2, gen_random_uuid()::text, \
             $3::text::timestamptz - interval '10 days', $3::text::timestamptz, 'erasure')",
        )
        .bind(organization)
        .bind(request)
        .bind(text(*due_at))
        .execute(tx.conn())
        .await?;
    }
    tx.commit().await?;
    Ok(TenantScope::new(OrganizationId::from_uuid(organization)))
}

/// Writes the offers as erased rows, which need none of the letter and signature fields.
async fn seed_offers(
    tx: &mut SystemTx,
    organization: Uuid,
    approver: Uuid,
    input: &FoldInput,
    unit_of_job: &BTreeMap<Uuid, Uuid>,
) -> Result<(), DbError> {
    let actor = serde_json::json!({ "kind": "user", "id": Uuid::nil() });
    let optional = |t: Option<Timestamp>| t.map(|t| t.to_string());
    for offer in &input.offers {
        let Some(application) = input
            .applications
            .iter()
            .find(|a| a.id == offer.application)
        else {
            continue;
        };
        let unit = unit_of_job[&application.job];
        sqlx::query(
            "INSERT INTO job_offers (id, organization_id, business_unit_id, job_id, \
             application_id, candidate_id, job_opening_id, status, contract_type, created_by, \
             created_at, updated_at, erased_at, submitted_at, approved_at, sent_at, expires_at, \
             link_version, answered_at, answer_proof, decline_reason, withdrawn_at, \
             withdrawn_reason, base_salary_cents, currency, salary_period, start_date, \
             signed_disclosure_sha256, signed_disclosure_pack, signed_disclosure_version) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'permanent', $9, $10::text::timestamptz, \
             $10::text::timestamptz, $10::text::timestamptz, $11::text::timestamptz, \
             $12::text::timestamptz, $13::text::timestamptz, $14::text::timestamptz, \
             CASE WHEN $13 IS NULL THEN 0 ELSE 1 END, $15::text::timestamptz, \
             CASE WHEN $15 IS NOT NULL THEN 'email_link' END, $16, $17::text::timestamptz, \
             CASE WHEN $17 IS NOT NULL THEN 'staff' END, \
             CASE WHEN $8 = 'draft' THEN NULL ELSE 100 END, 'USD', 'year', '2027-01-01', \
             CASE WHEN $8 = 'accepted' THEN decode(repeat('00', 32), 'hex') END, \
             CASE WHEN $8 = 'accepted' THEN 'us' END, CASE WHEN $8 = 'accepted' THEN 1 END)",
        )
        .bind(offer.id)
        .bind(organization)
        .bind(unit)
        .bind(application.job)
        .bind(application.id)
        .bind(application.candidate)
        .bind(offer.opening)
        .bind(offer.status)
        .bind(&actor)
        .bind(offer.created_at.to_string())
        .bind(optional(offer.submitted_at))
        .bind(optional(offer.approved_at))
        .bind(optional(offer.sent_at))
        .bind(optional(offer.expires_at))
        .bind(optional(offer.answered_at))
        .bind(offer.decline_reason)
        .bind(optional(offer.withdrawn_at))
        .execute(tx.conn())
        .await?;
        for (revision, decision, decided_at) in &offer.approvals {
            sqlx::query(
                "INSERT INTO offer_approvals (id, organization_id, business_unit_id, offer_id, \
                 revision, approver_user_id, erased_at, decision, decided_at) \
                 VALUES (gen_random_uuid(), $1, $2, $3, $4, $5, $6::text::timestamptz, $7, \
                 $8::text::timestamptz)",
            )
            .bind(organization)
            .bind(unit)
            .bind(offer.id)
            .bind(revision)
            .bind(approver)
            .bind(offer.created_at.to_string())
            .bind(decision)
            .bind(optional(*decided_at))
            .execute(tx.conn())
            .await?;
        }
    }
    Ok(())
}

/// Writes the links and their events. Each event has an interviewer of its own, so no two
/// overlap.
async fn seed_interviews(
    tx: &mut SystemTx,
    organization: Uuid,
    interviewer: Uuid,
    input: &FoldInput,
    unit_of_job: &BTreeMap<Uuid, Uuid>,
) -> Result<(), DbError> {
    let actor = serde_json::json!({ "kind": "user", "id": Uuid::nil() });
    let application = |id: Uuid| {
        input
            .applications
            .iter()
            .find(|a| a.id == id)
            .expect("the application of a link")
    };
    for link in &input.links {
        let application = application(link.application);
        sqlx::query(
            "INSERT INTO scheduling_links (id, organization_id, business_unit_id, job_id, \
             application_id, candidate_id, stage_id, interviewer_user_id, duration_minutes, \
             status, cancel_reason, expires_at, invitation_channel, invitation_delivery, \
             created_by, created_at, updated_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 30, $9, \
             CASE WHEN $9 = 'cancelled' THEN 'staff' END, $10::text::timestamptz, 'none', \
             'no_channel', $11, $12::text::timestamptz, $12::text::timestamptz)",
        )
        .bind(link.id)
        .bind(organization)
        .bind(unit_of_job[&application.job])
        .bind(application.job)
        .bind(application.id)
        .bind(application.candidate)
        .bind(application.moves.first().map(|(stage, _)| *stage))
        .bind(interviewer)
        .bind(link.status)
        .bind(link.expires_at.to_string())
        .bind(&actor)
        .bind(link.created_at.to_string())
        .execute(tx.conn())
        .await?;
    }
    for event in &input.events {
        let link = input
            .links
            .iter()
            .find(|l| l.id == event.link)
            .expect("the link of an event");
        let application = application(link.application);
        let user = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO users (id, organization_id, email, display_name, org_role, status, \
             created_at) VALUES ($1, $2, $1::text || '@example.test', 'Interviewer', 'member', \
             'active', '2020-01-01Z')",
        )
        .bind(user)
        .bind(organization)
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO scheduled_events (id, organization_id, business_unit_id, job_id, \
             application_id, link_id, candidate_id, interviewer_user_id, provider, \
             provider_account_id, starts_at, ends_at, blocked_range, interviewer_time_zone, \
             status, cancel_reason, cancelled_at, calendar_sync, sync_operation, \
             reminder_channel, confirmation_delivery, booked_at) \
             VALUES (gen_random_uuid(), $1, $2, $3, $4, $5, $6, $7, 'google', $7::text, \
             $8::text::timestamptz - interval '30 minutes', $8::text::timestamptz, \
             tstzrange($8::text::timestamptz - interval '30 minutes', $8::text::timestamptz), \
             'UTC', CASE WHEN $9 IS NULL THEN 'confirmed' ELSE 'cancelled' END, $9, \
             $10::text::timestamptz, 'pending', 'create', 'none', 'pending', \
             $11::text::timestamptz)",
        )
        .bind(organization)
        .bind(unit_of_job[&application.job])
        .bind(application.job)
        .bind(application.id)
        .bind(link.id)
        .bind(application.candidate)
        .bind(user)
        .bind(event.ends_at.to_string())
        .bind(event.cancelled.map(|(reason, _)| reason))
        .bind(event.cancelled.map(|(_, at)| at.to_string()))
        .bind(event.booked_at.to_string())
        .execute(tx.conn())
        .await?;
    }
    Ok(())
}

/// The units of `input`, as a request names them.
pub fn units(input: &FoldInput) -> Vec<BusinessUnitId> {
    input
        .units
        .iter()
        .map(|unit| BusinessUnitId::from_uuid(*unit))
        .collect()
}

/// Opens the snapshot a test compares with the fold.
pub async fn snapshot_at(
    pool: &PgPool,
    scope: &TenantScope,
    as_of: Timestamp,
) -> Result<AnalyticsSnapshot, DbError> {
    AnalyticsSnapshot::begin_at(pool, scope, as_of).await
}
