//! Screening audio (spec §7.10, ADR 0018 A3/A5). No transaction spans network or storage I/O.
use std::sync::Arc;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use sqlx::PgPool;
use uuid::Uuid;

use super::inbound::{self, Held, Services};
use super::session::SessionStatus;
use super::turns::{self, Plan};
use super::{MediaRef, MessagingChannel};
use crate::ai::{
    AiCallContext, AttemptCheck, AttemptRefusal, AudioInput, AudioMediaType, AudioSubject,
    BoxFuture, CandidateCallError, LlmGateway, RefusalReason,
};
use crate::config::{ConfigError, parse_var};
use crate::country_packs::Purpose;
use crate::db::DbError;
use crate::ids::{BusinessUnitId, ChannelAccountId, OrganizationId};
use crate::privacy::ai_audit::{self, NewAiAuditEntry, Weights};
use crate::privacy::audit::{Actor, AuditEvent, DispatchedCall, NewAuditEntry, Subject};
use crate::privacy::guard::{ConsentError, ConsentProof, require_active_consent};
use crate::repo::{
    self, messaging_sessions as sessions, object_deletions as deletions, screening_audio as rows,
};
use crate::secret::Secret;
use crate::storage::{ContentKind, ObjectKey, ObjectStore};
use crate::tenancy::{TenantScope, TenantTx};

pub(crate) const MAX_BYTES: usize = 16 * 1024 * 1024;
const READ: Duration = Duration::from_secs(30);
const ATTEMPT: Duration = Duration::from_secs(120);
const FEATURE: &str = "screening.transcription";
const PURPOSE: Purpose = Purpose::InterviewRecording;

#[derive(Clone, Copy, Debug)]
pub struct UploadSettings {
    pub(crate) start: Duration,
    pub(crate) request: Duration,
    reconcile: Duration,
}

impl Default for UploadSettings {
    fn default() -> Self {
        Self {
            start: Duration::from_secs(60),
            request: Duration::from_secs(120),
            reconcile: Duration::from_secs(1800),
        }
    }
}

impl UploadSettings {
    pub fn from_lookup(lookup: &impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let bounded = |name: &'static str, default: u64, max: u64| {
            let value = parse_var(lookup, name, default)?;
            if !(1..=max).contains(&value) {
                return Err(ConfigError::Invalid { name });
            }
            Ok(value)
        };
        Ok(Self {
            start: Duration::from_secs(bounded("SCREENING_UPLOAD_START_SECONDS", 60, 60)?),
            request: Duration::from_secs(bounded("SCREENING_UPLOAD_REQUEST_SECONDS", 120, 120)?),
            reconcile: Duration::from_secs(
                60 * bounded("SCREENING_UPLOAD_RECONCILE_MINUTES", 30, 1440)?,
            ),
        })
    }
}

pub struct Settings<'a> {
    pub store: Option<&'a dyn ObjectStore>,
    pub channels: &'a [Arc<dyn MessagingChannel>],
    pub gateway: Option<&'a LlmGateway>,
    pub upload: UploadSettings,
}

fn invalid(reason: &'static str) -> DbError {
    DbError::Query(reason.into())
}

struct Turn<'a> {
    pool: &'a PgPool,
    services: &'a Services<'a>,
    lock_timeout: Duration,
    plan: &'a Plan,
    settings: &'a Settings<'a>,
    scope: TenantScope,
}

pub(super) async fn process(
    pool: &PgPool,
    services: &Services<'_>,
    lock_timeout: Duration,
    plan: &Plan,
    settings: &Settings<'_>,
) -> Result<bool, DbError> {
    let turn = Turn {
        pool,
        services,
        lock_timeout,
        plan,
        settings,
        scope: TenantScope::new(OrganizationId::from_uuid(plan.input.organization_id)),
    };
    for &(message, _) in &plan.messages {
        if !turn.process(message).await? {
            return Ok(false);
        }
    }
    Ok(true)
}

impl Turn<'_> {
    async fn authorize(&self, duration: Duration) -> Result<Option<(TenantTx, Held)>, DbError> {
        let mut tx = TenantTx::begin_guarded(self.pool, &self.scope, self.lock_timeout).await?;
        let Some(held) = turns::current(&mut tx, &self.plan.input).await? else {
            return Ok(None);
        };
        if !rows::renew(&mut tx, held.unit, held.id, self.plan.token, duration).await? {
            return Ok(None);
        }
        Ok(Some((tx, held)))
    }

    async fn process(&self, message: Uuid) -> Result<bool, DbError> {
        let Some((mut tx, held)) = self.authorize(READ).await? else {
            return Ok(false);
        };
        let Some(row) = rows::read(&mut tx, held.unit, held.id, message).await? else {
            return Ok(true);
        };
        if row.in_flight {
            return Err(invalid("screening transcription in progress"));
        }
        if row.media_upload_state.as_deref() != Some("confirmed") {
            if self.settings.store.is_none() && row.media_upload_state.is_none() {
                rows::failed_download(&mut tx, held.unit, message).await?;
                tx.commit().await?;
                return Ok(true);
            }
            let Some(reference) = row.media_ref else {
                return Ok(true);
            };
            let keys = self
                .services
                .secret_keys
                .ok_or_else(|| invalid("media encryption"))?;
            let context = sessions::media_context(tx.organization_id(), message);
            let raw = keys
                .decrypt(&reference, &context)
                .map_err(|_| invalid("media encryption"))?;
            let media = MediaRef(Secret::new(
                std::str::from_utf8(raw.expose())
                    .map_err(|_| invalid("media reference"))?
                    .to_owned(),
            ));
            let id = sessions::send_facts(&mut tx, held.unit, held.id)
                .await?
                .and_then(|facts| facts.account_id)
                .ok_or_else(|| invalid("media account"))?;
            let account =
                super::delivery::account(&mut tx, Some(keys), ChannelAccountId::from_uuid(id))
                    .await?;
            tx.commit().await?;
            let channel = self
                .settings
                .channels
                .iter()
                .find(|channel| channel.kind() == account.kind)
                .ok_or_else(|| invalid("media channel"))?;
            let fetched = tokio::time::timeout(READ, channel.fetch_media(&account, &media)).await;
            let Some((mut tx, held)) = self.authorize(self.settings.upload.request).await? else {
                return Ok(false);
            };
            let validated = fetched.ok().and_then(Result::ok).and_then(|media| {
                if media.media_type != "audio/ogg" || media.size != media.bytes.len() as u64 {
                    return None;
                }
                crate::storage::validate(&media.bytes, ContentKind::Ogg, MAX_BYTES as u64).ok()?;
                let seconds = crate::ai::ogg::opus_seconds(&media.bytes)?;
                Some((media.bytes, seconds))
            });
            let Some((bytes, seconds)) = validated else {
                rows::failed_download(&mut tx, held.unit, message).await?;
                tx.commit().await?;
                return Ok(true);
            };
            let key = ObjectKey::for_organization(
                tx.organization_id().as_uuid(),
                "screening",
                &format!("{}/{}.ogg", held.id, message),
            )
            .map_err(|_| invalid("media key"))?;
            let deadline = rows::intent(
                &mut tx,
                held.unit,
                message,
                &key,
                self.settings.upload,
                seconds,
                &bytes,
            )
            .await?
            .ok_or_else(|| invalid("media intent changed"))?;
            tx.commit().await?;
            if !self.upload(&held, message, &key, deadline, &bytes).await? {
                return Ok(false);
            }
        } else {
            tx.commit().await?;
        }
        self.transcribe(message).await
    }

    async fn upload(
        &self,
        held: &Held,
        message: Uuid,
        key: &ObjectKey,
        deadline: i64,
        bytes: &[u8],
    ) -> Result<bool, DbError> {
        let store = self
            .settings
            .store
            .ok_or_else(|| invalid("screening audio storage unavailable"))?;
        let Some((mut tx, _)) = self.authorize(self.settings.upload.request).await? else {
            return Ok(false);
        };
        if !rows::can_start(&mut tx, held.unit, message, deadline).await? {
            return Err(invalid("screening upload start expired"));
        }
        tx.commit().await?;
        let upload = tokio::time::timeout(
            self.settings.upload.request,
            store.put(key, bytes, ContentKind::Ogg),
        )
        .await
        .map_err(|_| invalid("screening upload timed out"))?;
        match upload {
            Ok(_) => {}
            Err(crate::storage::StorageError::AlreadyExists) => {
                let existing = tokio::time::timeout(READ, store.get_bounded(key, MAX_BYTES as u64))
                    .await
                    .map_err(|_| invalid("screening upload verification timed out"))?
                    .map_err(|_| invalid("screening upload verification failed"))?;
                if existing.bytes != bytes {
                    return Err(invalid("screening upload mismatch"));
                }
            }
            Err(_) => return Err(invalid("screening upload failed")),
        }
        // A newer turn can take over the decision. This upload still needs a durable outcome.
        let mut tx = TenantTx::begin_guarded(self.pool, &self.scope, self.lock_timeout).await?;
        let Some(subject) = sessions::session_subject(&mut tx, held.id).await? else {
            return Ok(false);
        };
        let current = inbound::load(&mut tx, &subject).await?;
        if current.anonymized || current.status == SessionStatus::OptedOut {
            let now = sessions::database_now(&mut tx).await?;
            remove_pending(
                &mut tx,
                held.unit,
                message,
                now,
                rows::Cleanup::Settled(deadline),
                self.settings.upload.reconcile,
            )
            .await?;
            tx.commit().await?;
            return Ok(false);
        }
        let confirmed = rows::confirm(&mut tx, held.unit, message, deadline).await?;
        tx.commit().await?;
        Ok(confirmed)
    }

    async fn transcribe(&self, message: Uuid) -> Result<bool, DbError> {
        let Some((mut tx, held)) = self.authorize(ATTEMPT).await? else {
            return Ok(false);
        };
        let Some(row) = rows::read(&mut tx, held.unit, held.id, message).await? else {
            return Ok(false);
        };
        if row.in_flight {
            return Err(invalid("screening transcription in progress"));
        }
        if row.transcript_status.as_deref() != Some("pending") {
            return Ok(true);
        }
        let seconds = row
            .media_seconds
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(|| invalid("media duration"))?;
        let now = sessions::database_now(&mut tx).await?;
        let status = if seconds > 600 {
            "too_long"
        } else if !held.ai_granted {
            "skipped_no_consent"
        } else {
            let consent = if row.withdrawn_before_attempt {
                None
            } else {
                match require_active_consent(&mut tx, held.unit, held.candidate, PURPOSE, now).await
                {
                    Ok(proof) => Some(proof),
                    Err(ConsentError::NoActiveConsent { .. }) => None,
                    Err(error) => return Err(DbError::Query(Box::new(error))),
                }
            };
            match consent {
                Some(proof) => {
                    let ticket = proof.ticket();
                    let Some(deadline) = rows::claim(&mut tx, held.unit, message).await? else {
                        return Err(invalid("screening transcription in progress"));
                    };
                    tx.commit().await?;
                    return self
                        .dispatch(&held, message, row, seconds, ticket, deadline)
                        .await;
                }
                None => {
                    ai_audit::record_skip(
                        &mut tx,
                        held.unit,
                        held.candidate,
                        PURPOSE,
                        FEATURE,
                        Actor::System,
                        None,
                        now,
                    )
                    .await?;
                    "skipped_no_consent"
                }
            }
        };
        rows::finish(&mut tx, held.unit, message, status, None).await?;
        tx.commit().await?;
        Ok(true)
    }

    async fn dispatch(
        &self,
        held: &Held,
        message: Uuid,
        row: rows::Audio,
        seconds: u32,
        ticket: crate::privacy::guard::ConsentTicket,
        deadline: i64,
    ) -> Result<bool, DbError> {
        let store = self
            .settings
            .store
            .ok_or_else(|| invalid("screening storage unavailable"))?;
        let bytes = verified_bytes(store, ticket.organization_id(), &row).await;
        let result = match (bytes, self.settings.gateway) {
            (Ok(bytes), Some(gateway)) => {
                let ctx = AiCallContext {
                    organization_id: self.plan.input.organization_id,
                    purpose: FEATURE,
                    request_id: message.to_string(),
                };
                let input = AudioInput {
                    organization_id: ticket.organization_id(),
                    candidate_id: held.candidate,
                    bytes: bytes.into(),
                    media_type: AudioMediaType::Ogg,
                    seconds,
                    language_hint: Some(held.locale.as_str().to_owned()),
                    subject: AudioSubject::ScreeningMessage,
                };
                let check = Check {
                    session: held.id,
                    token: self.plan.token,
                    message,
                };
                gateway
                    .transcribe_for_candidate(&ctx, &ticket, input, &check)
                    .await
            }
            _ => Err(CandidateCallError::NoInputs),
        };
        let mut tx = TenantTx::begin_guarded(self.pool, &self.scope, self.lock_timeout).await?;
        let Some(subject) = sessions::session_subject(&mut tx, held.id).await? else {
            return Ok(false);
        };
        let current = inbound::load(&mut tx, &subject).await?;
        let now = sessions::database_now(&mut tx).await?;
        let account = sessions::send_facts(&mut tx, held.unit, held.id)
            .await?
            .and_then(|facts| facts.account_id);
        let active = current.status.is_open()
            && match account {
                Some(id) => {
                    sessions::lock_active_account(&mut tx, ChannelAccountId::from_uuid(id)).await?
                }
                None => false,
            }
            && !current.anonymized
            && !current.recipient_unverified
            && rows::live(&mut tx, held.unit, message, Duration::ZERO).await?;
        let proof = require_active_consent(&mut tx, held.unit, held.candidate, PURPOSE, now).await;
        let proof = match proof {
            Ok(proof) if proof.matches(&ticket) => Some(proof),
            Ok(_)
            | Err(ConsentError::NoActiveConsent { .. } | ConsentError::CandidateAnonymized) => None,
            Err(error) => return Err(DbError::Query(Box::new(error))),
        };
        let sent = match result {
            Ok(completion) => {
                if let Some(proof) = proof.as_ref().filter(|_| active) {
                    let outcome = serde_json::json!({"session_id": held.id, "message_id": message, "characters": completion.value.text.chars().count(),
                        "seconds": seconds, "language": completion.value.language});
                    ai_audit::append(
                        &mut tx,
                        proof,
                        NewAiAuditEntry {
                            completion: &completion,
                            feature: FEATURE,
                            prompt_version: "1",
                            weights: &Weights::default(),
                            outcome: &outcome,
                        },
                        now,
                    )
                    .await
                    .map_err(|err| DbError::Query(Box::new(err)))?;
                    rows::finish(
                        &mut tx,
                        held.unit,
                        message,
                        "done",
                        Some(&completion.value.text),
                    )
                    .await?;
                    tx.commit().await?;
                    return Ok(true);
                }
                completion.sent
            }
            Err(
                CandidateCallError::AfterDispatch { sent, .. }
                | CandidateCallError::AccountingUnavailable { sent }
                | CandidateCallError::AuthorizationUnavailable { sent },
            ) => sent,
            Err(CandidateCallError::AttemptRefused {
                reason: RefusalReason::Consent,
                ..
            }) => {
                ai_audit::record_skip(
                    &mut tx,
                    held.unit,
                    held.candidate,
                    PURPOSE,
                    FEATURE,
                    Actor::System,
                    None,
                    now,
                )
                .await?;
                rows::finish(&mut tx, held.unit, message, "skipped_no_consent", None).await?;
                tx.commit().await?;
                return Ok(true);
            }
            Err(CandidateCallError::AttemptRefused { sent, .. })
                if sent.is_empty() && current.status.is_open() && proof.is_some() =>
            {
                // A newer turn owns its own job. Only the live claim needs this job retried.
                let retry = turns::current(&mut tx, &self.plan.input).await?.is_some()
                    && rows::renew(&mut tx, held.unit, held.id, self.plan.token, Duration::ZERO)
                        .await?;
                rows::release_unsent(&mut tx, held.unit, message, deadline).await?;
                tx.commit().await?;
                if retry {
                    return Err(invalid("screening transcription in progress"));
                }
                return Ok(false);
            }
            Err(_) => Vec::new(),
        };
        if sent.is_empty() {
            rows::finish(&mut tx, held.unit, message, "failed", None).await?;
            tx.commit().await?;
            return Ok(true);
        }
        let call = DispatchedCall {
            parse_id: message,
            attempt_key: message.to_string(),
            usage_record_ids: sent,
            evaluation: None,
        };
        let event = if proof.is_none() {
            let latest =
                repo::privacy_consents::latest(&mut tx, held.unit, held.candidate, PURPOSE).await?;
            AuditEvent::AiDiscardedConsentChanged {
                purpose: PURPOSE,
                feature: FEATURE,
                consent_id: ticket.consent_id(),
                latest_consent_id: latest.map(|row| row.id),
                call: Some(call),
            }
        } else if !active {
            AuditEvent::AiDiscardedSuperseded {
                purpose: PURPOSE,
                feature: FEATURE,
                call,
            }
        } else {
            AuditEvent::AiFailedAfterCall {
                feature: FEATURE,
                failure_code: "transcription_failed",
                provider: None,
                model: None,
                call,
            }
        };
        repo::audit_logs::append(
            &mut tx,
            &NewAuditEntry {
                business_unit_id: Some(held.unit),
                actor: Actor::System,
                subject: Subject::Candidate(held.candidate),
                event,
                trace_id: None,
                occurred_at: now,
            },
        )
        .await?;
        rows::finish(&mut tx, held.unit, message, "failed", None).await?;
        tx.commit().await?;
        Ok(true)
    }
}

struct Check {
    session: Uuid,
    token: Uuid,
    message: Uuid,
}

impl AttemptCheck for Check {
    fn check<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        proof: &'a ConsentProof,
    ) -> BoxFuture<'a, Result<(), AttemptRefusal>> {
        Box::pin(async move {
            let unit = proof.business_unit_id();
            let session = sessions::lock_session(tx, unit, self.session)
                .await
                .map_err(AttemptRefusal::Unavailable)?;
            let account = sessions::send_facts(tx, unit, self.session)
                .await
                .map_err(AttemptRefusal::Unavailable)?
                .and_then(|facts| facts.account_id)
                .ok_or(AttemptRefusal::Refused("screening_account_unavailable"))?;
            if !sessions::lock_active_account(tx, ChannelAccountId::from_uuid(account))
                .await
                .map_err(AttemptRefusal::Unavailable)?
                || !rows::renew(
                    tx,
                    unit,
                    self.session,
                    self.token,
                    crate::ai::audio::MAX_TRANSCRIPTION_REQUEST,
                )
                .await
                .map_err(AttemptRefusal::Unavailable)?
                || !session
                    .is_some_and(|s| s.status == "in_question_loop" && !s.recipient_unverified)
                || !rows::live(
                    tx,
                    unit,
                    self.message,
                    crate::ai::audio::MAX_TRANSCRIPTION_REQUEST,
                )
                .await
                .map_err(AttemptRefusal::Unavailable)?
            {
                return Err(AttemptRefusal::Refused("screening_attempt_ended"));
            }
            Ok(())
        })
    }
}

pub(crate) async fn verified_bytes(
    store: &dyn ObjectStore,
    org: OrganizationId,
    row: &rows::Audio,
) -> Result<Vec<u8>, DbError> {
    let key = row
        .media_object_key
        .as_deref()
        .and_then(|key| ObjectKey::parse_stored(key).ok())
        .filter(|key| key.belongs_to(org.as_uuid()))
        .ok_or_else(|| invalid("audio key"))?;
    let object = tokio::time::timeout(READ, store.get_bounded(&key, MAX_BYTES as u64))
        .await
        .map_err(|_| invalid("screening audio read timed out"))?
        .map_err(|_| invalid("screening audio unavailable"))?;
    let digest = ring::digest::digest(&ring::digest::SHA256, &object.bytes);
    if object.bytes.len() > MAX_BYTES
        || row.media_bytes != Some(object.bytes.len() as i32)
        || row.media_sha256.as_deref() != Some(digest.as_ref())
        || object.object.content_kind != ContentKind::Ogg
    {
        return Err(invalid("screening audio integrity"));
    }
    Ok(object.bytes)
}

async fn remove_pending(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    message: Uuid,
    now: Timestamp,
    condition: rows::Cleanup,
    grace: Duration,
) -> Result<(), DbError> {
    if let Some((key, until)) = rows::remove_pending(tx, unit, message, now, condition).await? {
        let mut deletion = deletions::NewDeletion {
            object_key: &key,
            reason: deletions::DeletionReason::UploadReconcile,
            erasure_request_id: None,
            due: deletions::Due::AtOnce,
        };
        deletions::schedule(tx, &deletion, now).await?;
        // A replaced intent may still be writing to this key after the first deletion.
        let later = now
            .checked_add(SignedDuration::from_secs(grace.as_secs() as i64))
            .map_err(|_| invalid("screening cleanup deadline"))?;
        deletion.due = deletions::Due::At(later.max(until.unwrap_or(later)));
        deletions::schedule(tx, &deletion, now).await?;
    }
    Ok(())
}

pub(super) async fn sweep(
    pool: &PgPool,
    scope: &TenantScope,
    lock_timeout: Duration,
    now: Timestamp,
    settings: UploadSettings,
) -> Result<(), DbError> {
    let mut tx = TenantTx::begin(pool, scope).await?;
    let due = rows::due(&mut tx, now, settings.request, settings.reconcile, 200).await?;
    tx.commit().await?;
    for (session, message) in due {
        let mut tx = TenantTx::begin_guarded(pool, scope, lock_timeout).await?;
        let Some(subject) = sessions::session_subject(&mut tx, session).await? else {
            continue;
        };
        let held = inbound::load(&mut tx, &subject).await?;
        rows::expire(&mut tx, held.unit, message, now).await?;
        if !held.status.is_open() || held.anonymized {
            remove_pending(
                &mut tx,
                held.unit,
                message,
                now,
                rows::Cleanup::Sweep {
                    request: settings.request,
                    grace: settings.reconcile,
                },
                settings.reconcile,
            )
            .await?;
        }
        tx.commit().await?;
    }
    Ok(())
}

/// A confirmed reference captured under the candidate and session locks.
pub struct Playback {
    candidate: crate::ids::CandidateId,
    row: rows::Audio,
}

impl PartialEq for Playback {
    fn eq(&self, other: &Self) -> bool {
        self.candidate == other.candidate
            && self.row.media_object_key == other.row.media_object_key
            && self.row.media_bytes == other.row.media_bytes
            && self.row.media_sha256 == other.row.media_sha256
    }
}

impl Eq for Playback {}

impl Playback {
    pub async fn read(
        &self,
        store: &dyn ObjectStore,
        organization: OrganizationId,
    ) -> Result<Vec<u8>, DbError> {
        verified_bytes(store, organization, &self.row).await
    }

    pub fn candidate(&self) -> crate::ids::CandidateId {
        self.candidate
    }
}

pub async fn playback(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    session: Uuid,
    message: Uuid,
) -> Result<Option<Playback>, DbError> {
    let Some(subject) = sessions::session_subject(tx, session).await? else {
        return Ok(None);
    };
    if subject.business_unit_id != unit.as_uuid() {
        return Ok(None);
    }
    let candidate = crate::ids::CandidateId::from_uuid(subject.candidate_id);
    if !repo::candidates::get_for_share(tx, unit, candidate)
        .await?
        .is_some_and(|c| c.anonymized_at.is_none())
    {
        return Ok(None);
    }
    if !sessions::lock_session(tx, unit, session)
        .await?
        .is_some_and(|s| !s.recipient_unverified && s.status != "opted_out")
    {
        return Ok(None);
    }
    let row = rows::read(tx, unit, session, message).await?;
    Ok(row
        .filter(|row| row.media_upload_state.as_deref() == Some("confirmed"))
        .map(|row| Playback { candidate, row }))
}

#[derive(sqlx::FromRow)]
pub struct Recording {
    pub message_id: Uuid,
    pub session_id: Uuid,
    pub seconds: i64,
    pub bytes: i32,
    pub sha256: String,
}

pub async fn handover(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    request: Uuid,
) -> Result<Option<Vec<Recording>>, DbError> {
    let Some(row) = repo::privacy_requests::find(tx, unit, request, None).await? else {
        return Ok(None);
    };
    let ids =
        crate::privacy::export::handover_audio(tx, unit, row.candidate_id, request, None).await?;
    Ok(Some(
        rows::recordings(tx, unit, row.candidate_id, &ids).await?,
    ))
}

pub async fn portal_recording(
    pool: &PgPool,
    organization: OrganizationId,
    lock_timeout: Duration,
    request: Uuid,
    message: Uuid,
    keys: &crate::candidates::identity::DigestKeys,
) -> Result<Option<(TenantTx, BusinessUnitId, Playback)>, DbError> {
    let mut transaction =
        TenantTx::begin_guarded(pool, &TenantScope::new(organization), lock_timeout).await?;
    let tx = &mut transaction;
    let Some((unit, candidate)) = repo::privacy_requests::audio_owner(tx, request).await? else {
        return Ok(None);
    };
    if crate::privacy::export::portal_audio(tx, unit, candidate, request, keys, true)
        .await?
        .is_none()
    {
        return Ok(None);
    }
    let ids = rows::exported(tx, unit, candidate, request).await?;
    if ids.binary_search(&message).is_err() {
        return Ok(None);
    }
    let Some(recording) = rows::recordings(tx, unit, candidate, &[message])
        .await?
        .pop()
    else {
        return Ok(None);
    };
    Ok(playback(tx, unit, recording.session_id, message)
        .await?
        .map(|reference| (transaction, unit, reference)))
}
