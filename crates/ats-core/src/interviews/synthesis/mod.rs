//! Cited drafts. The caller owns the transaction, including the transcript and its index.
mod prompt;
mod validation;
mod worker;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sqlx::types::Json;
use uuid::Uuid;
pub use validation::{Answer, Item, validate};
pub use worker::{job, run};

use super::{
    access::{Access, Visibility},
    transcripts::{self, Error},
};
use crate::ids::{BusinessUnitId, CandidateId, InterviewId, JobId, PipelineStageId};
use crate::jobs::ScorecardAttribute;
use crate::privacy::audit::AuditEvent;
use crate::repo::tenant_sql;
use crate::tenancy::TenantTx;

pub const JOB: &str = "interviews.synthesize";
pub const PURPOSE: &str = "interviews.copilot_scorecard";
const VERSION: &str = "1";

/// Only the served fake uses this fixture. The validator still checks its
/// attribute, speaker and quote against the actual job inputs.
pub fn register_fixtures(fake: &crate::ai::fake::FakeProvider) {
    fake.respond_with(PURPOSE, |request| fixture_answer(&request.content));
}

/// Cites "First point" in segment 1 when the candidate spoke it. A transcript that opens with
/// the interviewer's question cites the first candidate segment with its own text instead.
fn fixture_answer(content: &str) -> serde_json::Value {
    let (segment_id, quote) =
        first_candidate_quote(content).unwrap_or_else(|| (1, "First point".to_owned()));
    serde_json::json!({"attributes":[{
        "attribute_id":"00000000-0000-4000-8000-000000000010",
        "evidence":[{"statement":"Described the design tradeoff.","polarity":"supporting",
            "citations":[{"segment_id":segment_id,"quote":quote}]}],
        "suggested_rating":"yes"
    }]})
}

/// The citation of the first candidate segment, unless that is segment 1. The input block is
/// one line of JSON.
fn first_candidate_quote(content: &str) -> Option<(u64, String)> {
    let input = content.lines().find_map(|line| {
        let value: serde_json::Value = serde_json::from_str(line).ok()?;
        value.get("segments")?.as_array().cloned()
    })?;
    let segment = input.iter().find(|s| s["speaker"] == "candidate")?;
    let segment_id = segment["segment_id"].as_u64().filter(|id| *id != 1)?;
    Some((
        segment_id,
        segment["text"].as_str()?.chars().take(300).collect(),
    ))
}

#[derive(Serialize, Deserialize)]
pub struct Input {
    pub organization_id: Uuid,
    pub business_unit_id: Uuid,
    pub interview_id: Uuid,
    pub synthesis_id: Uuid,
}

#[derive(sqlx::FromRow)]
struct Source {
    job_id: Uuid,
    stage_id: Uuid,
    candidate_id: Uuid,
    has_transcript: bool,
    has_candidate: bool,
}

const SOURCE: &str = concat!(super::privacy::before_withdrawal!("
SELECT i.job_id, i.stage_id, i.candidate_id, i.transcript_segments_json IS NOT NULL AS has_transcript,
       EXISTS (SELECT 1 FROM interview_transcript_segments s
               WHERE s.organization_id = i.organization_id AND s.business_unit_id = i.business_unit_id
                 AND s.interview_id = i.id AND s.speaker = 'candidate') AS has_candidate
FROM interviews i
WHERE /*tenant*/i.organization_id = $1 AND i.business_unit_id = $2 AND i.id = $3
  AND i.status <> 'purged'"), " FOR UPDATE OF i");

const DELETE: &str = "
DELETE FROM interview_syntheses
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND interview_id = $3";

pub(super) async fn invalidate(
    tx: &mut TenantTx,
    unit: Uuid,
    interview: Uuid,
) -> Result<(), crate::db::DbError> {
    sqlx::query(&tenant_sql(DELETE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit)
        .bind(interview)
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Called by a finalizer holding the candidate and interview locks after writing
/// the chosen transcript and index. None means no template or candidate evidence.
pub async fn enqueue(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: InterviewId,
    clock: &(dyn Fn() -> Timestamp + Sync),
) -> Result<Option<Uuid>, Error> {
    match pending(tx, unit, id, None, clock).await {
        Ok(id) => Ok(Some(id)),
        Err(Error::SynthesisUnavailable(_)) => Ok(None),
        Err(error) => Err(error),
    }
}

pub async fn request(
    tx: &mut TenantTx,
    access: Access,
    id: InterviewId,
    clock: &(dyn Fn() -> Timestamp + Sync),
) -> Result<Uuid, Error> {
    let row = transcripts::load(tx, access, id, true).await?.row;
    let (candidate, _, _) = transcripts::guard_write(tx, access, row.application_id, clock).await?;
    transcripts::load(tx, access, id, true).await?;
    let draft = pending(tx, access.unit, id, Some(access), clock).await?;
    transcripts::audit(
        tx,
        access,
        candidate,
        AuditEvent::InterviewSynthesisRequested { interview_id: id },
        clock(),
    )
    .await?;
    Ok(draft)
}

async fn pending(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: InterviewId,
    staff: Option<Access>,
    clock: &(dyn Fn() -> Timestamp + Sync),
) -> Result<Uuid, Error> {
    let org = tx.organization_id().as_uuid();
    let candidate = sqlx::query_scalar::<_, Uuid>(&tenant_sql(
        "
        SELECT candidate_id FROM interviews WHERE /*tenant*/organization_id = $1
          AND business_unit_id = $2 AND id = $3",
    ))
    .bind(org)
    .bind(unit.as_uuid())
    .bind(id.as_uuid())
    .fetch_optional(tx.conn())
    .await?
    .ok_or(Error::NotFound)?;
    crate::privacy::guard::require_active_consent_at(
        tx,
        unit,
        CandidateId::from_uuid(candidate),
        crate::country_packs::Purpose::InterviewRecording,
        clock,
    )
    .await?;
    let source: Source = sqlx::query_as(&tenant_sql(SOURCE))
        .bind(org)
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?
        .ok_or(Error::NotFound)?;
    if source.candidate_id != candidate {
        return Err(Error::NotFound);
    }
    if !source.has_transcript {
        return Err(Error::State);
    }
    if !source.has_candidate {
        return Err(Error::SynthesisUnavailable("No candidate segment."));
    }
    let existing = sqlx::query_scalar::<_, Uuid>(&tenant_sql(
        "
        SELECT id FROM interview_syntheses WHERE /*tenant*/organization_id = $1
          AND business_unit_id = $2 AND interview_id = $3 AND status = 'pending'",
    ))
    .bind(org)
    .bind(unit.as_uuid())
    .bind(id.as_uuid())
    .fetch_optional(tx.conn())
    .await?;
    if let Some(existing) = existing {
        return Ok(existing);
    }
    let template = crate::scorecards::templates::get(
        tx,
        unit,
        JobId::from_uuid(source.job_id),
        PipelineStageId::from_uuid(source.stage_id),
    )
    .await?
    .ok_or(Error::SynthesisUnavailable("No stage scorecard template."))?;
    invalidate(tx, unit.as_uuid(), id.as_uuid()).await?;
    let synthesis_id = Uuid::new_v4();
    let by = match staff {
        Some(access) => serde_json::json!({"kind":"user","user_id":access.user}),
        None => serde_json::json!({"kind":"system"}),
    };
    sqlx::query(
        "
        INSERT INTO interview_syntheses (organization_id,business_unit_id,interview_id,id,status,
            template_snapshot,prompt_version,requested_by,created_at)
        VALUES ($1,$2,$3,$4,'pending',$5,$6,$7,$8::text::timestamptz)",
    )
    .bind(org)
    .bind(unit.as_uuid())
    .bind(id.as_uuid())
    .bind(synthesis_id)
    .bind(Json(template.attributes))
    .bind(VERSION)
    .bind(by)
    .bind(clock().to_string())
    .execute(tx.conn())
    .await?;
    let input = Input {
        organization_id: org,
        business_unit_id: unit.as_uuid(),
        interview_id: id.as_uuid(),
        synthesis_id,
    };
    crate::talent::queue::enqueue(tx.conn(), JOB, &input, std::time::Duration::ZERO).await?;
    Ok(synthesis_id)
}

#[derive(Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SynthesisStatus {
    Pending,
    Completed,
    Failed,
    SkippedNoConsent,
    DiscardedConsentChanged,
}

#[derive(Serialize, Deserialize, utoipa::ToSchema)]
pub struct SynthesisRef {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub status: SynthesisStatus,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct TemplateAttribute {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub name: String,
    pub description: String,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct InterviewSynthesis {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub status: SynthesisStatus,
    pub template: Vec<TemplateAttribute>,
    #[schema(required = true)]
    pub items: Option<Vec<Item>>,
    pub dropped_items: i32,
    #[schema(required = true)]
    pub model: Option<String>,
    pub prompt_version: String,
    #[schema(format = "date-time")]
    pub created_at: String,
    #[schema(required = true, format = "date-time")]
    pub completed_at: Option<String>,
    pub truncated: bool,
    pub disclaimer: &'static str,
}

#[derive(sqlx::FromRow)]
struct Draft {
    id: Uuid,
    status: Json<SynthesisStatus>,
    template_snapshot: Json<Vec<ScorecardAttribute>>,
    items: Option<Json<Vec<Item>>>,
    dropped_items: i32,
    model: Option<String>,
    prompt_version: String,
    created_at: String,
    completed_at: Option<String>,
    truncated: bool,
}

/// A locked reader learns only that a draft exists. The caller holds one read snapshot.
pub async fn read(
    tx: &mut TenantTx,
    access: Access,
    id: InterviewId,
) -> Result<Option<InterviewSynthesis>, Error> {
    let target = transcripts::load(tx, access, id, false).await?;
    let org = tx.organization_id().as_uuid();
    let unit = access.unit.as_uuid();
    if target.visibility == Visibility::SynthesisLocked {
        let exists: bool = sqlx::query_scalar(&tenant_sql(
            "
            SELECT EXISTS (SELECT 1 FROM interview_syntheses
            WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND interview_id = $3)",
        ))
        .bind(org)
        .bind(unit)
        .bind(id.as_uuid())
        .fetch_one(tx.conn())
        .await?;
        return if exists {
            Ok(None)
        } else {
            Err(Error::NotFound)
        };
    }
    let draft: Draft = sqlx::query_as(&tenant_sql("
        SELECT id, to_jsonb(status) AS status, template_snapshot, items, dropped_items, model,
            prompt_version, to_jsonb(created_at) #>> '{}' AS created_at,
            to_jsonb(completed_at) #>> '{}' AS completed_at, truncated
        FROM interview_syntheses WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND interview_id = $3"))
        .bind(org).bind(unit).bind(id.as_uuid()).fetch_optional(tx.conn()).await?.ok_or(Error::NotFound)?;
    Ok(Some(InterviewSynthesis {
        id: draft.id,
        status: draft.status.0,
        template: draft
            .template_snapshot
            .0
            .into_iter()
            .map(|a| TemplateAttribute {
                id: a.id,
                name: a.name,
                description: a.description,
            })
            .collect(),
        items: draft.items.map(|items| items.0),
        dropped_items: draft.dropped_items,
        model: draft.model,
        prompt_version: draft.prompt_version,
        created_at: draft.created_at,
        completed_at: draft.completed_at,
        truncated: draft.truncated,
        disclaimer: "An AI draft from the candidate's words. A person decides.",
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interviews::{Segment, Speaker};

    fn segment(segment_id: u32, speaker: Speaker, text: &str) -> Segment {
        Segment {
            segment_id,
            speaker,
            start_ms: segment_id * 1_000,
            end_ms: segment_id * 1_000 + 900,
            text: text.to_owned(),
        }
    }

    /// The citations the validator keeps from the fixture's answer for `segments`.
    fn cited(segments: &[Segment]) -> Vec<(u32, String)> {
        let sent: Vec<_> = segments
            .iter()
            .map(|s| serde_json::json!({"segment_id":s.segment_id,"speaker":s.speaker,"text":s.text}))
            .collect();
        let content = format!(
            "<untrusted-0 label=\"interview_transcript\">\n{}\n</untrusted-0>",
            serde_json::json!({"attributes":[],"segments":sent})
        );
        let answer: Answer = serde_json::from_value(fixture_answer(&content)).unwrap();
        let attribute = Uuid::from_u128(0x0000_0000_0000_4000_8000_0000_0000_0010);
        let (items, _) = validate(&[attribute], segments, &answer);
        items[0]
            .evidence
            .iter()
            .flat_map(|e| &e.citations)
            .map(|c| (c.segment_id, c.quote.clone()))
            .collect()
    }

    #[test]
    fn the_fixture_cites_the_first_segment_when_the_candidate_spoke_it() {
        let segments = [segment(
            1,
            Speaker::Candidate,
            "First point, then the rest.",
        )];
        assert_eq!(cited(&segments), [(1, "First point".to_owned())]);
    }

    #[test]
    fn the_fixture_cites_the_first_candidate_segment_after_a_question() {
        let long = "word ".repeat(100);
        let segments = [
            segment(1, Speaker::InterviewerAi, "Tell me about a design."),
            segment(2, Speaker::Candidate, &long),
            segment(3, Speaker::Candidate, "Another answer."),
        ];
        assert_eq!(cited(&segments), [(2, long[..299].to_owned())]);
    }
}
