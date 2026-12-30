//! The writes that create a candidate and change one, shared by the staff routes and the
//! importer (ADR 0024 A2): conflicts, the insert or update, the audit rows, the privacy notice
//! and the key change notice.
//!
//! The caller owns the guarded transaction, authorizes the write, validates the fields and
//! commits. What has to happen after the commit comes back as [`AfterCommit`]. On an error the
//! caller rolls back.

use jiff::Timestamp;
use uuid::Uuid;

use crate::candidates::identity::DigestKeys;
use crate::candidates::preferences::JobPreferences;
use crate::candidates::{self, Activity, ValidCandidate};
use crate::country_packs::CountryCode;
use crate::db::DbError;
use crate::email::OutboundEmail;
use crate::ids::{BusinessUnitId, CandidateId};
use crate::privacy::audit::{
    Actor, AuditEvent, CandidateField, ContactKey, ContactKeyChange, NewAuditEntry, Subject,
    TraceId, Undelivered,
};
use crate::privacy::jobs::DeliverNoticeJob;
use crate::privacy::key_notices;
use crate::privacy::notice::{self, AuditContext, PhoneChannel};
use crate::queue::ResumeQueue;
use crate::repo;
use crate::repo::candidates::{Candidate, CreatedBy, Dates, KeyHolder, WriteError};
use crate::resumes::hooks::{Hooks, has_resume_data};
use crate::resumes::location::record_addresses;
use crate::tenancy::TenantTx;

/// Who writes, when, and what the deployment can send.
pub struct Writer<'a> {
    pub screening_hash_key: Option<&'a crate::messaging::hash_key::HashKey>,
    pub keys: &'a DigestKeys,
    pub unit: BusinessUnitId,
    /// The actor of the audit rows.
    pub actor: Actor,
    pub trace_id: Option<TraceId>,
    /// The time of the write. Never the date of an imported row: that is [`Activity::At`].
    pub at: Timestamp,
    /// Whether the organization has a code channel account, for a notice by phone.
    pub code_channel: bool,
    /// Whether an email sender is configured.
    pub email: bool,
    pub public_origin: Option<&'a str>,
    /// Enqueues the privacy notice email in the write's transaction; `None` without the
    /// durable workers.
    pub deliver_notice: Option<&'a DeliverNoticeJob>,
}

/// The settings of the unit that the retention date follows, as the caller's transaction read
/// them.
#[derive(Clone, Copy)]
pub struct Controller<'a> {
    pub country_code: &'a str,
    pub retention_days: Option<u32>,
}

#[derive(Debug, thiserror::Error)]
pub enum CandidateWriteError {
    #[error(transparent)]
    Database(#[from] DbError),
    /// Other candidates of the unit hold keys of the write. Nothing was written.
    #[error("another candidate holds a key")]
    KeyHeld(Vec<KeyHolder>),
    /// A unique index fired: two writes at the same moment. The transaction is lost.
    #[error("a key was taken by a write at the same time")]
    KeyRaced,
    #[error("candidate not found")]
    NotFound,
    /// A resume was stored after the caller decided that it needs no resume queue.
    #[error("a resume was stored while the contact keys changed")]
    ResumeStored,
}

impl From<WriteError> for CandidateWriteError {
    fn from(error: WriteError) -> Self {
        match error {
            WriteError::KeyHeld(_) => Self::KeyRaced,
            WriteError::Database(error) => Self::Database(error),
        }
    }
}

/// What is left to send once the transaction has committed. The phone notice has no entry: its
/// first turn finds the open notice of the candidate by itself.
#[derive(Default)]
pub struct AfterCommit {
    /// The privacy notice email to dispatch when no worker has it.
    pub notice_attempt: Option<Uuid>,
    /// Key change notices, with the outcome each one settles.
    pub key_notices: Vec<(Uuid, OutboundEmail)>,
}

pub struct Written {
    /// The record as the transaction leaves it.
    pub candidate: Candidate,
    pub after_commit: AfterCommit,
}

pub struct NewCandidate<'a> {
    pub fields: &'a ValidCandidate,
    pub preferences: Option<&'a JobPreferences>,
    pub controller: Controller<'a>,
    pub created_by: CreatedBy,
    /// A new candidate has nothing to keep: [`Activity::Keep`] is the time of the write.
    pub activity: Activity,
}

/// Creates a candidate. The caller holds the unit row `FOR SHARE` and read
/// [`NewCandidate::controller`] from it. Takes the number lock, so it comes after every other
/// lock of the transaction but the importer's batch row.
pub async fn create(
    tx: &mut TenantTx,
    writer: &Writer<'_>,
    input: NewCandidate<'_>,
) -> Result<Written, CandidateWriteError> {
    create_with_notice(tx, writer, input, None).await
}

/// The outreach backstop owns delivery for an imported candidate.
pub async fn create_sourced(
    tx: &mut TenantTx,
    writer: &Writer<'_>,
    input: NewCandidate<'_>,
    due_at: Timestamp,
) -> Result<Written, CandidateWriteError> {
    create_with_notice(tx, writer, input, Some(due_at)).await
}

async fn create_with_notice(
    tx: &mut TenantTx,
    writer: &Writer<'_>,
    input: NewCandidate<'_>,
    deferred: Option<Timestamp>,
) -> Result<Written, CandidateWriteError> {
    let unit = writer.unit;
    let fields = input.fields;
    let last_activity_at = match input.activity {
        Activity::At(at) => at,
        Activity::Now | Activity::Keep => writer.at,
    };
    let dates = dates(input.controller, fields, last_activity_at)?;
    repo::number_locks::lock(tx, writer.keys, fields.phone.iter().map(String::as_str)).await?;
    refuse_held_keys(tx, unit, None, fields).await?;
    let id = repo::candidates::create_dated(
        tx,
        writer.keys,
        unit,
        CandidateId::new(),
        fields,
        input.created_by,
        writer.at,
        dates,
    )
    .await?
    .id;
    if let Some(preferences) = input.preferences {
        repo::candidates::set_job_preferences(tx, unit, id, preferences).await?;
    }
    audit(tx, writer, id, AuditEvent::CandidateCreated).await?;
    audit_contact_keys(tx, writer, id, None, fields).await?;
    let attempt = if let Some(due_at) = deferred {
        let state = notice::NoticeState {
            status: Some(notice::NoticeStatus::Pending),
            due_at: Some(due_at),
            ..Default::default()
        };
        repo::privacy_notice::put(tx, unit, id, &state).await?;
        None
    } else {
        // The privacy notice is owed to the candidate because their data was not collected from them
        // (GDPR art. 14): an attempt for the email, or the undelivered outcome, in this transaction.
        // The email is sent after the commit.
        let attempt = notice::on_created(
            tx,
            writer.keys,
            unit,
            id,
            fields.email.as_deref(),
            phone_channel(writer, fields.phone.is_some()),
            writer.public_origin,
            &notice_audit(writer),
            writer.at,
        )
        .await?;
        enqueue_notice(tx, writer, id, attempt).await?;
        attempt
    };
    let candidate = repo::candidates::get(tx, unit, id)
        .await?
        .ok_or(CandidateWriteError::NotFound)?;
    Ok(Written {
        candidate,
        after_commit: AfterCommit {
            notice_attempt: attempt,
            key_notices: Vec::new(),
        },
    })
}

pub struct Change<'a> {
    /// The record the caller locked `FOR UPDATE`.
    pub current: &'a Candidate,
    /// Its fields, which a candidate that is not anonymized has.
    pub stored: &'a ValidCandidate,
    pub fields: &'a ValidCandidate,
    /// Only preferences that differ from the stored ones.
    pub preferences: Option<&'a JobPreferences>,
    pub controller: Controller<'a>,
    pub activity: Activity,
    /// Needed when the candidate has resume data and a contact key changes.
    pub resumes: Option<&'a dyn ResumeQueue>,
}

/// Changes a candidate, such as by adding a key. Takes the old and new proof-number locks
/// before the outreach address and enrollment locks.
pub async fn update(
    tx: &mut TenantTx,
    writer: &Writer<'_>,
    change: Change<'_>,
) -> Result<Written, CandidateWriteError> {
    let unit = writer.unit;
    let id = change.current.id;
    let (stored, fields) = (change.stored, change.fields);
    let dates = match change.activity {
        Activity::Now => Some(dates(change.controller, fields, writer.at)?),
        Activity::At(at) => Some(dates(change.controller, fields, at)?),
        Activity::Keep => None,
    };
    // The candidate is locked; the number locks of the old and the new phone come first, in
    // ascending key order (ADR 0010 section 5).
    repo::number_locks::lock(
        tx,
        writer.keys,
        stored
            .phone
            .iter()
            .chain(fields.phone.iter())
            .map(String::as_str),
    )
    .await?;
    let contact_changed = stored.email != fields.email || stored.phone != fields.phone;
    if contact_changed {
        repo::outreach::lock_lifecycle(
            tx,
            unit,
            id,
            writer.screening_hash_key,
            &[
                (stored.email.as_deref(), stored.phone.as_deref()),
                (fields.email.as_deref(), fields.phone.as_deref()),
            ],
            repo::outreach::LifecycleRows::Active,
        )
        .await?;
    }
    refuse_held_keys(tx, unit, Some(id), fields).await?;
    let (candidate, _) =
        repo::candidates::update_dated(tx, writer.keys, unit, id, fields, dates, writer.at)
            .await?
            .ok_or(CandidateWriteError::NotFound)?;
    if let Some(preferences) = change.preferences {
        repo::candidates::set_job_preferences(tx, unit, id, preferences).await?;
    }
    // A change of the name or a contact reaches every open board of the candidate's
    // jobs as one IDs-only event (spec §7.10): the phone decides which resumes count for
    // the card. The candidate row is locked.
    if stored.full_name != fields.full_name
        || stored.email != fields.email
        || stored.phone != fields.phone
    {
        crate::pipeline::events::record_candidates_changed(tx, unit, id).await?;
    }
    let mut changed = changed_fields(stored, fields);
    if change.preferences.is_some() {
        changed.push(CandidateField::JobPreferences);
    }
    audit(
        tx,
        writer,
        id,
        AuditEvent::CandidateUpdated { fields: changed },
    )
    .await?;
    audit_contact_keys(tx, writer, id, Some(stored), fields).await?;
    let key_notices = prepare_key_notices(tx, writer, id, stored, fields).await?;
    // A change of the email may end the attempt the notice is on, or reopen a notice that went to
    // the old address, in this transaction; the email is sent after the commit.
    let attempt = if contact_changed {
        let canonical = |phone: &str| {
            crate::country_packs::CountryPackRegistry::packs()
                .iter()
                .find_map(|pack| pack.canonical_mobile(phone))
                .unwrap_or_else(|| phone.to_owned())
        };
        let phone_changed =
            stored.phone.as_deref().map(canonical) != fields.phone.as_deref().map(canonical);
        repo::outreach::recipient_changed(
            tx,
            unit,
            id,
            stored.email != fields.email,
            phone_changed,
            writer.at,
            writer.actor,
        )
        .await?;
        notice_after_change(tx, writer, id, stored, fields).await?
    } else {
        None
    };
    enqueue_notice(tx, writer, id, attempt).await?;
    // Which resumes an AI call may read follows the keys (resume matching spec §7.11).
    if contact_changed {
        record_addresses(tx, writer.keys, unit, id).await?;
    }
    if contact_changed && has_resume_data(tx, unit, id).await? {
        // A resume stored since the caller looked: nothing is written, and a retry finds it.
        let queue = change.resumes.ok_or(CandidateWriteError::ResumeStored)?;
        Hooks {
            keys: writer.keys,
            queue,
        }
        .key_changed(tx, unit, id, writer.at)
        .await?;
    }
    // The row as `update_dated` returned it does not hold preferences written after it.
    let candidate = if contact_changed || change.preferences.is_some() {
        repo::candidates::get(tx, unit, id)
            .await?
            .ok_or(CandidateWriteError::NotFound)?
    } else {
        candidate
    };
    Ok(Written {
        candidate,
        after_commit: AfterCommit {
            notice_attempt: attempt,
            key_notices,
        },
    })
}

/// The retention date after activity at `last_activity_at` (consent spec §6.4), under the
/// effective profile of the unit's country and the candidate's country of residence (§6.3).
fn dates(
    controller: Controller<'_>,
    fields: &ValidCandidate,
    last_activity_at: Timestamp,
) -> Result<Dates, DbError> {
    let country = CountryCode::parse(controller.country_code)
        .ok_or_else(|| DbError::Query("invalid business-unit country".into()))?;
    let profile = candidates::effective_profile(country, fields.country);
    Ok(Dates {
        last_activity_at,
        retention_until: candidates::retention_until(
            last_activity_at,
            candidates::retention_days(&profile, controller.retention_days),
        ),
    })
}

async fn refuse_held_keys(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    except: Option<CandidateId>,
    fields: &ValidCandidate,
) -> Result<(), CandidateWriteError> {
    let holders = repo::candidates::conflicts(tx, unit, except, fields.into()).await?;
    if holders.is_empty() {
        Ok(())
    } else {
        Err(CandidateWriteError::KeyHeld(holders))
    }
}

/// Writes one `audit_logs` row about `candidate`.
async fn audit(
    tx: &mut TenantTx,
    writer: &Writer<'_>,
    candidate: CandidateId,
    event: AuditEvent,
) -> Result<(), DbError> {
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(writer.unit),
            actor: writer.actor,
            subject: Subject::Candidate(candidate),
            event,
            trace_id: writer.trace_id.clone(),
            occurred_at: writer.at,
        },
    )
    .await?;
    Ok(())
}

/// The names of the fields that differ between `before` and `after`.
fn changed_fields(before: &ValidCandidate, after: &ValidCandidate) -> Vec<CandidateField> {
    let mut fields = Vec::new();
    if before.full_name != after.full_name {
        fields.push(CandidateField::FullName);
    }
    if before.email != after.email {
        fields.push(CandidateField::Email);
    }
    if before.phone != after.phone {
        fields.push(CandidateField::Phone);
    }
    if before.tax_id != after.tax_id {
        fields.push(CandidateField::TaxId);
    }
    if before.linkedin_url != after.linkedin_url {
        fields.push(CandidateField::LinkedinUrl);
    }
    if before.country != after.country {
        fields.push(CandidateField::CountryCode);
    }
    if before.postal_code != after.postal_code {
        fields.push(CandidateField::PostalCode);
    }
    if before.locale != after.locale {
        fields.push(CandidateField::Locale);
    }
    fields
}

/// Writes `candidate.contact_key_changed` for each of the email and the phone that `after` adds,
/// changes or clears relative to `before` (`None` for a new candidate): the key kind and the
/// change, never a value (ADR 0010 section 5).
async fn audit_contact_keys(
    tx: &mut TenantTx,
    writer: &Writer<'_>,
    candidate: CandidateId,
    before: Option<&ValidCandidate>,
    after: &ValidCandidate,
) -> Result<(), DbError> {
    let keys = [
        (
            ContactKey::Email,
            before.and_then(|before| before.email.as_ref()),
            after.email.as_ref(),
        ),
        (
            ContactKey::Phone,
            before.and_then(|before| before.phone.as_ref()),
            after.phone.as_ref(),
        ),
    ];
    for (key, old, new) in keys {
        if let Some(change) = ContactKeyChange::between(old, new) {
            audit(
                tx,
                writer,
                candidate,
                AuditEvent::CandidateContactKeyChanged { key, change },
            )
            .await?;
        }
    }
    Ok(())
}

/// Prepares one email per changed key that has an eligible inbox. With no reachable channel,
/// records the outcome in the same transaction as the change.
async fn prepare_key_notices(
    tx: &mut TenantTx,
    writer: &Writer<'_>,
    candidate: CandidateId,
    before: &ValidCandidate,
    after: &ValidCandidate,
) -> Result<Vec<(Uuid, OutboundEmail)>, DbError> {
    let targets = [
        (
            ContactKey::Email,
            before.email != after.email,
            before.email.as_deref(),
        ),
        (
            ContactKey::Phone,
            before.phone != after.phone,
            after.email.as_deref(),
        ),
    ];
    let organization = if writer.email
        && writer.public_origin.is_some()
        && targets
            .iter()
            .any(|(_, changed, address)| *changed && address.is_some())
    {
        repo::organizations::current(tx).await?
    } else {
        None
    };
    let mut messages = Vec::new();
    for (key, changed, address) in targets {
        if !changed {
            continue;
        }
        if let (Some(to), Some(origin), Some(org)) = (address, writer.public_origin, &organization)
        {
            let message =
                notice::key_change_email(key, to, after.locale, origin, &org.slug, &org.name);
            if let Ok(message) = message {
                let id = key_notices::prepare(
                    tx,
                    writer.unit,
                    candidate,
                    key,
                    &notice_audit(writer),
                    writer.at,
                )
                .await?;
                messages.push((id, message));
                continue;
            }
        }
        let reason = if address.is_some() || after.phone.is_some() {
            Undelivered::ChannelUnavailable
        } else {
            Undelivered::NoAddress
        };
        audit(
            tx,
            writer,
            candidate,
            AuditEvent::KeyNoticeUndelivered { key, reason },
        )
        .await?;
    }
    Ok(messages)
}

/// Moves the privacy notice to the new contact keys. Returns the email attempt, if any.
async fn notice_after_change(
    tx: &mut TenantTx,
    writer: &Writer<'_>,
    candidate: CandidateId,
    stored: &ValidCandidate,
    fields: &ValidCandidate,
) -> Result<Option<Uuid>, DbError> {
    // The outreach backstop takes the current address at delivery. A contact edit
    // before its deadline must not start the ordinary, immediate notice path.
    if crate::repo::outreach::profile(tx, writer.unit, candidate)
        .await?
        .is_some_and(|profile| profile.due_at.is_some() && profile.given_at.is_none())
    {
        return Ok(None);
    }
    let channel = phone_channel(writer, fields.phone.is_some());
    let email_attempt = notice::after_change(
        tx,
        writer.keys,
        writer.unit,
        candidate,
        stored.email.as_deref(),
        fields.email.as_deref(),
        channel,
        writer.public_origin,
        &notice_audit(writer),
        writer.at,
    )
    .await?;
    // A correction of the phone ends the number's open notice row and, when the notice is
    // still owed by phone (or was sent to the number that changed), gives it to the new keys.
    let phone_attempt = if stored.phone == fields.phone {
        None
    } else {
        notice::after_phone_change(
            tx,
            writer.keys,
            writer.unit,
            candidate,
            stored.phone.as_deref(),
            fields.phone.as_deref(),
            fields.email.as_deref(),
            channel,
            writer.public_origin,
            &notice_audit(writer),
            writer.at,
        )
        .await?
    };
    Ok(email_attempt.or(phone_attempt))
}

fn notice_audit(writer: &Writer<'_>) -> AuditContext {
    AuditContext {
        actor: writer.actor,
        trace_id: writer.trace_id.clone(),
    }
}

/// What the candidate's phone offers the privacy notice: the code channel's account decides
/// between the notice row and `channel_unavailable` (ADR 0010 section 7).
fn phone_channel(writer: &Writer<'_>, has_phone: bool) -> PhoneChannel {
    if !has_phone {
        PhoneChannel::None
    } else if writer.code_channel {
        PhoneChannel::Configured
    } else {
        PhoneChannel::Unavailable
    }
}

async fn enqueue_notice(
    tx: &mut TenantTx,
    writer: &Writer<'_>,
    candidate: CandidateId,
    attempt: Option<Uuid>,
) -> Result<(), DbError> {
    if let (Some(job), Some(attempt)) = (writer.deliver_notice, attempt) {
        crate::privacy::jobs::enqueue_notice(job, tx, writer.unit, candidate, attempt).await?;
    }
    Ok(())
}
