//! Staff reads of screening sessions (async screening spec §7.5).
//!
//! Redaction happens here, so no response can carry what it must not: a session marked
//! `recipient_unverified` shows no message text (§6.2), and a viewer who does not see every PII
//! field gets no candidate text (§8), because free text can hold any of them. Audio and transcripts follow the same redaction rule.

use std::collections::HashMap;

use jiff::Timestamp;
use serde_json::Value;
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::BusinessUnitId;
use crate::repo::messaging_sessions as sessions;
use crate::repo::screening_answer_scores::{self, QuestionScore};
use crate::tenancy::TenantTx;

/// A session without its questions and messages: one row of an application's list.
#[derive(Clone)]
pub struct Summary {
    pub overall_score: Option<i32>,
    pub id: Uuid,
    pub application_id: Uuid,
    pub candidate_id: Uuid,
    pub channel: String,
    pub status: String,
    pub end_reason: Option<String>,
    pub recipient_unverified: bool,
    /// `{ by: { kind, id }, at }` of the last confirmation.
    pub recipient_confirmed: Option<Value>,
    pub ai_review: String,
    pub ai_review_refusal: Option<String>,
    pub locale: String,
    pub started_by: Value,
    pub started_at: Timestamp,
    pub ended_at: Option<Timestamp>,
}

/// One message of the timeline. It may hold candidate text: no `Debug`.
pub struct Entry {
    pub audio: Option<(i32, i64)>,
    pub transcript: Option<String>,
    pub transcript_status: Option<String>,
    pub id: Uuid,
    pub direction: String,
    pub role: String,
    pub turn: i32,
    pub question_id: Option<Uuid>,
    pub content_kind: String,
    pub body: Option<String>,
    pub template: Option<Value>,
    pub delivery_status: Option<String>,
    pub outcome_code: Option<String>,
    /// True for every inbound message of a channel that does not prove its sender (§7.12).
    pub sender_unverified: bool,
    pub at: Timestamp,
}

pub struct Session {
    pub scores: HashMap<Uuid, QuestionScore>,
    pub header: Summary,
    /// The question set as it was at the start.
    pub questions: Vec<Value>,
    pub timeline: Vec<Entry>,
}

/// The sessions of an application, newest first; `None` when the unit has no such application.
pub async fn list(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    application: Uuid,
) -> Result<Option<Vec<Summary>>, DbError> {
    if !sessions::application_exists(tx, unit, application).await? {
        return Ok(None);
    }
    sessions::view(tx, unit, Some(application), None)
        .await?
        .into_iter()
        .map(|row| summary(row).map(|(summary, _)| summary))
        .collect::<Result<_, _>>()
        .map(Some)
}

/// One session with its timeline. `reveals` says whether the viewer sees every PII field of the
/// candidate unmasked.
pub async fn session(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    session: Uuid,
    reveals: bool,
) -> Result<Option<Session>, DbError> {
    let Some(row) = sessions::view(tx, unit, None, Some(session)).await?.pop() else {
        return Ok(None);
    };
    let (header, questions) = summary(row)?;
    let scores = if header.recipient_unverified {
        HashMap::new()
    } else {
        screening_answer_scores::for_session(tx, unit, session)
            .await?
            .into_iter()
            .map(|score| (score.question_id, score))
            .collect()
    };
    let timeline = sessions::timeline(tx, unit, session)
        .await?
        .into_iter()
        .map(|row| {
            let inbound = row.direction == "inbound";
            let hidden = header.recipient_unverified || (inbound && !reveals);
            Ok(Entry {
                id: row.id,
                sender_unverified: inbound && header.channel == "sms",
                direction: row.direction,
                role: row.role,
                turn: row.turn,
                question_id: row.question_id,
                content_kind: row.content_kind,
                body: row.body.filter(|_| !hidden),
                audio: row
                    .media_seconds
                    .zip(row.media_bytes)
                    .filter(|_| !hidden)
                    .map(|(seconds, bytes)| {
                        (i32::try_from(seconds).unwrap_or(i32::MAX), i64::from(bytes))
                    }),
                transcript: row.transcript.filter(|_| !hidden),
                transcript_status: row.transcript_status.filter(|_| !hidden),
                template: row.template.map(|template| template.0),
                delivery_status: row.delivery_status,
                outcome_code: row.outcome_code,
                at: timestamp(row.at_micros)?,
            })
        })
        .collect::<Result<_, DbError>>()?;
    Ok(Some(Session {
        scores,
        header,
        questions,
        timeline,
    }))
}

fn summary(row: sessions::ViewRow) -> Result<(Summary, Vec<Value>), DbError> {
    let questions = match row.questions_snapshot.0 {
        Value::Array(questions) => questions,
        _ => Vec::new(),
    };
    let summary = Summary {
        overall_score: row.overall_score,
        id: row.id,
        application_id: row.application_id,
        candidate_id: row.candidate_id,
        channel: row.channel,
        status: row.status,
        end_reason: row.end_reason,
        recipient_unverified: row.recipient_unverified,
        recipient_confirmed: row.recipient_confirmed.map(|confirmed| confirmed.0),
        ai_review: row.ai_review,
        ai_review_refusal: row.ai_review_refusal,
        locale: row.locale,
        started_by: row.started_by.0,
        started_at: timestamp(row.started_at_micros)?,
        ended_at: row.ended_at_micros.map(timestamp).transpose()?,
    };
    Ok((summary, questions))
}

fn timestamp(micros: i64) -> Result<Timestamp, DbError> {
    Timestamp::from_microsecond(micros).map_err(|err| DbError::Query(Box::new(err)))
}
