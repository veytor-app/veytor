//! The candidate data registry's claim on the spam tables (analytics and spam spec §8.9).
//!
//! An export lists the candidate's own cluster entries: no other member, fingerprint, or bucket.
//! An entry of an application confirmed under an address the candidate no longer holds is left
//! out and counted. Erasure deletes the candidate's fingerprints and member rows and rewrites
//! the totals of the clusters they were in.

use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

use crate::db::DbError;
use crate::fast_apply::ContactKeyKind;
use crate::privacy::ExportAudience;
use crate::privacy::registry::{
    CandidateDataProvider, CandidateRef, CurrentKeys, ExportSection, PrivacyError,
};
use crate::repo::{self, spam_clusters, tenant_sql};
use crate::storage::ObjectKey;
use crate::tenancy::TenantTx;

pub(crate) const PROVIDER: SpamClusters = SpamClusters;

pub(crate) struct SpamClusters;

/// Each membership with the digests its application's confirmed submissions were proven by.
const ENTRIES: &str = "\
SELECT k.status, m.reasons, m.outcome, j.title,
    (extract(epoch FROM m.added_at) * 1000000)::bigint AS added_at,
    COALESCE((SELECT array_agg(s.contact_key_kind) FROM application_submissions s
        WHERE s.organization_id = m.organization_id AND s.business_unit_id = m.business_unit_id
            AND s.application_id = m.application_id AND s.confirmed_at IS NOT NULL), '{}')
        AS key_kinds,
    COALESCE((SELECT array_agg(s.contact_key_digest) FROM application_submissions s
        WHERE s.organization_id = m.organization_id AND s.business_unit_id = m.business_unit_id
            AND s.application_id = m.application_id AND s.confirmed_at IS NOT NULL), '{}')
        AS key_digests
FROM spam_cluster_members m
JOIN spam_clusters k ON k.organization_id = m.organization_id AND k.id = m.cluster_id
JOIN jobs j ON j.organization_id = m.organization_id
    AND j.business_unit_id = m.business_unit_id AND j.id = m.job_id
WHERE /*tenant*/m.organization_id = $1 AND m.business_unit_id = $2 AND m.candidate_id = $3
ORDER BY m.added_at, m.application_id, m.cluster_id";

/// Held in ascending order, after the candidate (ADR 0021 A3).
const LOCK_CLUSTERS: &str = "\
SELECT id FROM spam_clusters
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id IN (
    SELECT cluster_id FROM spam_cluster_members
    WHERE organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3)
ORDER BY id
FOR UPDATE";

const DELETE_MEMBERS: &str = "DELETE FROM spam_cluster_members
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3";

const DELETE_FINGERPRINTS: &str = "DELETE FROM resume_fingerprints
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3";

fn held(current: &CurrentKeys, kind: &str, digest: &[u8]) -> bool {
    let held = match ContactKeyKind::parse(kind) {
        Some(ContactKeyKind::Email) => current.email,
        Some(ContactKeyKind::Phone) => current.phone,
        None => None,
    };
    held.is_some_and(|held| held[..] == digest[..])
}

async fn export(
    tx: &mut TenantTx,
    candidate: &CandidateRef,
    current: &CurrentKeys,
) -> Result<ExportSection, DbError> {
    let rows = sqlx::query(&tenant_sql(ENTRIES))
        .bind(tx.organization_id().as_uuid())
        .bind(candidate.business_unit_id.as_uuid())
        .bind(candidate.candidate_id.as_uuid())
        .fetch_all(tx.conn())
        .await?;
    let mut entries = Vec::new();
    let mut omitted = 0_u64;
    for row in &rows {
        let kinds: Vec<String> = row.try_get("key_kinds")?;
        let digests: Vec<Vec<u8>> = row.try_get("key_digests")?;
        if !kinds
            .iter()
            .zip(&digests)
            .all(|(kind, digest)| held(current, kind, digest))
        {
            omitted += 1;
            continue;
        }
        entries.push(json!({
            "job_title": row.try_get::<String, _>("title")?,
            "status": row.try_get::<String, _>("status")?,
            "reasons": row.try_get::<Vec<String>, _>("reasons")?,
            "outcome": row.try_get::<Option<String>, _>("outcome")?,
            "added_at": repo::from_micros(row.try_get("added_at")?).to_string(),
        }));
    }
    let omitted: Vec<Value> = (omitted > 0)
        .then(|| {
            json!({
                "section": "spam_clusters",
                "count": omitted,
                "reason": "confirmed_under_previous_address",
            })
        })
        .into_iter()
        .collect();
    Ok(ExportSection::from_iter([
        ("spam_clusters".into(), Value::Array(entries)),
        ("omitted".into(), Value::Array(omitted)),
    ]))
}

async fn erase(tx: &mut TenantTx, candidate: &CandidateRef) -> Result<(), DbError> {
    let organization = tx.organization_id().as_uuid();
    let unit = candidate.business_unit_id;
    let clusters: Vec<Uuid> = sqlx::query_scalar(&tenant_sql(LOCK_CLUSTERS))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(candidate.candidate_id.as_uuid())
        .fetch_all(tx.conn())
        .await?;
    for statement in [DELETE_MEMBERS, DELETE_FINGERPRINTS] {
        sqlx::query(&tenant_sql(statement))
            .bind(organization)
            .bind(unit.as_uuid())
            .bind(candidate.candidate_id.as_uuid())
            .execute(tx.conn())
            .await?;
    }
    spam_clusters::recount(tx, unit, &clusters, true, candidate.at).await
}

impl CandidateDataProvider for SpamClusters {
    fn tables(&self) -> &'static [&'static str] {
        &["spam_cluster_members", "resume_fingerprints"]
    }

    fn export<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        candidate: &'a CandidateRef,
        _audience: &'a ExportAudience,
        current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<ExportSection, PrivacyError>> {
        Box::pin(async move { Ok(export(tx, candidate, current).await?) })
    }

    fn erase<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        candidate: &'a CandidateRef,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<Vec<ObjectKey>, PrivacyError>> {
        Box::pin(async move {
            erase(tx, candidate).await?;
            Ok(Vec::new())
        })
    }
}
