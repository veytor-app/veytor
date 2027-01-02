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
                messages.entry(row.session_id).or_default().push(json!({
                    "direction": row.direction,
                    "role": row.role,
                    "turn": row.turn,
                    "content_kind": row.content_kind,
                    "body": row.body,
                    "transcript": row.transcript,
                    "template": row.template.map(|template| template.0),
                    "at": from_micros(row.at_micros).to_string(),
                }));
            }
            let screenings: Vec<Value> = sessions
                .into_iter()
                .map(|session| {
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
                        entry["ai_review"] = json!(session.ai_review);
                        entry["questions"] = session.questions_snapshot.0;
                        entry["messages"] = Value::Array(timeline);
                    }
                    entry
                })
                .collect();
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
