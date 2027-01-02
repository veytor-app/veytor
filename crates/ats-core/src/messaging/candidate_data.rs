//! The screening provider of the candidate data registry (spec §7.14). `messaging_suppressions`
//! holds no candidate ID and no address, so it is not claimed and erasure keeps it.

use std::collections::HashMap;

use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::session::{EndReason, SessionStatus};
use crate::db::DbError;
use crate::privacy::ExportAudience;
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject};
use crate::privacy::registry::{
    CandidateDataProvider, CandidateRef, CurrentKeys, ExportSection, PrivacyError,
};
use crate::repo::{self, from_micros};
use crate::storage::{BoxFuture, ObjectKey};
use crate::tenancy::TenantTx;

pub(crate) struct Screenings;

pub(crate) static PROVIDER: Screenings = Screenings;

impl CandidateDataProvider for Screenings {
    fn tables(&self) -> &'static [&'static str] {
        &[
            "messaging_sessions",
            "messaging_messages",
            "screening_answer_scores",
            "screening_audio_exports",
        ]
    }

    fn export<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        reference: &'a CandidateRef,
        _audience: &'a ExportAudience,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<ExportSection, PrivacyError>> {
        Box::pin(async move {
            let (unit, candidate) = (reference.business_unit_id, reference.candidate_id);
            let sessions = repo::messaging_sessions::export_sessions(tx, unit, candidate).await?;
            let mut messages: HashMap<Uuid, Vec<Value>> = HashMap::new();
            for row in repo::messaging_sessions::export_messages(tx, unit, candidate).await? {
                let mut message = json!({
                    "direction": row.direction,
                    "role": row.role,
                    "turn": row.turn,
                    "content_kind": row.content_kind,
                    "body": row.body,
                    "transcript": row.transcript,
                    "template": row.template.map(|template| template.0),
                    "at": from_micros(row.at_micros).to_string(),
                });
                if row.direction == "inbound" && row.content_kind != "audio" {
                    message["id"] = json!(row.id);
                }
                if row.content_kind == "audio"
                    && let (Some(seconds), Some(bytes), Some(sha256)) =
                        (row.media_seconds, row.media_bytes, row.media_sha256)
                {
                    message["id"] = json!(row.id);
                    message["audio"] = json!({
                        "seconds": seconds, "bytes": bytes, "sha256": hex::encode(sha256),
                        "link": null,
                    });
                }
                messages.entry(row.session_id).or_default().push(message);
            }
            let mut screenings = Vec::with_capacity(sessions.len());
            for session in sessions {
                let sms = session.channel == "sms";
                let mut entry = json!({
                    "job_title": session.job_title,
                    "channel": session.channel,
                    "status": session.status,
                    "started_at": from_micros(session.started_at_micros).to_string(),
                    "ended_at": session
                        .ended_at_micros
                        .map(|at| from_micros(at).to_string()),
                    "recipient_unverified": session.recipient_unverified,
                });
                if !session.recipient_unverified {
                    let mut timeline = messages.remove(&session.id).unwrap_or_default();
                    // An SMS sender is not authenticated by the channel (spec §7.12).
                    for message in &mut timeline {
                        let inbound = message["direction"] == json!("inbound");
                        message["sender_unverified"] = json!(sms && inbound);
                    }
                    let scores =
                        repo::screening_answer_scores::for_session(tx, unit, session.id).await?;
                    let mut total = 0i32;
                    let mut count = 0i32;
                    let mut by_question = HashMap::new();
                    for score in scores {
                        if let Some(points) = score.score {
                            total += i32::from(points);
                            count += 1;
                        }
                        let mut results = json!(
                            score
                                .criteria_results
                                .map(|value| value.0)
                                .unwrap_or_default()
                        );
                        for result in results.as_array_mut().into_iter().flatten() {
                            for evidence in result["evidence"].as_array_mut().into_iter().flatten()
                            {
                                let source = timeline
                                    .iter()
                                    .find(|message| message["id"] == evidence["message_id"])
                                    .and_then(|message| {
                                        message["body"]
                                            .as_str()
                                            .or_else(|| message["transcript"].as_str())
                                    });
                                let (Some(text), Some(start), Some(end)) =
                                    (source, evidence["start"].as_u64(), evidence["end"].as_u64())
                                else {
                                    continue;
                                };
                                if start < end && end <= text.chars().count() as u64 {
                                    evidence["quote"] = json!(
                                        text.chars()
                                            .skip(start as usize)
                                            .take((end - start) as usize)
                                            .collect::<String>()
                                    );
                                }
                            }
                        }
                        by_question.insert(score.question_id, json!({"status": score.status, "reason": score.reason,
                                "score": score.score, "criteria_results":results, "vague": score.vague.unwrap_or_default(),
                                "sender_unverified": sms}));
                    }
                    let mut questions = session.questions_snapshot.0;
                    for question in questions.as_array_mut().into_iter().flatten() {
                        // No score can belong to a question without an ID, and one bad snapshot
                        // must not fail the candidate's whole export.
                        question["score"] = question["id"]
                            .as_str()
                            .and_then(|id| id.parse::<Uuid>().ok())
                            .and_then(|id| by_question.remove(&id))
                            .unwrap_or(Value::Null);
                    }
                    entry["overall_score"] =
                        json!((count > 0).then(|| (total + count / 2) / count));
                    entry["overall_score_sender_unverified"] = json!(sms && count > 0);
                    entry["ai_review"] = json!(session.ai_review);
                    entry["questions"] = questions;
                    entry["messages"] = Value::Array(timeline);
                }
                screenings.push(entry);
            }
            Ok(Map::from_iter([(
                "screenings".into(),
                Value::Array(screenings),
            )]))
        })
    }

    fn erase<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        reference: &'a CandidateRef,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<Vec<ObjectKey>, PrivacyError>> {
        Box::pin(async move {
            let erased = repo::messaging_sessions::erase(
                tx,
                reference.business_unit_id,
                reference.candidate_id,
                reference.at,
            )
            .await?;
            repo::screening_answer_scores::erase(
                tx,
                reference.business_unit_id,
                reference.candidate_id,
            )
            .await?;
            for (session_id, from) in erased.ended {
                let from = SessionStatus::parse(&from)
                    .ok_or_else(|| DbError::Query("an unknown session status".into()))?;
                let event = AuditEvent::ScreeningStatusChanged {
                    session_id,
                    from: from.as_str(),
                    to: SessionStatus::Expired.as_str(),
                    end_reason: Some(EndReason::CandidateErased.as_str()),
                };
                repo::audit_logs::append(
                    tx,
                    &NewAuditEntry {
                        business_unit_id: Some(reference.business_unit_id),
                        actor: Actor::System,
                        subject: Subject::Candidate(reference.candidate_id),
                        event,
                        trace_id: None,
                        occurred_at: reference.at,
                    },
                )
                .await?;
            }
            Ok(erased.objects)
        })
    }
}

/// Capture only audio in the assembled document. On redelivery, keep the timeline
/// but strip recordings outside the original request's currently visible membership.
pub(crate) fn export_audio(
    document: &mut ExportSection,
    original: Option<&[Uuid]>,
) -> Result<Vec<Uuid>, DbError> {
    let sessions = document
        .get_mut("screenings")
        .ok_or_else(|| DbError::Query("missing screening export".into()))?;
    filter_audio(sessions, original)
}

pub(crate) fn filter_audio(
    sessions: &mut Value,
    original: Option<&[Uuid]>,
) -> Result<Vec<Uuid>, DbError> {
    let mut ids = Vec::new();
    let sessions = sessions
        .as_array_mut()
        .ok_or_else(|| DbError::Query("invalid screening export".into()))?;
    for session in sessions {
        // A transcript can still support a score when the recording is outside the export.
        let cited: std::collections::HashSet<Uuid> = session["questions"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|q| {
                q["score"]["criteria_results"]
                    .as_array()
                    .into_iter()
                    .flatten()
            })
            .flat_map(|criterion| criterion["evidence"].as_array().into_iter().flatten())
            .filter_map(|evidence| evidence["message_id"].as_str()?.parse().ok())
            .collect();
        let Some(messages) = session.get_mut("messages").and_then(Value::as_array_mut) else {
            continue;
        };
        for message in messages {
            if message.get("audio").is_none() {
                continue;
            }
            let id = serde_json::from_value(message["id"].clone())
                .map_err(|_| DbError::Query("invalid screening audio ID".into()))?;
            if original.is_some_and(|members| members.binary_search(&id).is_err()) {
                let fields = message
                    .as_object_mut()
                    .ok_or_else(|| DbError::Query("invalid screening message".into()))?;
                if !cited.contains(&id) {
                    fields.remove("id");
                }
                fields.remove("audio");
            } else {
                ids.push(id);
            }
        }
    }
    Ok(ids)
}
