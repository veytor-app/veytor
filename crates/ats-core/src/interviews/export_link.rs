//! Candidate export recording links. A replacement upload cannot reuse an old link.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Map, Value};
use sqlx::PgPool;
use subtle::ConstantTimeEq;
use uuid::Uuid;

use super::recording::{self, Playback};
use super::transcripts::Error;
use crate::candidates::identity::DigestKeys;
use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId, OrganizationId};
use crate::repo::tenant_sql;
use crate::tenancy::{TenantScope, TenantTx};

struct Link {
    org: OrganizationId,
    request: Uuid,
    interview: Uuid,
}

impl Link {
    fn mac(&self, keys: &DigestKeys, key: &str) -> [u8; 32] {
        keys.recording_export_mac(self.org, self.request, self.interview, key)
    }

    fn encode(&self, keys: &DigestKeys, key: &str) -> String {
        let mut bytes = Vec::with_capacity(80);
        bytes.extend_from_slice(self.org.as_uuid().as_bytes());
        bytes.extend_from_slice(self.request.as_bytes());
        bytes.extend_from_slice(self.interview.as_bytes());
        bytes.extend_from_slice(&self.mac(keys, key));
        URL_SAFE_NO_PAD.encode(bytes)
    }
}

pub(crate) async fn add_links(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    request: Uuid,
    keys: &DigestKeys,
    head: &mut Map<String, Value>,
) -> Result<(), DbError> {
    let Some(entries) = head
        .get_mut("recorded_interviews")
        .and_then(Value::as_array_mut)
    else {
        return Ok(());
    };
    if !entries.iter().any(|entry| entry["recording"].is_object()) {
        return Ok(());
    }
    let org = tx.organization_id();
    let files: std::collections::HashMap<Uuid, String> =
        sqlx::query_as(&tenant_sql(super::privacy::before_withdrawal!(
            "SELECT id, recording_object_key FROM interviews i
         WHERE /*tenant*/i.organization_id = $1 AND i.business_unit_id = $2 AND i.candidate_id = $3
           AND i.recording_object_key IS NOT NULL AND i.status <> 'purged'"
        )))
        .bind(org.as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .fetch_all(tx.conn())
        .await?
        .into_iter()
        .collect();
    for entry in entries {
        let Some(id) = entry["id"].as_str().and_then(|id| Uuid::parse_str(id).ok()) else {
            continue;
        };
        if let Some(key) = files.get(&id) {
            let token = Link {
                org,
                request,
                interview: id,
            }
            .encode(keys, key);
            entry["recording"]["url"] =
                Value::String(format!("/v1/export-files/interview-recording/{token}"));
        }
    }
    Ok(())
}

pub async fn resolve(
    pool: &PgPool,
    keys: &DigestKeys,
    token: &str,
    clock: &(dyn Fn() -> jiff::Timestamp + Sync),
) -> Result<(OrganizationId, Playback), Error> {
    if token.len() != 107 {
        return Err(Error::NotFound);
    }
    let bytes = URL_SAFE_NO_PAD.decode(token).map_err(|_| Error::NotFound)?;
    let id = |offset| Uuid::from_slice(&bytes[offset..offset + 16]).map_err(|_| Error::NotFound);
    let link = Link {
        org: OrganizationId::from_uuid(id(0)?),
        request: id(16)?,
        interview: id(32)?,
    };
    let mut tx = TenantTx::begin_read_snapshot(pool, &TenantScope::new(link.org)).await?;
    let row: Option<(Uuid,Uuid,String,String,i64)> = sqlx::query_as(&tenant_sql(super::privacy::before_withdrawal!(
        "SELECT i.business_unit_id, i.candidate_id, i.recording_object_key, i.recording_content_kind, i.recording_size_bytes
         FROM interviews i JOIN privacy_requests r
           ON r.organization_id = i.organization_id AND r.business_unit_id = i.business_unit_id
           AND r.candidate_id = i.candidate_id
         WHERE /*tenant*/i.organization_id = $1 AND r.id = $2 AND i.id = $3
           AND r.kind = 'export' AND r.status = 'completed'
           AND r.completed_at <= statement_timestamp()
           AND r.completed_at > statement_timestamp() - interval '1 hour'
           AND i.status <> 'purged' AND i.recording_object_key IS NOT NULL"
    ))).bind(link.org.as_uuid()).bind(link.request).bind(link.interview)
        .fetch_optional(tx.conn()).await?;
    let Some((unit, candidate, key, media, size)) = row else {
        return Err(Error::NotFound);
    };
    if !bool::from(link.mac(keys, &key).ct_eq(&bytes[48..])) {
        return Err(Error::NotFound);
    }
    recording::require_playback_consent(
        &mut tx,
        BusinessUnitId::from_uuid(unit),
        CandidateId::from_uuid(candidate),
        clock(),
    )
    .await?;
    let file = recording::playback(link.org.as_uuid(), key, media, size)?;
    tx.commit().await?;
    Ok((link.org, file))
}
