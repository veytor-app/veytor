//! A user's scheduling preferences (spec §5.1): the rules of a write, and the write itself.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::db::DbError;
use crate::ids::UserId;
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject, TraceId};
use crate::repo;
use crate::scheduling::availability::{self, DayInterval};
use crate::scheduling::lock::lock_interviewers;
use crate::tenancy::TenantTx;

pub const DEFAULT_BUFFER_MINUTES: i16 = 15;
pub const DEFAULT_DAILY_CAP: i16 = 3;
const MAX_INTERVALS_PER_DAY: usize = 3;

/// Working time within one day, `HH:MM` wall-clock times.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkingInterval {
    #[schema(example = "09:00")]
    pub start: String,
    /// Up to `24:00`.
    #[schema(example = "17:30")]
    pub end: String,
}

/// The working hours of each weekday: 0 to 3 sorted intervals a day, at least one in the week.
/// A day that is left out has none.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WeeklyHours {
    #[serde(default)]
    pub mon: Vec<WorkingInterval>,
    #[serde(default)]
    pub tue: Vec<WorkingInterval>,
    #[serde(default)]
    pub wed: Vec<WorkingInterval>,
    #[serde(default)]
    pub thu: Vec<WorkingInterval>,
    #[serde(default)]
    pub fri: Vec<WorkingInterval>,
    #[serde(default)]
    pub sat: Vec<WorkingInterval>,
    #[serde(default)]
    pub sun: Vec<WorkingInterval>,
}

impl WeeklyHours {
    /// Monday first.
    pub fn days(&self) -> [(&'static str, &[WorkingInterval]); 7] {
        [
            ("mon", &self.mon),
            ("tue", &self.tue),
            ("wed", &self.wed),
            ("thu", &self.thu),
            ("fri", &self.fri),
            ("sat", &self.sat),
            ("sun", &self.sun),
        ]
    }

    /// The same hours as the solver reads them. `None` for hours that no write accepts.
    pub(crate) fn for_solver(&self) -> Option<availability::WeeklyHours> {
        let mut days: [Vec<DayInterval>; 7] = Default::default();
        for (day, (_, intervals)) in days.iter_mut().zip(self.days()) {
            *day = intervals
                .iter()
                .map(|interval| {
                    DayInterval::new(quarter_hour(&interval.start)?, quarter_hour(&interval.end)?)
                })
                .collect::<Option<_>>()?;
        }
        Some(availability::WeeklyHours::new(days))
    }
}

/// A write as the caller sent it.
#[derive(Debug, Clone)]
pub struct PreferencesInput {
    pub time_zone: String,
    pub weekly_hours: WeeklyHours,
    pub buffer_minutes: Option<i64>,
    pub daily_cap: Option<i64>,
}

/// A write that passed every rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidPreferences {
    /// As the time zone database spells it.
    pub time_zone: String,
    pub weekly_hours: WeeklyHours,
    pub buffer_minutes: i16,
    pub daily_cap: i16,
}

/// The stored preferences of a user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preferences {
    pub values: ValidPreferences,
    /// Each write adds 1. A booking compares it with the value it read.
    pub revision: i64,
    pub updated_at: Timestamp,
}

/// One refused value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    /// JSON Pointer in the request body.
    pub pointer: String,
    pub code: &'static str,
    pub message: &'static str,
}

/// Minutes after midnight of an `HH:MM` time on a quarter hour, `24:00` included.
fn quarter_hour(text: &str) -> Option<u16> {
    let (hours, minutes) = text.split_once(':')?;
    let two_digits = |part: &str| {
        (part.len() == 2 && part.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| part.parse::<u16>().ok())
            .flatten()
    };
    let (hours, minutes) = (two_digits(hours)?, two_digits(minutes)?);
    let total = hours * 60 + minutes;
    (minutes < 60 && minutes % 15 == 0 && total <= 24 * 60).then_some(total)
}

/// Whether the intervals of one day are well formed, sorted, and apart.
fn day_is_valid(intervals: &[WorkingInterval]) -> bool {
    let mut previous_end = 0;
    intervals.len() <= MAX_INTERVALS_PER_DAY
        && intervals.iter().all(|interval| {
            let (Some(start), Some(end)) =
                (quarter_hour(&interval.start), quarter_hour(&interval.end))
            else {
                return false;
            };
            let valid = previous_end <= start && start < end;
            previous_end = end;
            valid
        })
}

/// Every rule of spec §5.1. All violations are returned together.
pub fn validate(input: PreferencesInput) -> Result<ValidPreferences, Vec<Violation>> {
    let mut violations = Vec::new();
    let mut refuse = |pointer: String, code, message| {
        violations.push(Violation {
            pointer,
            code,
            message,
        });
    };

    let time_zone = jiff_tzdb::get(&input.time_zone).map(|(name, _)| name);
    if time_zone.is_none() {
        refuse(
            "/time_zone".to_owned(),
            "scheduling.time_zone_unknown",
            "Choose a time zone by its IANA name, such as America/Sao_Paulo.",
        );
    }
    let days = input.weekly_hours.days();
    for (day, intervals) in days {
        if !day_is_valid(intervals) {
            refuse(
                format!("/weekly_hours/{day}"),
                "scheduling.hours_invalid",
                "Use up to 3 sorted intervals that do not overlap, on quarter hours.",
            );
        }
    }
    if days.iter().all(|(_, intervals)| intervals.is_empty()) {
        refuse(
            "/weekly_hours".to_owned(),
            "scheduling.hours_invalid",
            "Set at least one interval in the week.",
        );
    }
    let buffer = input
        .buffer_minutes
        .map_or(Some(DEFAULT_BUFFER_MINUTES), |value| {
            i16::try_from(value)
                .ok()
                .filter(|value| (0..=120).contains(value) && value % 5 == 0)
        });
    if buffer.is_none() {
        refuse(
            "/buffer_minutes".to_owned(),
            "scheduling.buffer_invalid",
            "Use 0 to 120 minutes, in steps of 5.",
        );
    }
    let daily_cap = input.daily_cap.map_or(Some(DEFAULT_DAILY_CAP), |value| {
        i16::try_from(value)
            .ok()
            .filter(|value| (1..=20).contains(value))
    });
    if daily_cap.is_none() {
        refuse(
            "/daily_cap".to_owned(),
            "scheduling.daily_cap_invalid",
            "Use 1 to 20 interviews a day.",
        );
    }
    match (time_zone, buffer, daily_cap) {
        (Some(time_zone), Some(buffer_minutes), Some(daily_cap)) if violations.is_empty() => {
            Ok(ValidPreferences {
                time_zone: time_zone.to_owned(),
                weekly_hours: input.weekly_hours,
                buffer_minutes,
                daily_cap,
            })
        }
        _ => Err(violations),
    }
}

/// Stores the user's own preferences under the interviewer lock, with their audit row.
pub async fn save(
    tx: &mut TenantTx,
    user_id: UserId,
    values: ValidPreferences,
    trace_id: Option<TraceId>,
    now: Timestamp,
) -> Result<Preferences, DbError> {
    lock_interviewers(tx, &[user_id]).await?;
    let saved = repo::scheduling::upsert_preferences(tx, user_id, values, now).await?;
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: None,
            actor: Actor::User(user_id),
            subject: Subject::User(user_id),
            event: AuditEvent::SchedulingPreferencesUpdated,
            trace_id,
            occurred_at: now,
        },
    )
    .await?;
    Ok(saved)
}
