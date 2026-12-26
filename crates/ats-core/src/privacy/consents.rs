//! The consent ledger (`privacy_consents`, consent and privacy spec §5.3, §6.1, §7.4).
//!
//! One append-only row per event: a grant, a withdrawal, or an expiry. The state of a
//! (candidate, purpose) pair is decided by its latest row alone ([`ConsentState::of`]): active
//! means a grant that has not expired on the injectable clock, for a notice version the pack
//! still accepts, on a candidate who is not anonymized.

use std::collections::BTreeMap;
use std::fmt;

use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan};

use crate::country_packs::{CountryCode, CountryPackRegistry, NoticeLocale, Purpose};
use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId, ConsentId, UserId};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, ReceivedVia, Subject, TraceId};
use crate::repo;
use crate::repo::candidates::Candidate;
use crate::tenancy::TenantTx;

/// What a ledger row records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConsentAction {
    Granted,
    Withdrawn,
    Expired,
}

impl ConsentAction {
    pub const ALL: [Self; 3] = [Self::Granted, Self::Withdrawn, Self::Expired];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Granted => "granted",
            Self::Withdrawn => "withdrawn",
            Self::Expired => "expired",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|action| action.as_str() == value)
    }
}

impl fmt::Display for ConsentAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Where the candidate gave or withdrew consent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConsentSource {
    Portal,
    /// A `privacy.manage` user recorded a withdrawal the person asked for outside the portal
    /// (consent spec §7.11). There is no staff-recorded grant.
    StaffRecorded,
    /// Ticked on the public application form and granted at its confirmation.
    ApplicationForm,
    /// The candidate chose AI review in a screening session (async screening spec §5.7).
    Screening,
}

impl ConsentSource {
    pub const ALL: [Self; 4] = [
        Self::Portal,
        Self::StaffRecorded,
        Self::ApplicationForm,
        Self::Screening,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Portal => "portal",
            Self::StaffRecorded => "staff_recorded",
            Self::ApplicationForm => "application_form",
            Self::Screening => "screening",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|source| source.as_str() == value)
    }
}

/// The identity of a notice as the candidate saw it: `(pack, version, locale, sha256)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoticeIdentity {
    /// `us`, `eu`, `br`, or `generic`.
    pub pack: String,
    pub version: u32,
    pub locale: NoticeLocale,
    /// 64 lowercase hex digits.
    pub sha256: String,
}

/// One ledger row. It holds no personal data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsentRecord {
    pub id: ConsentId,
    pub business_unit_id: BusinessUnitId,
    pub candidate_id: CandidateId,
    pub purpose: Purpose,
    pub action: ConsentAction,
    pub notice: NoticeIdentity,
    pub source: ConsentSource,
    /// The Message-ID of the magic link email that opened the portal session, or for `screening`
    /// the ID of the inbound message row that made the choice. `None` for `expired`.
    pub evidence_message_id: Option<String>,
    /// For grants of purposes with a validity period.
    pub expires_at: Option<Timestamp>,
    pub occurred_at: Timestamp,
}

/// The state of one (candidate, purpose) pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConsentStatus {
    Active,
    Withdrawn,
    Expired,
    /// The candidate never decided.
    None,
}

impl ConsentStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Withdrawn => "withdrawn",
            Self::Expired => "expired",
            Self::None => "none",
        }
    }
}

/// A pair's state, from its latest ledger row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConsentState {
    pub status: ConsentStatus,
    /// Since when the status holds: the latest row's time, or the moment a grant expired.
    pub since: Option<Timestamp>,
    /// The expiry of an active grant.
    pub expires_at: Option<Timestamp>,
    /// The latest row, whose receipt the candidate can read.
    pub latest: Option<ConsentId>,
}

impl ConsentState {
    /// The state that `latest`, the pair's latest row, gives at `now`, where the pack accepts
    /// grants for notice versions from `min_valid_version` and `anonymized` says whether the
    /// candidate is anonymized.
    pub fn of(
        latest: Option<&ConsentRecord>,
        now: Timestamp,
        min_valid_version: u32,
        anonymized: bool,
    ) -> Self {
        let Some(row) = latest else {
            return Self {
                status: ConsentStatus::None,
                since: None,
                expires_at: None,
                latest: None,
            };
        };
        let (status, since, expires_at) = match row.action {
            ConsentAction::Withdrawn => (ConsentStatus::Withdrawn, row.occurred_at, None),
            ConsentAction::Expired => (ConsentStatus::Expired, row.occurred_at, None),
            ConsentAction::Granted => match row.expires_at {
                Some(expiry) if expiry <= now => (ConsentStatus::Expired, expiry, None),
                // A grant for a notice version the pack no longer accepts, or of an anonymized
                // candidate, is no longer valid.
                _ if anonymized || row.notice.version < min_valid_version => {
                    (ConsentStatus::Expired, row.occurred_at, None)
                }
                expiry => (ConsentStatus::Active, row.occurred_at, expiry),
            },
        };
        Self {
            status,
            since: Some(since),
            expires_at,
            latest: Some(row.id),
        }
    }

    pub fn is_active(&self) -> bool {
        self.status == ConsentStatus::Active
    }
}

/// The time to record for a new row of a pair whose latest row is at `latest`: `now`, or one
/// microsecond after `latest` when the clock has not moved past it, so the latest row of a pair
/// is always unambiguous.
pub fn next_occurred_at(latest: Option<Timestamp>, now: Timestamp) -> Timestamp {
    match latest {
        Some(latest) if latest >= now => latest
            .checked_add(jiff::SignedDuration::from_micros(1))
            .unwrap_or(Timestamp::MAX),
        _ => now,
    }
}

/// When a grant at `occurred_at` of `purpose` expires: `talent_pool` grants last
/// `talent_pool_validity_months` calendar months (UTC); the other purposes until withdrawn.
pub fn grant_expiry(
    purpose: Purpose,
    occurred_at: Timestamp,
    talent_pool_validity_months: u32,
) -> Option<Timestamp> {
    match purpose {
        Purpose::TalentPool => Some(
            occurred_at
                .to_zoned(TimeZone::UTC)
                .checked_add(i64::from(talent_pool_validity_months).months())
                .map(|zoned| zoned.timestamp())
                .unwrap_or(Timestamp::MAX),
        ),
        Purpose::AiScoring | Purpose::InterviewRecording => None,
    }
}

/// The state of every purpose of each of `candidates` (of `unit`, whose country is
/// `unit_country`) at `now`, from the ledger: the `consents` summary of the staff candidate
/// response. One query for the whole page.
pub async fn summaries(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    unit_country: CountryCode,
    candidates: &[Candidate],
    now: Timestamp,
) -> Result<BTreeMap<CandidateId, BTreeMap<Purpose, ConsentState>>, DbError> {
    let ids: Vec<CandidateId> = candidates.iter().map(|c| c.id).collect();
    let mut latest: BTreeMap<(CandidateId, Purpose), ConsentRecord> = BTreeMap::new();
    for row in repo::privacy_consents::latest_per_purpose(tx, unit, &ids).await? {
        latest.insert((row.candidate_id, row.purpose), row);
    }
    // The minimum notice versions come from the unit's pack (spec §6.3).
    let minimums = CountryPackRegistry::privacy_profile(unit_country).min_valid_notice_version;
    Ok(candidates
        .iter()
        .map(|candidate| {
            let states = Purpose::ALL
                .into_iter()
                .map(|purpose| {
                    let state = ConsentState::of(
                        latest.get(&(candidate.id, purpose)),
                        now,
                        minimums.get(&purpose).copied().unwrap_or(1),
                        candidate.is_anonymized(),
                    );
                    (purpose, state)
                })
                .collect();
            (candidate.id, states)
        })
        .collect())
}

/// Records a withdrawal that staff took outside the portal (consent spec §7.11): a `withdrawn`
/// row with `source: staff_recorded`, no evidence ID, and the notice of the grant it ends, under
/// the candidate lock the caller holds. It is effective at once, because every consent check
/// reads the pair's latest row. Idempotent when the purpose is not active (no row is written).
/// The audit row names the user, how the person asked, the date entered, and that the identity
/// was checked.
#[allow(clippy::too_many_arguments)]
pub async fn withdraw_recorded(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate_id: CandidateId,
    purpose: Purpose,
    user: UserId,
    received_via: ReceivedVia,
    received_on: Date,
    now: Timestamp,
    trace_id: Option<TraceId>,
) -> Result<ConsentState, DbError> {
    let unit_row = repo::business_units::get(tx, unit)
        .await?
        .ok_or_else(|| DbError::Query("the business unit of a candidate is gone".into()))?;
    let country = CountryCode::parse(&unit_row.country_code)
        .ok_or_else(|| DbError::Query("a business unit holds an unknown country code".into()))?;
    let min_version = CountryPackRegistry::privacy_profile(country)
        .min_valid_notice_version
        .get(&purpose)
        .copied()
        .unwrap_or(1);
    let latest = repo::privacy_consents::latest(tx, unit, candidate_id, purpose).await?;
    let state = ConsentState::of(latest.as_ref(), now, min_version, false);
    let Some(grant) = latest.filter(|_| state.is_active()) else {
        return Ok(state);
    };
    let record = ConsentRecord {
        id: ConsentId::new(),
        business_unit_id: unit,
        candidate_id,
        purpose,
        action: ConsentAction::Withdrawn,
        notice: grant.notice,
        source: ConsentSource::StaffRecorded,
        evidence_message_id: None,
        expires_at: None,
        occurred_at: next_occurred_at(Some(grant.occurred_at), now),
    };
    repo::privacy_consents::append(tx, &record).await?;
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(unit),
            actor: Actor::User(user),
            subject: Subject::Candidate(candidate_id),
            event: AuditEvent::ConsentWithdrawnByStaff {
                purpose,
                consent_id: record.id,
                notice_version: record.notice.version,
                received_via,
                received_on,
            },
            trace_id,
            occurred_at: record.occurred_at,
        },
    )
    .await?;
    Ok(ConsentState::of(
        Some(&record),
        now.max(record.occurred_at),
        min_version,
        false,
    ))
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn at(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    fn row(
        action: ConsentAction,
        occurred_at: Timestamp,
        expires_at: Option<Timestamp>,
    ) -> ConsentRecord {
        ConsentRecord {
            id: ConsentId::new(),
            business_unit_id: BusinessUnitId::new(),
            candidate_id: CandidateId::new(),
            purpose: Purpose::TalentPool,
            action,
            notice: NoticeIdentity {
                pack: "eu".to_owned(),
                version: 2,
                locale: NoticeLocale::EnUs,
                sha256: "0".repeat(64),
            },
            source: ConsentSource::Portal,
            evidence_message_id: Some("a@b".to_owned()),
            expires_at,
            occurred_at,
        }
    }

    #[test]
    fn the_latest_row_decides_the_state() {
        let t = at("2026-12-01T10:00:00Z");
        let later = at("2026-12-02T10:00:00Z");
        assert_eq!(
            ConsentState::of(None, t, 1, false).status,
            ConsentStatus::None
        );
        let granted = row(ConsentAction::Granted, t, None);
        let state = ConsentState::of(Some(&granted), later, 1, false);
        assert_eq!(
            (state.status, state.since, state.latest),
            (ConsentStatus::Active, Some(t), Some(granted.id))
        );
        let withdrawn = row(ConsentAction::Withdrawn, t, None);
        assert_eq!(
            ConsentState::of(Some(&withdrawn), later, 1, false).status,
            ConsentStatus::Withdrawn
        );
        let expired = row(ConsentAction::Expired, t, None);
        assert_eq!(
            ConsentState::of(Some(&expired), later, 1, false).status,
            ConsentStatus::Expired
        );
    }

    #[test]
    fn a_grant_ends_at_its_expiry_at_an_older_notice_and_with_anonymization() {
        let t = at("2026-12-01T10:00:00Z");
        let expiry = at("2026-12-02T10:00:00Z");
        let granted = row(ConsentAction::Granted, t, Some(expiry));
        let before = ConsentState::of(Some(&granted), at("2026-12-02T09:59:59Z"), 1, false);
        assert_eq!(
            (before.status, before.expires_at),
            (ConsentStatus::Active, Some(expiry))
        );
        let after = ConsentState::of(Some(&granted), expiry, 1, false);
        assert_eq!(
            (after.status, after.since),
            (ConsentStatus::Expired, Some(expiry))
        );
        assert_eq!(
            ConsentState::of(Some(&granted), t, 3, false).status,
            ConsentStatus::Expired
        );
        assert_eq!(
            ConsentState::of(Some(&granted), t, 1, true).status,
            ConsentStatus::Expired
        );
    }

    #[test]
    fn talent_pool_grants_last_calendar_months_and_the_others_do_not_expire() {
        let t = at("2026-01-31T12:00:00Z");
        assert_eq!(
            grant_expiry(Purpose::TalentPool, t, 24),
            Some(at("2028-01-31T12:00:00Z"))
        );
        assert_eq!(
            grant_expiry(Purpose::TalentPool, t, 1),
            Some(at("2026-02-28T12:00:00Z"))
        );
        assert_eq!(grant_expiry(Purpose::AiScoring, t, 24), None);
        assert_eq!(grant_expiry(Purpose::InterviewRecording, t, 24), None);
    }

    proptest! {
        /// A new row is never at or before the pair's latest row, and never before `now`.
        #[test]
        fn a_new_row_is_strictly_after_the_latest(latest in 0i64..2_000_000_000_000_000, now in 0i64..2_000_000_000_000_000) {
            let latest = Timestamp::from_microsecond(latest).unwrap();
            let now = Timestamp::from_microsecond(now).unwrap();
            let next = next_occurred_at(Some(latest), now);
            prop_assert!(next > latest);
            prop_assert!(next >= now);
            prop_assert_eq!(next_occurred_at(None, now), now);
        }

        /// Only a grant can be active, and an active grant has not expired at `now`.
        #[test]
        fn only_an_unexpired_grant_is_active(
            action in prop::sample::select(ConsentAction::ALL.to_vec()),
            occurred in 0i64..1_000_000,
            expiry in prop::option::of(0i64..2_000_000),
            now in 0i64..2_000_000,
            min_version in 1u32..4,
            anonymized in any::<bool>(),
        ) {
            let ts = |s: i64| Timestamp::from_second(1_800_000_000 + s).unwrap();
            let record = row(action, ts(occurred), expiry.map(ts));
            let state = ConsentState::of(Some(&record), ts(now), min_version, anonymized);
            prop_assert_eq!(state.latest, Some(record.id));
            if state.is_active() {
                prop_assert_eq!(action, ConsentAction::Granted);
                prop_assert!(!anonymized);
                prop_assert!(record.notice.version >= min_version);
                prop_assert!(expiry.is_none_or(|e| ts(e) > ts(now)));
            } else {
                prop_assert_eq!(state.expires_at, None);
            }
        }
    }
}
