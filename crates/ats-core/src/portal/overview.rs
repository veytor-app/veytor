//! What the privacy portal shows the signed-in candidate (consent and privacy spec §7.3,
//! `PortalMe`): their record, the controller, the effective profile's deadlines and dates, the
//! notices in their locale, and the state of each consent.

use std::collections::BTreeMap;

use jiff::Timestamp;
use uuid::Uuid;

use crate::candidates::{self, effective_profile};
use crate::country_packs::{
    CountryCode, NoticeKind, NoticeLocale, NoticeValues, PrivacyProfile, Purpose, RightsDeadlines,
};
use crate::db::DbError;
use crate::portal::{PortalPrincipal, portal_path};
use crate::privacy::ai_audit::{self, AiEvaluationSummary};
use crate::privacy::consents::ConsentState;
use crate::privacy::requests::{RequestKind, RequestStatus};
use crate::repo;
use crate::repo::business_units::BusinessUnit;
use crate::repo::candidates::Candidate;
use crate::repo::organizations::Organization;
use crate::repo::privacy_requests;
use crate::tenancy::TenantTx;

/// The records a portal response is built from, read in the principal's tenant transaction.
pub(crate) struct PortalContext {
    pub organization: Organization,
    pub unit: BusinessUnit,
    pub candidate: Candidate,
    pub profile: PrivacyProfile,
}

impl PortalContext {
    /// Loads the principal's candidate (locked `FOR UPDATE` when `lock`), unit, organization,
    /// and effective profile. `None` when the candidate is not there.
    pub(crate) async fn load(
        tx: &mut TenantTx,
        principal: &PortalPrincipal,
        lock: bool,
    ) -> Result<Option<Self>, DbError> {
        let candidate = if lock {
            repo::candidates::get_for_update(tx, principal.business_unit_id, principal.candidate_id)
                .await?
        } else {
            repo::candidates::get(tx, principal.business_unit_id, principal.candidate_id).await?
        };
        let Some(candidate) = candidate else {
            return Ok(None);
        };
        let Some(unit) = repo::business_units::get(tx, principal.business_unit_id).await? else {
            return Ok(None);
        };
        let Some(organization) = repo::organizations::current(tx).await? else {
            return Ok(None);
        };
        let unit_country = CountryCode::parse(&unit.country_code).ok_or_else(|| {
            DbError::Query("a business unit holds an unknown country code".into())
        })?;
        let profile = effective_profile(unit_country, candidate.country);
        Ok(Some(Self {
            organization,
            unit,
            candidate,
            profile,
        }))
    }

    /// The values notices are filled with for this candidate. Without a privacy contact the
    /// notices point to the portal.
    pub(crate) fn notice_values(&self, public_origin: &str) -> NoticeValues {
        let portal_url = format!(
            "{}{}",
            public_origin.trim_end_matches('/'),
            portal_path(&self.organization.slug)
        );
        NoticeValues {
            organization_name: self.organization.name.clone(),
            business_unit_name: self.unit.name.clone(),
            privacy_contact: self
                .unit
                .privacy_contact_email
                .clone()
                .unwrap_or_else(|| portal_url.clone()),
            retention_days: candidates::retention_days(&self.profile, self.unit.retention_days),
            portal_url,
        }
    }

    /// The pack's minimum notice version for `purpose`.
    pub(crate) fn min_valid_version(&self, purpose: Purpose) -> u32 {
        self.profile
            .min_valid_notice_version
            .get(&purpose)
            .copied()
            .unwrap_or(1)
    }
}

/// A notice as the candidate sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedNotice {
    pub version: u32,
    /// 64 lowercase hex digits: the hash of the template, which a grant must name.
    pub sha256: String,
    pub text: String,
}

/// Who the controller is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Controller {
    pub organization_name: String,
    pub business_unit_name: String,
    pub country_code: String,
    pub privacy_contact_email: Option<String>,
}

/// The effective profile's deadlines and the candidate's dates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProfileSummary {
    pub response_days: RightsDeadlines,
    pub retention_until: Timestamp,
    /// `None` when the profile has no legal hold.
    pub legal_hold_until: Option<Timestamp>,
}

/// The candidate's own fields. Personal data: shown only to the candidate.
#[derive(Clone, PartialEq, Eq)]
pub struct PortalCandidate {
    pub full_name: String,
    /// `None` for a candidate who holds no email (ADR 0010 section 1).
    pub email: Option<String>,
    pub locale: NoticeLocale,
}

impl std::fmt::Debug for PortalCandidate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PortalCandidate")
            .field("locale", &self.locale)
            .finish_non_exhaustive()
    }
}

/// A request summary for the portal home. Its text is available through the request detail API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestSummary {
    pub id: Uuid,
    pub kind: RequestKind,
    pub status: RequestStatus,
    pub created_at: Timestamp,
    pub due_at: Timestamp,
    pub completed_at: Option<Timestamp>,
    pub has_response: bool,
}

/// Everything the portal home shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortalOverview {
    pub candidate: PortalCandidate,
    pub controller: Controller,
    pub profile: ProfileSummary,
    pub notices: BTreeMap<NoticeKind, RenderedNotice>,
    pub consents: BTreeMap<Purpose, ConsentState>,
    /// The AI evaluations of the candidate's data, newest first (from the AI audit log).
    pub ai_evaluations: Vec<AiEvaluationSummary>,
    pub requests: Vec<RequestSummary>,
}

/// The overview of the principal's candidate at `now`, with links under `public_origin`.
/// `None` when the candidate is gone or anonymized.
pub async fn overview(
    tx: &mut TenantTx,
    principal: &PortalPrincipal,
    now: Timestamp,
    public_origin: &str,
) -> Result<Option<PortalOverview>, DbError> {
    let Some(context) = PortalContext::load(tx, principal, false).await? else {
        return Ok(None);
    };
    let Some(fields) = context.candidate.fields() else {
        return Ok(None);
    };
    let values = context.notice_values(public_origin);
    let notices = NoticeKind::ALL
        .into_iter()
        .map(|kind| {
            let notice = context.profile.notices.get(kind, fields.locale);
            (
                kind,
                RenderedNotice {
                    version: notice.version(),
                    sha256: notice.sha256_hex(),
                    text: notice.render(&values),
                },
            )
        })
        .collect();
    let mut consents = BTreeMap::new();
    for purpose in Purpose::ALL {
        let latest = repo::privacy_consents::latest(
            tx,
            principal.business_unit_id,
            principal.candidate_id,
            purpose,
        )
        .await?;
        let state = ConsentState::of(
            latest.as_ref(),
            now,
            context.min_valid_version(purpose),
            false,
        );
        consents.insert(purpose, state);
    }
    let ai_evaluations =
        ai_audit::for_candidate(tx, principal.business_unit_id, principal.candidate_id).await?;
    let requests = privacy_requests::list(
        tx,
        privacy_requests::Filter {
            unit: Some(principal.business_unit_id),
            candidate: Some(principal.candidate_id),
            ..Default::default()
        },
        now,
    )
    .await?
    .into_iter()
    .map(|request| RequestSummary {
        id: request.id,
        kind: request.kind,
        status: request.status,
        created_at: request.created_at,
        due_at: request.due_at,
        completed_at: request.completed_at,
        has_response: request.response.is_some(),
    })
    .collect();
    let legal_hold_days = context.profile.legal_hold_days;
    Ok(Some(PortalOverview {
        candidate: PortalCandidate {
            full_name: fields.full_name,
            email: fields.email,
            locale: fields.locale,
        },
        controller: Controller {
            organization_name: context.organization.name.clone(),
            business_unit_name: context.unit.name.clone(),
            country_code: context.unit.country_code.clone(),
            privacy_contact_email: context.unit.privacy_contact_email.clone(),
        },
        profile: ProfileSummary {
            response_days: context.profile.response_days,
            retention_until: context.candidate.retention_until,
            legal_hold_until: (legal_hold_days > 0).then(|| {
                candidates::retention_until(context.candidate.last_activity_at, legal_hold_days)
            }),
        },
        notices,
        consents,
        ai_evaluations,
        requests,
    }))
}
