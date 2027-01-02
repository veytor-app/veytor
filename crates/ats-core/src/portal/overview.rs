//! What the privacy portal shows the signed-in candidate (consent and privacy spec §7.3,
//! `PortalMe`): their record, the controller, the effective profile's deadlines and dates, the
//! notices in their locale, and the state of each consent.

use std::collections::{BTreeMap, HashSet};

use jiff::Timestamp;
use uuid::Uuid;

use crate::candidates::identity::DigestKeys;
use crate::candidates::{self, effective_profile};
use crate::country_packs::{
    CountryCode, CountryPackRegistry, NoticeKind, NoticeLocale, NoticeValues, PrivacyProfile,
    Purpose, RightsDeadlines,
};
use crate::db::DbError;
use crate::portal::{PortalPrincipal, ProofGrade, portal_path};
use crate::privacy::ai_audit::{self, AiEvaluationSummary, EvaluationCursor, EvaluationPage};
use crate::privacy::audit::ReceivedVia;
use crate::privacy::consents::ConsentState;
use crate::privacy::notice_minimums::country_min_notice_versions;
use crate::privacy::registry::{CandidateRef, CurrentKeys};
use crate::privacy::requests::{RequestKind, RequestStatus};
use crate::repo;
use crate::repo::business_units::BusinessUnit;
use crate::repo::candidates::Candidate;
use crate::repo::organizations::Organization;
use crate::repo::phone_state::GrantRefusal;
use crate::repo::privacy_requests;
use crate::resumes;
use crate::tenancy::TenantTx;

/// How many AI evaluations the overview holds; the older ones are read page by page.
pub const LATEST_EVALUATIONS: u32 = 50;

/// The records a portal response is built from, read in the principal's tenant transaction.
pub(crate) struct PortalContext {
    pub organization: Organization,
    pub unit: BusinessUnit,
    pub candidate: Candidate,
    pub profile: PrivacyProfile,
    /// The minimum notice versions of the unit's country, as the guard reads them.
    min_versions: BTreeMap<Purpose, u32>,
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
        Self::for_candidate(tx, candidate).await
    }

    pub(crate) async fn for_candidate(
        tx: &mut TenantTx,
        candidate: Candidate,
    ) -> Result<Option<Self>, DbError> {
        let Some(unit) = repo::business_units::get(tx, candidate.business_unit_id).await? else {
            return Ok(None);
        };
        let Some(organization) = repo::organizations::current(tx).await? else {
            return Ok(None);
        };
        let unit_country = CountryCode::parse(&unit.country_code).ok_or_else(|| {
            DbError::Query("a business unit holds an unknown country code".into())
        })?;
        let profile = effective_profile(unit_country, candidate.country);
        let min_versions = country_min_notice_versions(tx, unit_country).await?;
        Ok(Some(Self {
            organization,
            unit,
            candidate,
            profile,
            min_versions,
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
            privacy_contact: self.unit.privacy_contact_email.clone().unwrap_or_default(),
            retention_days: candidates::retention_days(&self.profile, self.unit.retention_days),
            portal_url,
        }
    }

    /// The minimum notice version in force for `purpose` (ADR 0012 section 5).
    pub(crate) fn min_valid_version(&self, purpose: Purpose) -> u32 {
        self.min_versions.get(&purpose).copied().unwrap_or(1)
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
    /// `None` in a phone session, at every tier (ADR 0010 section 5).
    pub retention_until: Option<Timestamp>,
    /// `None` when the profile has no legal hold, and in a phone session.
    pub legal_hold_until: Option<Timestamp>,
}

/// The candidate's own fields. Personal data: shown only to the candidate.
#[derive(Clone, PartialEq, Eq)]
pub struct PortalCandidate {
    pub full_name: String,
    /// `None` for a candidate who holds no email (ADR 0010 section 1).
    pub email: Option<String>,
    pub phone: Option<String>,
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
    /// How a request staff recorded arrived; `None` for one filed in the portal.
    pub received_via: Option<ReceivedVia>,
    pub created_at: Timestamp,
    /// `None` in a phone session: a date computed from the unit's profile alone would differ
    /// from the date the organization works to.
    pub due_at: Option<Timestamp>,
    pub completed_at: Option<Timestamp>,
    /// `None` in a phone session, which learns neither that an answer exists nor its text.
    pub has_response: Option<bool>,
    /// Set on a completed export; `None` in a phone session.
    pub completeness: Option<crate::fast_apply::ExportCompleteness>,
}

/// Everything the portal home shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortalOverview {
    /// `link` (`email_link`), `phone_code` or `recovery_code`.
    pub signed_in_with: &'static str,
    /// Whether the portal should offer the grant (the grant gate would not refuse it now).
    pub can_grant_consent: bool,
    /// `not_enrolled`, `sign_in_again` or `shared_number`; `None` when a grant is possible.
    pub grant_blocked_reason: Option<&'static str>,
    /// `None` on an unenrolled phone: a stranger who holds a typed or reassigned number sees no
    /// name, email or phone.
    pub candidate: Option<PortalCandidate>,
    pub controller: Controller,
    pub profile: ProfileSummary,
    pub notices: BTreeMap<NoticeKind, RenderedNotice>,
    pub consents: BTreeMap<Purpose, ConsentState>,
    /// The AI evaluations of the candidate's data, newest first (from the AI audit log). `None` in
    /// a phone session.
    pub ai_evaluations: Option<Vec<AiEvaluationSummary>>,
    /// Where the older evaluations start, when there are more than [`LATEST_EVALUATIONS`].
    pub ai_evaluations_next: Option<EvaluationCursor>,
    pub requests: Vec<RequestSummary>,
}

/// The principal's candidate at `now`, with the keys they hold.
async fn reader(
    tx: &mut TenantTx,
    principal: &PortalPrincipal,
    now: Timestamp,
) -> Result<(CandidateRef, CurrentKeys), DbError> {
    let candidate =
        repo::candidates::get(tx, principal.business_unit_id, principal.candidate_id).await?;
    let contact = candidate.as_ref();
    let current = CurrentKeys::of(
        &principal.keys,
        tx.organization_id(),
        contact.and_then(|candidate| candidate.email.as_deref()),
        contact.and_then(|candidate| candidate.phone.as_deref()),
    );
    let reference = CandidateRef {
        business_unit_id: principal.business_unit_id,
        candidate_id: principal.candidate_id,
        at: now,
    };
    Ok((reference, current))
}

/// The review and dispute requests the principal's candidate does not read at `now`.
pub async fn withheld_requests(
    tx: &mut TenantTx,
    principal: &PortalPrincipal,
    now: Timestamp,
) -> Result<HashSet<Uuid>, DbError> {
    let (reference, current) = reader(tx, principal, now).await?;
    resumes::privacy::withheld_requests(tx, &reference, &current).await
}

/// Whether the request `id` is one `candidate` does not read at `now`, asked with no session:
/// no message announces such a request. The caller holds the candidate's lock.
pub async fn withheld_from(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    candidate: &Candidate,
    id: Uuid,
    now: Timestamp,
) -> Result<bool, DbError> {
    let current = CurrentKeys::of(
        keys,
        tx.organization_id(),
        candidate.email.as_deref(),
        candidate.phone.as_deref(),
    );
    let reference = CandidateRef {
        business_unit_id: candidate.business_unit_id,
        candidate_id: candidate.id,
        at: now,
    };
    let withheld = resumes::privacy::withheld_requests(tx, &reference, &current).await?;
    Ok(withheld.contains(&id))
}

/// Whether `entry` is tied to a document under an address the candidate no longer holds.
pub async fn under_previous_address(
    tx: &mut TenantTx,
    principal: &PortalPrincipal,
    now: Timestamp,
    entry: Uuid,
) -> Result<bool, DbError> {
    let (reference, current) = reader(tx, principal, now).await?;
    let previous =
        resumes::privacy::previous_address_entries(tx, &reference, &current, &[entry]).await?;
    Ok(previous.contains(&entry))
}

/// Up to `limit` AI evaluations the principal's candidate reads at `now`, after `after`, newest
/// first. It reads the history page by page until it has one more than `limit`, so entries under
/// a previous address shorten no page.
pub async fn evaluations(
    tx: &mut TenantTx,
    principal: &PortalPrincipal,
    now: Timestamp,
    after: Option<EvaluationCursor>,
    limit: u32,
) -> Result<EvaluationPage, DbError> {
    let (reference, current) = reader(tx, principal, now).await?;
    let wanted = limit as usize;
    let mut after = after;
    let mut items: Vec<AiEvaluationSummary> = Vec::new();
    loop {
        let page = ai_audit::for_candidate(
            tx,
            principal.business_unit_id,
            principal.candidate_id,
            after,
            (limit + 1).max(LATEST_EVALUATIONS),
        )
        .await?;
        let ids: Vec<Uuid> = page.items.iter().map(|item| item.id.as_uuid()).collect();
        let previous =
            resumes::privacy::previous_address_entries(tx, &reference, &current, &ids).await?;
        items.extend(
            page.items
                .into_iter()
                .filter(|item| !previous.contains(&item.id.as_uuid())),
        );
        after = page.next;
        if items.len() > wanted || after.is_none() {
            break;
        }
    }
    let more = items.len() > wanted;
    items.truncate(wanted);
    let next = items.last().filter(|_| more).map(|last| EvaluationCursor {
        occurred_at_micros: last.occurred_at.as_microsecond(),
        id: last.id.as_uuid(),
    });
    Ok(EvaluationPage { items, next })
}

/// The overview of the principal's candidate at `now`, with links under `public_origin`.
/// `None` when the candidate is gone or anonymized.
///
/// What it holds follows the session's proof (ADR 0010 section 5): a link session reads all of
/// it; a phone session reads the unit's own policy only, the notices in `phone_locale` with the
/// neutral retention sentence, no AI evaluations, no retention date, no request deadline or
/// text, and its candidate fields only on an enrolled phone. `phone_locale` is ignored in a link
/// session.
pub async fn overview(
    tx: &mut TenantTx,
    principal: &PortalPrincipal,
    now: Timestamp,
    public_origin: &str,
    phone_locale: Option<NoticeLocale>,
) -> Result<Option<PortalOverview>, DbError> {
    let Some(context) = PortalContext::load(tx, principal, false).await? else {
        return Ok(None);
    };
    let Some(fields) = context.candidate.fields() else {
        return Ok(None);
    };
    let phone_proof = principal.proof.phone_issue_seq();
    // A phone session knows the business unit's own profile only, never what staff set for the
    // candidate (the residence).
    let unit_profile = phone_proof.map(|_| {
        let country = CountryCode::parse(&context.unit.country_code)
            .expect("the context loaded this unit's country");
        CountryPackRegistry::privacy_profile(country)
    });
    let profile = unit_profile.as_ref().unwrap_or(&context.profile);
    let locale = match phone_proof {
        Some(_) => phone_locale.unwrap_or(NoticeLocale::EnUs),
        None => fields.locale,
    };
    let values = context.notice_values(public_origin);
    let notices = NoticeKind::ALL
        .into_iter()
        .map(|kind| {
            let notice = profile.notices.get(kind, locale);
            let text = match phone_proof {
                Some(_) => notice.render_neutral(&values),
                None => notice.render(&values),
            };
            (
                kind,
                RenderedNotice {
                    version: notice.version(),
                    sha256: notice.sha256_hex(),
                    text,
                },
            )
        })
        .collect();
    let standing = match phone_proof {
        Some(issue_seq) => Some(
            repo::phone_state::standing(
                tx,
                principal.business_unit_id,
                principal.candidate_id,
                issue_seq,
                now,
                false,
            )
            .await?,
        ),
        None => None,
    };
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
    let withheld = withheld_requests(tx, principal, now).await?;
    let (ai_evaluations, ai_evaluations_next) = match phone_proof {
        Some(_) => (None, None),
        None => {
            let page = evaluations(tx, principal, now, None, LATEST_EVALUATIONS).await?;
            (Some(page.items), page.next)
        }
    };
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
    .filter(|request| !withheld.contains(&request.id))
    .map(|request| RequestSummary {
        id: request.id,
        kind: request.kind,
        status: request.status,
        received_via: request.intake.received_via,
        created_at: request.created_at,
        due_at: phone_proof.is_none().then_some(request.due_at),
        completed_at: request.completed_at,
        has_response: phone_proof.is_none().then(|| request.response.is_some()),
        completeness: request.completeness.filter(|_| phone_proof.is_none()),
    })
    .collect();
    let legal_hold_days = context.profile.legal_hold_days;
    let (signed_in_with, can_grant_consent, grant_blocked_reason) =
        match (principal.proof, standing) {
            (ProofGrade::EmailLink, _) | (_, None) => ("email_link", true, None),
            (grade, Some(standing)) => {
                let reason = standing.refusal.map(|refusal| match refusal {
                    GrantRefusal::SharedNumber
                        if !matches!(grade, ProofGrade::RecoveryCode { .. }) =>
                    {
                        "shared_number"
                    }
                    _ if !standing.enrolled => "not_enrolled",
                    GrantRefusal::NotEnrolled => "sign_in_again",
                    GrantRefusal::SharedNumber => "not_enrolled",
                });
                let method = if matches!(grade, ProofGrade::RecoveryCode { .. }) {
                    "recovery_code"
                } else {
                    "phone_code"
                };
                (method, reason.is_none(), reason)
            }
        };
    let candidate_visible = standing.is_none_or(|standing| standing.enrolled);
    Ok(Some(PortalOverview {
        signed_in_with,
        can_grant_consent,
        grant_blocked_reason,
        candidate: candidate_visible.then_some(PortalCandidate {
            full_name: fields.full_name,
            email: fields.email,
            phone: fields.phone,
            locale: fields.locale,
        }),
        controller: Controller {
            organization_name: context.organization.name.clone(),
            business_unit_name: context.unit.name.clone(),
            country_code: context.unit.country_code.clone(),
            privacy_contact_email: context.unit.privacy_contact_email.clone(),
        },
        profile: ProfileSummary {
            response_days: profile.response_days,
            retention_until: phone_proof
                .is_none()
                .then_some(context.candidate.retention_until),
            legal_hold_until: (phone_proof.is_none() && legal_hold_days > 0).then(|| {
                candidates::retention_until(context.candidate.last_activity_at, legal_hold_days)
            }),
        },
        notices,
        consents,
        ai_evaluations,
        ai_evaluations_next,
        requests,
    }))
}
