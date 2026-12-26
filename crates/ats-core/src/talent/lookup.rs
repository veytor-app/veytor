//! The lookup by identity key in the talent pool (spec §7.2a): one exact lookup per key kind the
//! text normalizes as, then only the holders who are in the pool at this instant. It reads no
//! AI-derived data, calls no provider and writes no AI audit row. The key is never stored or
//! logged.

use std::time::Duration;

use jiff::Timestamp;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::page::{Contact, in_pool, take_search};
use crate::candidates::identity::{DigestKeys, KeyKind, LookupQuery};
use crate::country_packs::CountryCode;
use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId, OrganizationId};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject, TraceId};
use crate::repo::{self, tenant_sql};
use crate::tenancy::{TenantScope, TenantTx};

/// One request. It holds the typed key, so it has no `Debug`.
pub struct LookupRequest<'a> {
    pub organization_id: OrganizationId,
    pub business_unit_id: BusinessUnitId,
    /// The unit's country, in which a national phone number is read.
    pub country: CountryCode,
    pub actor: Actor,
    pub key: &'a str,
    pub trace_id: Option<TraceId>,
}

#[derive(Debug, thiserror::Error)]
pub enum LookupError {
    /// The searches and lookups of one user share one limit.
    #[error("too many searches")]
    RateLimited(Duration),
    #[error(transparent)]
    Database(#[from] DbError),
}

/// A holder of a key. Candidate PII, so it has no `Debug`.
pub struct KeyMatch {
    pub key: KeyKind,
    pub candidate_id: CandidateId,
    pub contact: Contact,
}

pub struct Lookup {
    /// The kinds the text reads as. It says nothing about any candidate.
    pub key_kinds: Vec<KeyKind>,
    pub matches: Vec<KeyMatch>,
}

pub struct TalentLookup<'a> {
    pub pool: &'a PgPool,
    pub digest_keys: &'a DigestKeys,
    pub lock_timeout: Duration,
}

impl TalentLookup<'_> {
    /// `visible` says which keys the caller sees unmasked on a candidate of the unit: a key
    /// they do not see matches nothing (ADR 0010 section 3).
    pub async fn lookup(
        &self,
        request: LookupRequest<'_>,
        visible: impl Fn(KeyKind) -> bool,
        now: Timestamp,
    ) -> Result<Lookup, LookupError> {
        take_search(self.pool, request.organization_id, request.actor, now)
            .await?
            .map_err(LookupError::RateLimited)?;
        let query = LookupQuery::parse(
            request.key,
            request.country,
            request.organization_id,
            self.digest_keys,
        );
        let key_kinds: Vec<KeyKind> = KeyKind::ALL
            .into_iter()
            .filter(|kind| match kind {
                KeyKind::Email => query.email.is_some(),
                KeyKind::Phone => query.phone.is_some(),
                KeyKind::TaxId => !query.tax_id_digests.is_empty(),
                KeyKind::LinkedinUrl => query.linkedin_url.is_some(),
            })
            .collect();

        let unit = request.business_unit_id;
        let mut tx = TenantTx::begin_guarded(
            self.pool,
            &TenantScope::new(request.organization_id),
            self.lock_timeout,
        )
        .await?;
        let holders = repo::candidates::lookup_by_key(&mut tx, unit, &query, &visible).await?;
        let ids: Vec<Uuid> = holders
            .iter()
            .map(|holder| holder.candidate_id.as_uuid())
            .collect();
        let organization = tx.organization_id().as_uuid();
        let mut profiles = Vec::new();
        for row in sqlx::query(&tenant_sql(
            "SELECT candidate_id, talent_pool_grant_id, ai_scoring_grant_id
             FROM talent_profiles
             WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2
               AND candidate_id = ANY($3)",
        ))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(&ids)
        .fetch_all(tx.conn())
        .await
        .map_err(DbError::from)?
        {
            let column = |name| row.try_get::<Uuid, _>(name).map_err(DbError::from);
            profiles.push((
                CandidateId::from_uuid(column("candidate_id")?),
                [
                    column("talent_pool_grant_id")?,
                    column("ai_scoring_grant_id")?,
                ],
            ));
        }
        let pooled = in_pool(&mut tx, unit, &profiles, now).await?;
        // Read under the locks of the check. The key may have changed hands since the first
        // lookup, which locked nothing.
        let still = repo::candidates::lookup_by_key(&mut tx, unit, &query, &visible).await?;
        let candidates = repo::candidates::get_many(&mut tx, unit, &ids).await?;
        let mut matches = Vec::new();
        for holder in holders {
            let holds = still
                .iter()
                .any(|h| h.candidate_id == holder.candidate_id && h.key == holder.key);
            if !holds || !pooled.contains_key(&holder.candidate_id) {
                continue;
            }
            let Some(candidate) = candidates.iter().find(|c| c.id == holder.candidate_id) else {
                continue;
            };
            matches.push(KeyMatch {
                key: holder.key,
                candidate_id: holder.candidate_id,
                contact: Contact::of(candidate),
            });
        }
        matches.sort_by_key(|found| found.key);

        repo::audit_logs::append(
            &mut tx,
            &NewAuditEntry {
                business_unit_id: Some(unit),
                actor: request.actor,
                subject: Subject::BusinessUnit(unit),
                event: AuditEvent::TalentPoolKeyLookedUp {
                    key_kinds: key_kinds.clone(),
                    candidate_ids: matches.iter().map(|found| found.candidate_id).collect(),
                },
                trace_id: request.trace_id,
                occurred_at: now,
            },
        )
        .await?;
        tx.commit().await?;
        Ok(Lookup { key_kinds, matches })
    }
}
