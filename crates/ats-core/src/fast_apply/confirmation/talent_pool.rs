//! The confirmation of a talent pool submission: a submission without a job
//! (career-builder-v2 §5.4). It makes or finds the candidate, writes the resume, and records the
//! consents. It makes no application, so it moves through no pipeline.
//!
//! The `talent_pool` consent is the only purpose of such a submission: nothing is stored on a
//! candidate unless that consent can be granted.

use jiff::{SignedDuration, Timestamp};

use super::{
    ConfirmError, Confirmation, Confirmed, Confirming, Found, Proven, Stop, current_notice, via,
    write_document,
};
use crate::candidates;
use crate::country_packs::CountryCode;
use crate::country_packs::privacy::Purpose;
use crate::db::DbError;
use crate::fast_apply::dispose;
use crate::ids::{BusinessUnitId, CandidateId};
use crate::pipeline::applications;
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject};
use crate::repo::{self, micros, tenant_sql};
use crate::tenancy::TenantTx;

/// The confirmed talent pool submissions one candidate holds at most in [`LIMIT_WINDOW`].
pub const TALENT_POOL_SUBMISSIONS_PER_CANDIDATE: i64 = 5;

/// The period [`TALENT_POOL_SUBMISSIONS_PER_CANDIDATE`] counts over: 30 days.
const LIMIT_WINDOW: SignedDuration = SignedDuration::from_hours(30 * 24);

const RECENT_COUNT: &str = "SELECT count(*) FROM application_submissions
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
  AND job_id IS NULL AND confirmed_at > to_timestamp($4::float8 / 1000000)";

impl Confirming<'_> {
    /// Writes the confirmation of a submission without a job, whose holder was read under its
    /// lock. The caller commits, also on [`Stop::Dropped`].
    pub(super) async fn complete_talent_pool(
        &self,
        tx: &mut TenantTx,
        proven: &Proven,
        found: Found,
    ) -> Result<Confirmation, Stop> {
        let Found {
            id,
            submission,
            holder,
            now,
            ..
        } = found;
        let unit = proven.unit;

        let refused = if repo::business_units::is_archived(tx, unit).await? {
            Some(("unit_archived", ConfirmError::UnitArchived))
        } else if !self
            .can_grant(tx, unit, holder, &submission.pending)
            .await?
        {
            Some(("consent", ConfirmError::NoticeChanged))
        } else if self.over_limit(tx, unit, holder, now).await? {
            Some(("cap", ConfirmError::SubmissionCap))
        } else {
            None
        };
        if let Some((reason, error)) = refused {
            dispose::unconfirmed(tx, id.as_uuid(), now).await?;
            self.audit_talent_pool_drop(tx, unit, reason, now).await?;
            return Err(Stop::Dropped(error));
        }

        let (candidate, created) = match holder {
            Some(candidate) => {
                let candidate = repo::candidates::get_for_update(tx, unit, candidate)
                    .await?
                    .ok_or(ConfirmError::NotFound)?;
                applications::record_activity(tx, unit, &candidate, now).await?;
                (candidate, false)
            }
            None => (
                self.create_candidate(tx, proven, &submission, now).await?,
                true,
            ),
        };
        let (document, object_key) =
            write_document(tx, unit, candidate.id, None, &submission.upload, now).await?;
        let consent = self
            .consent(tx, proven, &candidate, created, &submission, now)
            .await?;
        self.mark_confirmed(
            tx,
            proven,
            &Confirmed {
                id,
                submission: &submission,
                candidate: &candidate,
                created,
                document,
                object_key: &object_key,
                application: None,
                now,
            },
        )
        .await?;
        self.audit(
            tx,
            unit,
            candidate.id,
            AuditEvent::TalentPoolSubmissionConfirmed {
                confirmed_via: via(proven.method).as_str(),
            },
            now,
        )
        .await?;
        if created {
            self.audit(tx, unit, candidate.id, AuditEvent::CandidateCreated, now)
                .await?;
        }
        self.settle_candidate(tx, proven, &candidate, created, document, &consent, now)
            .await?;
        Ok(consent.into_confirmation(now))
    }

    /// Whether the ticked `talent_pool` consent can still be granted to `holder`, or to the
    /// candidate the confirmation would create.
    async fn can_grant(
        &self,
        tx: &mut TenantTx,
        unit: BusinessUnitId,
        holder: Option<CandidateId>,
        pending: &[crate::fast_apply::PendingConsent],
    ) -> Result<bool, ConfirmError> {
        let Some(ticked) = pending
            .iter()
            .find(|consent| consent.purpose == Purpose::TalentPool)
        else {
            return Ok(false);
        };
        let controller = repo::business_units::get(tx, unit)
            .await?
            .ok_or(ConfirmError::NotFound)?;
        let country = CountryCode::parse(&controller.country_code)
            .ok_or_else(|| DbError::Query("invalid business-unit country".into()))?;
        let profile = candidates::effective_profile(country, None);
        if current_notice(&profile, ticked).is_none() {
            return Ok(false);
        }
        Ok(match holder {
            Some(holder) => !repo::privacy_requests::erasure_scheduled(tx, unit, holder).await?,
            None => true,
        })
    }

    async fn over_limit(
        &self,
        tx: &mut TenantTx,
        unit: BusinessUnitId,
        holder: Option<CandidateId>,
        now: Timestamp,
    ) -> Result<bool, DbError> {
        let Some(holder) = holder else {
            return Ok(false);
        };
        let since = now.checked_sub(LIMIT_WINDOW).unwrap_or(Timestamp::MIN);
        let recent: i64 = sqlx::query_scalar(&tenant_sql(RECENT_COUNT))
            .bind(tx.organization_id().as_uuid())
            .bind(unit.as_uuid())
            .bind(holder.as_uuid())
            .bind(micros(since))
            .fetch_one(tx.conn())
            .await?;
        Ok(recent >= TALENT_POOL_SUBMISSIONS_PER_CANDIDATE)
    }

    async fn audit_talent_pool_drop(
        &self,
        tx: &mut TenantTx,
        unit: BusinessUnitId,
        reason: &'static str,
        at: Timestamp,
    ) -> Result<(), DbError> {
        repo::audit_logs::append(
            tx,
            &NewAuditEntry {
                business_unit_id: Some(unit),
                actor: Actor::System,
                subject: Subject::BusinessUnit(unit),
                event: AuditEvent::TalentPoolSubmissionDropped { reason },
                trace_id: self.trace_id.clone(),
                occurred_at: at,
            },
        )
        .await?;
        Ok(())
    }
}
