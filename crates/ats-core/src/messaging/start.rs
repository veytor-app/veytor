//! Staff start a screening session (async screening spec §7.5, ADR 0018 A2): the session, its
//! opening message, and the message's delivery are written in one transaction.

use jiff::Timestamp;
use serde_json::{Value, json};
use uuid::Uuid;

use super::ChannelKind;
use super::hash_key::HashKey;
use super::routing::{self, CallerScope, Route, Target, Unavailable};
use crate::candidates;
use crate::candidates::identity::DigestKeys;
use crate::country_packs::messaging::{MessageKind, fill, placeholders};
use crate::country_packs::{
    CountryCode, CountryPackRegistry, NoticeKind, NoticeLocale, PackId, Purpose, notice_sha256,
};
use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId, JobId};
use crate::pipeline::applications::record_activity;
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject, TraceId};
use crate::queue::{MessageDeliveryInput, MessageDeliveryQueue};
use crate::repo::candidates::CreatedBy;
use crate::repo::{self, messaging_sessions as sessions};
use crate::tenancy::TenantTx;

/// The version of the contact attestation text. The message files carry no version header; the
/// digest beside it identifies the exact text.
const CONTACT_ATTESTATION_VERSION: u32 = 1;

/// The notices a candidate is shown (spec §5.3, `notice_snapshot`).
pub(super) const NOTICES: [NoticeKind; 3] = [
    NoticeKind::Privacy,
    NoticeKind::Purpose(Purpose::AiScoring),
    NoticeKind::Purpose(Purpose::InterviewRecording),
];

/// What the caller asks to start.
pub struct Start {
    pub application: Uuid,
    /// `None` takes the first channel of the pack that can be used.
    pub channel: Option<ChannelKind>,
    /// The staff member attests that the candidate agreed to be messaged (decision P9).
    pub contact_attestation: bool,
    pub started_by: CreatedBy,
    pub scope: CallerScope,
    /// The kinds this process can send on.
    pub served: Vec<ChannelKind>,
    pub trace_id: Option<TraceId>,
    pub at: Timestamp,
}

/// The keys and the queue a start needs.
pub struct Services<'a> {
    /// `None` while screening messaging is not configured.
    pub hash_key: Option<&'a HashKey>,
    pub digest_keys: &'a DigestKeys,
    pub queue: &'a dyn MessageDeliveryQueue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Started {
    pub session: Uuid,
    pub opening: Uuid,
    pub channel: ChannelKind,
}

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error("the application does not exist in this unit")]
    NotFound,
    #[error("the candidate is anonymized")]
    Anonymized,
    /// The application already has an open session.
    #[error("a screening session is already open")]
    AlreadyActive(Uuid),
    /// No channel can be used: the reason of each channel tried.
    #[error("no messaging channel is available")]
    ChannelUnavailable(Vec<(ChannelKind, Unavailable)>),
    /// The job has no screening questions, or the account no opening template.
    #[error("screening is not configured")]
    NotConfigured,
    #[error("the contact attestation is required")]
    AttestationRequired,
    #[error(transparent)]
    Db(#[from] DbError),
}

/// Starts a session in the caller's transaction, which the caller commits only on success.
///
/// Locks in the order candidate, application, job, then the number (for a phone channel), and the
/// address last (ADR 0018 A4).
pub async fn start(
    tx: &mut TenantTx,
    services: &Services<'_>,
    unit: BusinessUnitId,
    input: Start,
) -> Result<Started, StartError> {
    let (candidate_id, job_id) = sessions::application_subject(tx, unit, input.application)
        .await?
        .ok_or(StartError::NotFound)?;
    let candidate =
        repo::candidates::get_for_update(tx, unit, CandidateId::from_uuid(candidate_id))
            .await?
            .ok_or(StartError::NotFound)?;
    if candidate.anonymized_at.is_some() {
        return Err(StartError::Anonymized);
    }
    if !sessions::lock_application(tx, unit, input.application).await? {
        return Err(StartError::NotFound);
    }
    let job = repo::jobs::get_for_share(tx, unit, JobId::from_uuid(job_id))
        .await?
        .ok_or(StartError::NotFound)?;
    if let Some(open) = sessions::open_session(tx, unit, input.application).await? {
        return Err(StartError::AlreadyActive(open));
    }
    let questions = repo::screening_question_sets::get(tx, unit, job.id)
        .await?
        .ok_or(StartError::NotConfigured)?
        .questions;

    let routes = routing::channels(
        tx,
        services.hash_key,
        unit,
        input.application,
        &input.scope,
        &input.served,
    )
    .await?
    .ok_or(StartError::NotFound)?;
    let (channel, target) = choose(routes, input.channel)?;
    let by_phone = channel != ChannelKind::Email;
    if by_phone && !input.contact_attestation {
        return Err(StartError::AttestationRequired);
    }

    if by_phone && let Some(phone) = candidate.phone.as_deref() {
        repo::number_locks::lock_shared(tx, services.digest_keys, phone).await?;
    }
    sessions::lock_address(tx, &target.address_hash).await?;
    // A suppression or another start may have committed since the channel was chosen.
    let target = routing::check_address(tx, &input.scope, channel, input.application, target)
        .await?
        .map_err(|reason| StartError::ChannelUnavailable(vec![(channel, reason)]))?;

    let controller = repo::business_units::get(tx, unit)
        .await?
        .ok_or(StartError::NotFound)?;
    let country = job.content.location.country;
    let unit_country = CountryCode::parse(&controller.country_code)
        .ok_or_else(|| DbError::Query("invalid business-unit country".into()))?;
    let pack = CountryPackRegistry::for_country(country);
    let profile = candidates::effective_profile(unit_country, candidate.country);
    let locale = candidate.locale;

    let organization_name = controller
        .branding_config
        .display_name
        .as_deref()
        .unwrap_or(&controller.name);
    let question_count = questions.len().to_string();
    let text_kind = match channel {
        ChannelKind::Sms => MessageKind::OpeningSms,
        ChannelKind::Whatsapp | ChannelKind::Email => MessageKind::Opening,
    };
    let text = pack
        .messaging_files()
        .text(text_kind, locale)
        .ok_or(StartError::NotConfigured)?;
    // `{link}` stays a placeholder: the delivery job derives the page token at send time, and
    // nothing stores it.
    let values = [
        ("organization_name", organization_name),
        ("job_title", job.content.title.as_str()),
        ("question_count", question_count.as_str()),
    ];
    let (body, template) = if channel == ChannelKind::Whatsapp {
        (
            None,
            Some(opening_template(tx, &target, text, &values, locale).await?),
        )
    } else {
        (Some(fill(text, &values)), None)
    };

    let actor = match input.started_by {
        CreatedBy::User(id) => Actor::User(id),
        CreatedBy::ApiKey(id) => Actor::ApiKey(id),
        CreatedBy::Candidate(id) => Actor::Candidate(id),
    };
    let started_by: Value = serde_json::from_str(&input.started_by.to_json())
        .map_err(|err| DbError::Query(Box::new(err)))?;
    let contact_permission = by_phone
        .then(|| {
            contact_permission(
                pack.id(),
                pack.messaging_files(),
                locale,
                &started_by,
                input.at,
            )
        })
        .transpose()?;
    let notices: Vec<Value> = NOTICES
        .into_iter()
        .map(|kind| {
            let notice = profile.notices.get(kind, locale);
            json!({
                "kind": kind.to_string(),
                "pack": notice.pack().to_string(),
                "version": notice.version(),
                "sha256": notice.sha256_hex(),
                "locale": locale.as_str(),
            })
        })
        .collect();

    let session = Uuid::new_v4();
    let opening = Uuid::new_v4();
    sessions::insert_session(
        tx,
        unit,
        sessions::NewSession {
            id: session,
            job: job_id,
            application: input.application,
            candidate: candidate.id,
            channel,
            account: target.account,
            address: &target.address,
            address_hash: &target.address_hash,
            locale: locale.as_str(),
            questions: serde_json::to_value(&questions)
                .map_err(|err| DbError::Query(Box::new(err)))?,
            notices: Value::Array(notices),
            contact_permission: contact_permission.clone(),
            started_by,
            now: input.at,
        },
    )
    .await?;
    let proof_issue_seq = if by_phone {
        Some(sessions::draw_proof_issue_seq(tx).await?)
    } else {
        None
    };
    sessions::insert_opening(
        tx,
        unit,
        sessions::NewOpening {
            id: opening,
            session,
            candidate: candidate.id,
            channel,
            body: body.as_deref(),
            template,
            proof_issue_seq,
            now: input.at,
        },
    )
    .await?;
    record_activity(tx, unit, &candidate, input.at)
        .await
        .map_err(|err| DbError::Query(Box::new(err)))?;
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(unit),
            actor,
            subject: Subject::Candidate(candidate.id),
            event: AuditEvent::ScreeningStarted {
                session_id: session,
                application_id: input.application,
                channel: channel.as_str(),
                contact_permission,
            },
            trace_id: input.trace_id,
            occurred_at: input.at,
        },
    )
    .await?;
    let delivery = MessageDeliveryInput {
        organization_id: tx.organization_id().as_uuid(),
        message_id: opening,
    };
    services.queue.enqueue(tx.conn(), &delivery).await?;
    Ok(Started {
        session,
        opening,
        channel,
    })
}

/// The requested channel, or else the first of the pack that can be used.
fn choose(
    routes: Vec<Route>,
    requested: Option<ChannelKind>,
) -> Result<(ChannelKind, Target), StartError> {
    let mut reasons = Vec::new();
    for route in routes {
        if requested.is_some_and(|channel| channel != route.channel) {
            continue;
        }
        match route.target {
            Ok(target) => return Ok((route.channel, target)),
            Err(reason) => reasons.push((route.channel, reason)),
        }
    }
    // A requested channel that the pack does not list cannot be used.
    if reasons.is_empty()
        && let Some(channel) = requested
    {
        reasons.push((channel, Unavailable::Unavailable));
    }
    Err(StartError::ChannelUnavailable(reasons))
}

/// The WhatsApp opening as its template: the account's name and language, and the values of the
/// pack text's placeholders in order. `{link}` stays a placeholder.
async fn opening_template(
    tx: &mut TenantTx,
    target: &Target,
    text: &str,
    values: &[(&str, &str)],
    locale: NoticeLocale,
) -> Result<Value, StartError> {
    let accounts = repo::messaging_accounts::list(tx).await?;
    let opening = accounts
        .into_iter()
        .find(|account| Some(account.id) == target.account)
        .and_then(|account| account.templates.opening)
        .ok_or(StartError::NotConfigured)?;
    let parameters: Vec<String> = placeholders(text)
        .map_err(|_| StartError::NotConfigured)?
        .into_iter()
        .map(|name| fill(&format!("{{{name}}}"), values))
        .collect();
    Ok(json!({
        "name": opening.name,
        "language": opening.languages.code(locale),
        "parameters": parameters,
    }))
}

/// The attestation that staff made: who, when, and the exact text shown (spec §5.3).
fn contact_permission(
    pack: PackId,
    files: &crate::country_packs::messaging::MessageFiles,
    locale: NoticeLocale,
    attested_by: &Value,
    at: Timestamp,
) -> Result<Value, StartError> {
    let text = files
        .text(MessageKind::ContactAttestation, locale)
        .ok_or(StartError::NotConfigured)?;
    Ok(json!({
        "basis": "staff_attestation",
        "attested_by": attested_by,
        "attested_at": at.to_string(),
        "text": {
            "pack": pack.to_string(),
            "version": CONTACT_ATTESTATION_VERSION,
            "sha256": hex::encode(notice_sha256(text)),
            "locale": locale.as_str(),
        },
    }))
}
