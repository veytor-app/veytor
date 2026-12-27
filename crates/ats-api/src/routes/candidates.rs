//! Candidates (consent and privacy spec §5.1, §6.3, §6.4, §7.1): create, list, read, and update
//! the candidates of one business unit. There is no `DELETE`: removing a candidate's data is
//! erasure.
//!
//! Every route runs under `/v1/business-units/{business_unit_id}/…` through
//! [`BusinessUnitScope`]: a unit of another organization is `404`, a unit the caller may not read
//! is `403`. A candidate addressed by its ID is then looked up in that unit (`404` when it is not
//! there, also for a candidate of another unit or organization) before the permission is checked
//! (`403`), so another organization's candidate is indistinguishable from one that does not
//! exist.
//!
//! `retention_until` follows the effective privacy profile of the unit's country and the
//! candidate's country of residence, and is recomputed whenever the record changes. Every PII
//! field of a response passes through the build's PII masker.

use ats_core::resumes::hooks::{Hooks, has_resume_data};
use ats_core::resumes::location::record_addresses;
use std::fmt;

use std::collections::{BTreeMap, BTreeSet, HashMap};

use ats_core::auth::permissions::UnitPermission;
use ats_core::candidates::identity::KeyKind;
use ats_core::candidates::preferences;
use ats_core::candidates::{
    self, CandidateDraft, ListCursor, TaxIdInput, ValidCandidate, ValidationContext,
};
use ats_core::country_packs::{CountryCode, NoticeLocale, Purpose};
use ats_core::email::OutboundEmail;
use ats_core::extensions::pii::PiiField;
use ats_core::ids::CandidateId;
use ats_core::privacy::audit::{
    Actor, AuditEvent, CandidateField, ContactKey, ContactKeyChange, NewAuditEntry, ReceivedVia,
    Subject, TraceId, Undelivered,
};
use ats_core::privacy::consents::{self, ConsentState};
use ats_core::privacy::key_notices;
use ats_core::privacy::notice::{self, AuditContext as NoticeAudit, NoticeStatus, PublicNotice};
use ats_core::repo;
use ats_core::repo::candidates::{Candidate, CreatedBy, KeyHolder, WriteError};
use ats_core::tenancy::TenantTx;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::{AuthContext, BusinessUnitScope};
use crate::error::{ApiError, ApiJson, FieldError, KeyConflict, ProblemDetails};
use crate::request_id::RequestId;
use crate::resume_matching_contract::CandidateResumeSummary;
use crate::routes::auth::trace_id;
use crate::routes::masking::PersonMasker;
use crate::routes::patch::present;
use crate::routes::portal::ConsentSummary;
use crate::routes::resumes::candidate_summaries;
use crate::routes::team::database_error;
use crate::talent_pool_contract::{DesiredPay, JobPreferences};

/// The default and the largest page of the list.
pub const DEFAULT_LIMIT: u32 = 50;
pub const MAX_LIMIT: u32 = 100;

/// The language of a candidate's emails and notices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub enum CandidateLocale {
    #[serde(rename = "en-US")]
    EnUs,
    #[serde(rename = "pt-BR")]
    PtBr,
}

impl From<NoticeLocale> for CandidateLocale {
    fn from(locale: NoticeLocale) -> Self {
        match locale {
            NoticeLocale::EnUs => Self::EnUs,
            NoticeLocale::PtBr => Self::PtBr,
        }
    }
}

impl From<CandidateLocale> for NoticeLocale {
    fn from(locale: CandidateLocale) -> Self {
        match locale {
            CandidateLocale::EnUs => Self::EnUs,
            CandidateLocale::PtBr => Self::PtBr,
        }
    }
}

/// A candidate.
// `Debug` never shows the name, email, or phone (REL-08). These notes are plain comments so the
// OpenAPI description stays as it is.
#[derive(Serialize, ToSchema)]
pub struct CandidateBody {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub business_unit_id: Uuid,
    /// `null` once anonymized. Shortened to the given name and the last name's initial for a
    /// masked caller.
    pub full_name: Option<String>,
    /// `null` when not given, once anonymized, or when masked for the caller (listed in
    /// `masked_fields`).
    pub email: Option<String>,
    /// E.164. `null` when not given, once anonymized, or when masked for the caller (listed in
    /// `masked_fields`).
    pub phone: Option<String>,
    /// The person tax ID on file: its kind, never its value. `null` when none is on file, once
    /// anonymized, or when masked for the caller (listed in `masked_fields`).
    pub tax_id: Option<TaxIdOnFile>,
    /// The canonical form `https://www.linkedin.com/in/<slug>`. `null` when not given, once
    /// anonymized, or when masked for the caller (listed in `masked_fields`). Veytor never
    /// requests it.
    pub linkedin_url: Option<String>,
    /// In the form of the pack of the country of residence. `null` when not given, once
    /// anonymized, or when masked for the caller (listed in `masked_fields`).
    pub postal_code: Option<String>,
    /// Country of residence, ISO 3166-1 alpha-2. Selects the second privacy profile.
    pub country_code: Option<String>,
    pub locale: CandidateLocale,
    /// The pay and contract types the candidate wants, as staff recorded them. `null` once
    /// anonymized, or when masked for the caller (listed in `masked_fields`).
    #[schema(required = true)]
    pub job_preferences: Option<JobPreferences>,
    /// Incremented by every write that changes or clears the phone. A staff statement that names
    /// the phone carries the value the user saw (`409 candidate.phone_changed` otherwise).
    pub phone_revision: i32,
    /// When the phone was enrolled or last used to sign in. `null` for a phone that nobody proved
    /// or checked, and without a phone. A number staff typed is not enrolled.
    #[schema(format = "date-time")]
    pub phone_enrolled_at: Option<String>,
    #[schema(format = "date-time")]
    pub created_at: String,
    /// Set at creation and by every change to the record by staff.
    #[schema(format = "date-time")]
    pub last_activity_at: String,
    /// When the candidate's data is due for anonymization: the effective privacy profile's
    /// retention after the last activity, or its legal hold when that is longer.
    #[schema(format = "date-time")]
    pub retention_until: String,
    /// Set once by erasure. Every PII field is `null` from then on.
    #[schema(format = "date-time")]
    pub anonymized_at: Option<String>,
    /// The state of the privacy notice the candidate is owed because their data was not collected
    /// from them (GDPR art. 14, LGPD art. 9); `null` for a candidate who is not owed one.
    pub privacy_notice: Option<PrivacyNoticeBody>,
    /// The state of each consent purpose, from the consent ledger. Only the candidate changes
    /// it, in the privacy portal.
    pub consents: ConsentSummary,
    /// The fields masked for the caller, written as `null`. Always empty in the Community
    /// Edition; in the Enterprise Edition a `client_reviewer` of an external-client unit gets
    /// `email`, `phone`, `tax_id`, `linkedin_url`, `postal_code` and `job_preferences` here and a
    /// `full_name` shortened to the given name and the last name's initial.
    pub masked_fields: Vec<String>,
    /// The candidate's resumes. `null` for a candidate with no document.
    #[schema(required = true)]
    pub resume: Option<CandidateResumeSummary>,
}

/// The privacy notice of a candidate: whether it was given, and whether it is overdue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct PrivacyNoticeBody {
    /// `pending` (an email not yet accepted by the provider, or a notice reopened by a correction
    /// of the address it went to), `sent`, `ambiguous` (a send that may or may not have reached
    /// the person: give the notice another way), `undelivered`, or `recorded` (staff gave it
    /// outside Veytor).
    pub status: String,
    /// For `sent`: `email`. For `ambiguous`: `email`. For `undelivered`: `no_address` or
    /// `channel_unavailable`. For `recorded`: `in_person`, `phone_call`, `letter`, or `other`.
    pub outcome: Option<String>,
    /// The legal deadline: the candidate's creation plus 30 days. A correction never moves it.
    #[schema(format = "date-time")]
    pub due_at: Option<String>,
    /// When the notice was sent, or the date staff recorded that it was given.
    #[schema(format = "date-time")]
    pub at: Option<String>,
    /// Whether the person is still owed the notice and its deadline has come. A notice reopened
    /// after its deadline is overdue at once and stays overdue until the replacement is accepted.
    pub overdue: bool,
}

/// A person tax ID that is on file. The value itself is never stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct TaxIdOnFile {
    /// The kind of the country pack, such as `cpf`.
    pub kind: String,
    /// Always `true`.
    pub on_file: bool,
}

/// A tax ID to validate and keep as a keyed digest.
// `Debug` never shows the value (REL-08).
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TaxIdRequest {
    /// A person tax ID kind of the country pack of the candidate's country (else the unit's),
    /// such as `cpf`.
    pub kind: String,
    /// The number, in any usual spelling. Validated by the pack, checksum included, and never
    /// stored or returned.
    pub value: String,
}

impl fmt::Debug for TaxIdRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TaxIdRequest")
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

impl From<TaxIdRequest> for TaxIdInput {
    fn from(request: TaxIdRequest) -> Self {
        Self::Value {
            kind: request.kind,
            value: request.value,
        }
    }
}

impl fmt::Debug for CandidateBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CandidateBody")
            .field("id", &self.id)
            .field("business_unit_id", &self.business_unit_id)
            .field("full_name", &"[REDACTED]")
            .field("email", &"[REDACTED]")
            .field("phone", &"[REDACTED]")
            .field("tax_id", &self.tax_id.as_ref().map(|_| "[REDACTED]"))
            .field("linkedin_url", &"[REDACTED]")
            .field("postal_code", &"[REDACTED]")
            .field("country_code", &self.country_code)
            .field("locale", &self.locale)
            .field("job_preferences", &"[REDACTED]")
            .field("phone_revision", &self.phone_revision)
            .field("anonymized_at", &self.anonymized_at)
            .field("consents", &self.consents)
            .field("masked_fields", &self.masked_fields)
            .finish()
    }
}

/// A page of a business unit's candidates.
#[derive(Debug, Serialize, ToSchema)]
pub struct CandidateList {
    /// Newest first.
    pub items: Vec<CandidateBody>,
    /// Pass it as `cursor` for the next page; `null` on the last page.
    pub next_cursor: Option<String>,
}

/// A new candidate.
// `Debug` never shows the name, email, or phone (REL-08).
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateCandidate {
    /// 1 to 200 characters after trimming.
    pub full_name: String,
    /// A valid address; stored lowercased. Unique in the business unit among candidates who are
    /// not anonymized. A candidate has at least one of `email`, `phone`, `tax_id` and
    /// `linkedin_url`; with none the request is `422 candidate.identity_required`.
    #[serde(default)]
    pub email: Option<String>,
    /// A phone number. Stored in E.164, such as `+14155550123`; a national number is read in
    /// `phone_country_code`, else `country_code`, else the unit's country. Unique in the
    /// business unit among candidates who are not anonymized.
    #[serde(default)]
    pub phone: Option<String>,
    /// The country a national `phone` is read in, ISO 3166-1 alpha-2, uppercase. Not stored.
    #[serde(default)]
    pub phone_country_code: Option<String>,
    /// A person tax ID. Unique in the business unit among candidates who are not anonymized.
    #[serde(default)]
    pub tax_id: Option<TaxIdRequest>,
    /// A LinkedIn profile URL, such as `https://www.linkedin.com/in/name`. Stored in its
    /// canonical form and unique in the business unit among candidates who are not anonymized.
    #[serde(default)]
    pub linkedin_url: Option<String>,
    /// A postal code of `country_code`, else of the unit's country, stored in that pack's form.
    #[serde(default)]
    pub postal_code: Option<String>,
    /// Country of residence, ISO 3166-1 alpha-2, uppercase.
    #[serde(default)]
    pub country_code: Option<String>,
    /// Default `en-US`.
    #[serde(default)]
    pub locale: Option<CandidateLocale>,
    /// Contract type IDs come from the pack of `country_code`, else of the unit's country.
    #[serde(default)]
    #[schema(nullable = false)]
    pub job_preferences: Option<JobPreferences>,
}

impl fmt::Debug for CreateCandidate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateCandidate")
            .field("country_code", &self.country_code)
            .field("locale", &self.locale)
            .finish_non_exhaustive()
    }
}

/// Changes to a candidate. Every member is optional; a missing member keeps its value, and
/// `null` clears a key while another remains (`422 candidate.identity_required` otherwise).
// `Debug` never shows the name, email, or phone (REL-08).
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateCandidate {
    #[serde(default)]
    #[schema(nullable = false)]
    pub full_name: Option<String>,
    /// `null` removes the email.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>)]
    pub email: Option<Option<String>>,
    /// `null` removes the phone.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>)]
    pub phone: Option<Option<String>>,
    /// The country a national `phone` of this request is read in. Not stored.
    #[serde(default)]
    #[schema(nullable = false)]
    pub phone_country_code: Option<String>,
    /// `null` removes the tax ID. A missing member keeps the one on file.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<TaxIdRequest>)]
    pub tax_id: Option<Option<TaxIdRequest>>,
    /// `null` removes the profile URL.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>)]
    pub linkedin_url: Option<Option<String>>,
    /// `null` removes the postal code. A missing member keeps the one on file.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>)]
    pub postal_code: Option<Option<String>>,
    /// `null` removes the country of residence.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>)]
    pub country_code: Option<Option<String>>,
    #[serde(default)]
    #[schema(nullable = false)]
    pub locale: Option<CandidateLocale>,
    /// Replaces both preferences; a `null` `desired_pay` clears the pay. A missing member keeps
    /// what is on file.
    #[serde(default)]
    #[schema(nullable = false)]
    pub job_preferences: Option<JobPreferences>,
    /// The `job_preferences` the caller last read, as a precondition of the whole request: when
    /// the stored ones differ, the request answers `409 job-preferences-changed` and changes
    /// nothing. Contract types compare as a set and pay exactly. A missing member checks nothing.
    /// A caller for whom `job_preferences` is masked may not send it (`403`).
    #[serde(default)]
    #[schema(nullable = false)]
    pub expected_job_preferences: Option<JobPreferences>,
}

impl fmt::Debug for UpdateCandidate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpdateCandidate")
            .field("country_code", &self.country_code)
            .field("locale", &self.locale)
            .finish_non_exhaustive()
    }
}

/// Query parameters of the list.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListCandidatesQuery {
    /// The `next_cursor` of the previous page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// 1 to 100. Default 50.
    #[serde(default)]
    #[param(minimum = 1, maximum = 100)]
    pub limit: Option<u32>,
    /// Include anonymized candidates. Default `false`.
    #[serde(default)]
    pub include_anonymized: Option<bool>,
}

fn validate(
    state: &AppState,
    scope: &BusinessUnitScope,
    controller_country: &str,
    draft: CandidateDraft,
) -> Result<ValidCandidate, ApiError> {
    let unit_country = CountryCode::parse(controller_country)
        .ok_or_else(|| ApiError::internal("a business unit holds an unknown country code"))?;
    candidates::validate(
        draft,
        &ValidationContext {
            organization: scope.ctx.organization_id,
            unit_country,
            keys: &state.digest_keys,
        },
    )
    .map_err(|issues| ApiError::Validation(issues.into_iter().map(FieldError::from).collect()))
}

/// The requested preferences, checked against the pack of the candidate's country, else the
/// unit's.
fn validate_preferences(
    requested: JobPreferences,
    candidate: &ValidCandidate,
    controller_country: &str,
    stored_contract_types: &[String],
) -> Result<preferences::JobPreferences, ApiError> {
    let country = match candidate.country {
        Some(country) => country,
        None => CountryCode::parse(controller_country)
            .ok_or_else(|| ApiError::internal("a business unit holds an unknown country code"))?,
    };
    preferences::JobPreferences {
        desired_pay: requested.desired_pay.map(|pay| preferences::DesiredPay {
            min_cents: pay.min_cents,
            currency: pay.currency,
            period: pay.period.into(),
        }),
        contract_types: requested.contract_types,
    }
    .validate(country, stored_contract_types)
    .map_err(|issues| ApiError::Validation(issues.into_iter().map(FieldError::from).collect()))
}

/// The precondition of `expected_job_preferences`: the stored preferences are still the ones the
/// caller read.
fn require_preferences(
    scope: &BusinessUnitScope,
    state: &AppState,
    expected: JobPreferences,
    stored: &preferences::JobPreferences,
) -> Result<(), ApiError> {
    let masker = PersonMasker {
        masker: state.extensions.pii_masker.as_ref(),
        viewer: scope.ctx.viewer(),
        business_unit: scope.business_unit.id,
    };
    // Refused before the comparison: its answer would reveal a masked value.
    if !masker.reveals(PiiField::JobPreferences) {
        return Err(ApiError::Forbidden);
    }
    let stored = preferences_body(stored.clone());
    let pay = |pay: Option<DesiredPay>| pay.map(|pay| (pay.min_cents, pay.currency, pay.period));
    let types = |types: Vec<String>| types.into_iter().collect::<BTreeSet<_>>();
    if pay(expected.desired_pay) != pay(stored.desired_pay)
        || types(expected.contract_types) != types(stored.contract_types)
    {
        return Err(ApiError::JobPreferencesChanged);
    }
    Ok(())
}

fn preferences_body(stored: preferences::JobPreferences) -> JobPreferences {
    JobPreferences {
        desired_pay: stored.desired_pay.map(|pay| DesiredPay {
            min_cents: pay.min_cents,
            currency: pay.currency,
            period: pay.period.into(),
        }),
        contract_types: stored.contract_types,
    }
}

/// The PII field that governs what a caller sees of a key (ADR 0010 section 3).
pub(crate) fn pii_field(key: KeyKind) -> PiiField {
    match key {
        KeyKind::Email => PiiField::Email,
        KeyKind::Phone => PiiField::Phone,
        KeyKind::TaxId => PiiField::PersonalTaxId,
        KeyKind::LinkedinUrl => PiiField::ProfileUrl,
    }
}

/// The collisions the caller may see: a key is listed, with its holder, only when the caller sees
/// that key unmasked and has `candidates.read` in the unit (ADR 0010 section 3). The same list
/// answers the read-then-write check and the unique-index backstop, so a masked caller learns
/// from a conflict nothing it could not read from the candidate.
fn visible_conflicts(
    state: &AppState,
    scope: &BusinessUnitScope,
    holders: Vec<KeyHolder>,
) -> Vec<KeyConflict> {
    if scope
        .ctx
        .require_in(scope.business_unit.id, UnitPermission::CandidatesRead)
        .is_err()
    {
        return Vec::new();
    }
    let masker = PersonMasker {
        masker: state.extensions.pii_masker.as_ref(),
        viewer: scope.ctx.viewer(),
        business_unit: scope.business_unit.id,
    };
    holders
        .into_iter()
        .filter(|holder| masker.reveals(pii_field(holder.key)))
        .map(|holder| KeyConflict {
            key: holder.key.as_str().to_owned(),
            candidate_id: holder.candidate_id.as_uuid(),
        })
        .collect()
}

/// The `409` for a unique index that fired (two writes at the same moment). The failed
/// transaction is gone, so the holders are read again in a new one; the key whose index fired
/// is listed only when its holder is found and the caller may see it.
async fn backstop_conflict(
    scope: &BusinessUnitScope,
    state: &AppState,
    except: Option<CandidateId>,
    valid: &ValidCandidate,
) -> ApiError {
    let holders = async {
        let mut tx = scope.ctx.tenant_tx().await?;
        let holders =
            repo::candidates::conflicts(&mut tx, scope.business_unit.id, except, valid.into())
                .await?;
        drop(tx);
        Ok::<_, ApiError>(holders)
    }
    .await;
    match holders {
        Ok(holders) => ApiError::CandidateKeyHeld {
            conflicts: visible_conflicts(state, scope, holders),
        },
        Err(err) => err,
    }
}

/// A path ID that is not a UUID names no candidate: `404`.
fn candidate_id(raw: &str) -> Result<CandidateId, ApiError> {
    Uuid::parse_str(raw)
        .map(CandidateId::from_uuid)
        .map_err(|_| ApiError::NotFound)
}

fn created_by(ctx: &AuthContext) -> CreatedBy {
    ctx.created_by()
}

fn actor(ctx: &AuthContext) -> Actor {
    ctx.actor()
}

/// Writes one `audit_logs` row about `candidate` in `tx`, by the caller.
async fn audit(
    tx: &mut TenantTx,
    scope: &BusinessUnitScope,
    candidate: CandidateId,
    event: AuditEvent,
    request_id: &Option<Extension<RequestId>>,
    now: jiff::Timestamp,
) -> Result<(), ApiError> {
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(scope.business_unit.id),
            actor: actor(&scope.ctx),
            subject: Subject::Candidate(candidate),
            event,
            trace_id: TraceId::parse(trace_id(request_id)),
            occurred_at: now,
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
    scope: &BusinessUnitScope,
    candidate: CandidateId,
    before: Option<&ValidCandidate>,
    after: &ValidCandidate,
    request_id: &Option<Extension<RequestId>>,
    now: jiff::Timestamp,
) -> Result<(), ApiError> {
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
                scope,
                candidate,
                AuditEvent::CandidateContactKeyChanged { key, change },
                request_id,
                now,
            )
            .await?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
/// Prepares one email per changed key that has an eligible inbox. With no reachable channel,
/// records the outcome in the same transaction as the change.
async fn prepare_key_notices(
    tx: &mut TenantTx,
    state: &AppState,
    scope: &BusinessUnitScope,
    candidate: CandidateId,
    before: &ValidCandidate,
    after: &ValidCandidate,
    request_id: &Option<Extension<RequestId>>,
) -> Result<Vec<(Uuid, OutboundEmail)>, ApiError> {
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
    let organization = if state.email.is_some()
        && state.auth.public_origin.is_some()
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
        if let (Some(to), Some(origin), Some(org)) =
            (address, &state.auth.public_origin, &organization)
        {
            let message =
                notice::key_change_email(key, to, after.locale, origin, &org.slug, &org.name);
            if let Ok(message) = message {
                let id = key_notices::prepare(
                    tx,
                    scope.business_unit.id,
                    candidate,
                    key,
                    &notice_audit(scope, request_id),
                    state.clock.now(),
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
            scope,
            candidate,
            AuditEvent::KeyNoticeUndelivered { key, reason },
            request_id,
            state.clock.now(),
        )
        .await?;
    }
    Ok(messages)
}

/// Sends the informational emails only after the key write commits. Old addresses are held
/// in memory for this send and never stored in the job queue or the audit log.
fn send_key_notices(
    state: &AppState,
    organization: ats_core::ids::OrganizationId,
    messages: Vec<(Uuid, OutboundEmail)>,
) {
    let Some(sender) = state.email.clone().filter(|_| !messages.is_empty()) else {
        return;
    };
    let clock = state.clock.clone();
    let pool = state.pool.clone();
    let lock_timeout = state.lock_timeout;
    state.background.spawn(async move {
        for (id, message) in messages {
            if key_notices::send(
                &pool,
                organization,
                clock.as_ref(),
                sender.as_ref(),
                id,
                message,
                lock_timeout,
            )
            .await
            .is_err()
            {
                tracing::warn!("key change notice outcome awaits audit recovery");
            }
        }
    });
}

/// Who writes the audit rows of a notice change, under which trace.
fn notice_audit(
    scope: &BusinessUnitScope,
    request_id: &Option<Extension<RequestId>>,
) -> NoticeAudit {
    NoticeAudit {
        actor: actor(&scope.ctx),
        trace_id: TraceId::parse(trace_id(request_id)),
    }
}

/// What the candidate's phone offers the privacy notice: the code channel's account decides
/// between the notice row and `channel_unavailable` (ADR 0010 section 7).
fn phone_channel(
    state: &AppState,
    organization: ats_core::ids::OrganizationId,
    has_phone: bool,
) -> ats_core::privacy::notice::PhoneChannel {
    use ats_core::privacy::notice::PhoneChannel;
    if !has_phone {
        PhoneChannel::None
    } else if state.extensions.code_channel.is_configured(organization) {
        PhoneChannel::Configured
    } else {
        PhoneChannel::Unavailable
    }
}

/// Gives the phone notice its first turn after the commit, when the candidate has an open row:
/// the claim, the last check and the one provider call run in a background task, and the sweep
/// is the retry. Nothing happens without a code channel account or a public origin.
fn send_phone_notice(
    state: &AppState,
    organization: ats_core::ids::OrganizationId,
    candidate: CandidateId,
) {
    let (true, Some(origin)) = (
        state.extensions.code_channel.is_configured(organization),
        state.auth.public_origin.clone(),
    ) else {
        return;
    };
    let lane = ats_core::identity::notice::NoticeLane {
        channel: std::sync::Arc::clone(&state.extensions.code_channel),
        clock: state.clock.clone(),
        origin,
    };
    let pool = state.pool.clone();
    state.background.spawn(async move {
        let step =
            ats_core::identity::notice::process_candidate(&pool, &lane, organization, candidate)
                .await;
        tracing::info!(
            event = "candidate.privacy_notice",
            step = ?step.as_ref().map_err(|_| "database_error"),
            organization_id = %organization,
            candidate_id = %candidate,
            "privacy notice by phone"
        );
    });
}

/// Dispatches an attempt for a router running without the durable workers (in-process tests).
/// The serving application enqueues the attempt in the candidate's transaction.
pub(crate) fn send_notice(
    state: &AppState,
    organization: ats_core::ids::OrganizationId,
    unit: ats_core::ids::BusinessUnitId,
    candidate: CandidateId,
    attempt: Option<uuid::Uuid>,
    request_id: &Option<Extension<RequestId>>,
) {
    if state.deliver_notice.is_some() {
        return;
    }
    let (Some(attempt), Some(dispatcher)) = (attempt, state.notice_dispatcher()) else {
        return;
    };
    let trace = TraceId::parse(trace_id(request_id));
    state.background.spawn(async move {
        let outcome = dispatcher
            .dispatch(organization, unit, candidate, Some(attempt), trace)
            .await;
        tracing::info!(
            event = "candidate.privacy_notice",
            outcome = ?outcome.as_ref().map_err(|_| "database_error"),
            organization_id = %organization,
            candidate_id = %candidate,
            "privacy notice email"
        );
    });
}

pub(crate) async fn enqueue_notice(
    state: &AppState,
    tx: &mut TenantTx,
    unit: ats_core::ids::BusinessUnitId,
    candidate: CandidateId,
    attempt: Option<uuid::Uuid>,
) -> Result<(), ApiError> {
    if let (Some(job), Some(attempt)) = (&state.deliver_notice, attempt) {
        ats_core::privacy::jobs::enqueue_notice(job, tx, unit, candidate, attempt).await?;
    }
    Ok(())
}

/// The consent summaries of `found` (candidates of the scope's unit) at `now`.
pub(crate) async fn consent_summaries(
    tx: &mut TenantTx,
    scope: &BusinessUnitScope,
    found: &[Candidate],
    now: jiff::Timestamp,
) -> Result<BTreeMap<CandidateId, BTreeMap<Purpose, ConsentState>>, ApiError> {
    let unit_country = CountryCode::parse(&scope.business_unit.country_code)
        .ok_or_else(|| ApiError::internal("a business unit holds an unknown country code"))?;
    Ok(consents::summaries(tx, scope.business_unit.id, unit_country, found, now).await?)
}

pub(crate) fn summary_of(
    summaries: &BTreeMap<CandidateId, BTreeMap<Purpose, ConsentState>>,
    candidate: CandidateId,
) -> ConsentSummary {
    ConsentSummary::from_states(|purpose| {
        summaries
            .get(&candidate)
            .and_then(|states| states.get(&purpose))
            .copied()
            .unwrap_or_else(|| ConsentState::of(None, jiff::Timestamp::UNIX_EPOCH, 1, false))
    })
}

/// The candidate's retention date after activity at `last_activity_at` (spec §6.4), under the
/// effective profile of the unit's country and the candidate's country of residence (§6.3).
fn retention_until(
    unit_country: &str,
    unit_days: Option<u32>,
    candidate: &ValidCandidate,
    last_activity_at: jiff::Timestamp,
) -> Result<jiff::Timestamp, ApiError> {
    let unit_country = CountryCode::parse(unit_country)
        .ok_or_else(|| ApiError::internal("a business unit holds an unknown country code"))?;
    let profile = candidates::effective_profile(unit_country, candidate.country);
    Ok(candidates::retention_until(
        last_activity_at,
        candidates::retention_days(&profile, unit_days),
    ))
}

/// A candidate as `scope`'s caller may see it.
pub(crate) fn body(
    scope: &BusinessUnitScope,
    state: &AppState,
    candidate: Candidate,
    consents: ConsentSummary,
    resumes: &HashMap<CandidateId, CandidateResumeSummary>,
) -> CandidateBody {
    let resume = resumes.get(&candidate.id).cloned();
    let masker = PersonMasker {
        masker: state.extensions.pii_masker.as_ref(),
        viewer: scope.ctx.viewer(),
        business_unit: scope.business_unit.id,
    };
    let mut masked_fields = Vec::new();
    let full_name = masker.optional_field(
        PiiField::FullName,
        "full_name",
        candidate.full_name.as_deref(),
        &mut masked_fields,
    );
    let email = masker.optional_field(
        PiiField::Email,
        "email",
        candidate.email.as_deref(),
        &mut masked_fields,
    );
    let phone = masker.optional_field(
        PiiField::Phone,
        "phone",
        candidate.phone.as_deref(),
        &mut masked_fields,
    );
    let tax_id = masker
        .optional_field(
            PiiField::PersonalTaxId,
            "tax_id",
            candidate.tax_id.as_ref().map(|tax_id| tax_id.kind.as_str()),
            &mut masked_fields,
        )
        .map(|kind| TaxIdOnFile {
            kind,
            on_file: true,
        });
    let linkedin_url = masker.optional_field(
        PiiField::ProfileUrl,
        "linkedin_url",
        candidate.linkedin_url.as_deref(),
        &mut masked_fields,
    );
    let postal_code = masker.optional_field(
        PiiField::PostalAddress,
        "postal_code",
        candidate.postal_code.as_deref(),
        &mut masked_fields,
    );
    let job_preferences = masker
        .field(
            PiiField::JobPreferences,
            "job_preferences",
            "",
            &mut masked_fields,
        )
        .filter(|_| candidate.anonymized_at.is_none())
        .map(|_| preferences_body(candidate.job_preferences));
    CandidateBody {
        job_preferences,
        id: candidate.id.as_uuid(),
        business_unit_id: candidate.business_unit_id.as_uuid(),
        full_name,
        email,
        phone,
        tax_id,
        linkedin_url,
        postal_code,
        country_code: candidate.country.map(|code| code.as_str().to_owned()),
        locale: candidate.locale.into(),
        phone_revision: candidate.phone_revision,
        phone_enrolled_at: candidate.phone_enrolled_at.map(|at| at.to_string()),
        created_at: candidate.created_at.to_string(),
        last_activity_at: candidate.last_activity_at.to_string(),
        retention_until: candidate.retention_until.to_string(),
        anonymized_at: candidate.anonymized_at.map(|at| at.to_string()),
        privacy_notice: candidate.privacy_notice.map(|notice| PrivacyNoticeBody {
            status: notice.status.as_str().to_owned(),
            outcome: notice.outcome.map(|outcome| outcome.as_str().to_owned()),
            due_at: notice.due_at.map(|at| at.to_string()),
            at: notice.at.map(|at| at.to_string()),
            overdue: notice.is_overdue(state.clock.now()),
        }),
        consents,
        masked_fields,
        resume,
    }
}

/// Create a candidate.
///
/// Needs `candidates.manage` in the unit. A candidate has a name and at least one of four keys:
/// `email`, `phone`, `tax_id` or `linkedin_url`. Each key is unique in the unit among candidates
/// who are not anonymized. `retention_until` comes from the effective privacy profile of the
/// unit's country and the candidate's `country_code`.
#[utoipa::path(
    post,
    path = "/v1/business-units/{business_unit_id}/candidates",
    tag = "candidates",
    operation_id = "createCandidate",
    params(("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID.")),
    request_body = CreateCandidate,
    responses(
        (status = 201, description = "The new candidate.", body = CandidateBody),
        (status = 401, description = "Unauthenticated: no session, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller may not read the unit or lacks `candidates.manage` in it; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such unit in the caller's organization, or it is archived and the caller lacks `business_units.manage`.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Candidate Key Held (`candidate-key-held`): another candidate of this unit who is not anonymized holds a key of the request. `conflicts` lists every colliding key the caller may see unmasked, with the holder's `candidate_id`; it is empty when the caller may see none. Nothing changed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed. Codes: `candidate.identity_required` (no email, phone, tax ID, or LinkedIn profile URL), `full_name.invalid_length`, `full_name.control_characters`, `email.invalid`, `phone.invalid_format`, `phone.country_required`, `phone_country_code.unknown`, `linkedin_url.invalid`, `postal_code.invalid`, `tax_id.unsupported_kind`, `tax_id.invalid_format`, `tax_id.invalid_checksum`, `tax_id.invalid_value`, `country_code.unknown`, `locale.unsupported`, `job_preferences.pay_invalid`, `job_preferences.contract_type_not_in_pack`; or a field is missing, unknown, or of the wrong type. `updateCandidate` also answers `job_preferences.contract_types_too_many`.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable: a lock timeout rolled back the write and provides Retry-After. Outcome Unknown (`outcome-unknown`): the commit could have succeeded. Check the current state before retrying.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn create_candidate(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    ApiJson(request): ApiJson<CreateCandidate>,
) -> Result<(StatusCode, Json<CandidateBody>), ApiError> {
    scope
        .ctx
        .require_in(scope.business_unit.id, UnitPermission::CandidatesManage)?;
    let now = state.clock.now();
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let write_error = |error| database_error(error, state.lock_timeout);
    // The unit's country as of this transaction, not the scope's earlier read. Holding the unit
    // row `FOR SHARE` orders this insert against a change of the unit's country: that change
    // either committed first, so this reads the new country, or waits for this insert, so its
    // recompute of the unit's candidates sees this one. No candidate row is locked yet, so the
    // candidate-first lock order (spec §4) still holds.
    let (unit_country, unit_days) =
        repo::business_units::retention_for_share(&mut tx, scope.business_unit.id)
            .await
            .map_err(write_error)?
            .ok_or(ApiError::NotFound)?;
    let valid = validate(
        &state,
        &scope,
        &unit_country,
        CandidateDraft {
            full_name: request.full_name,
            email: request.email,
            phone: request.phone,
            phone_country_code: request.phone_country_code,
            tax_id: request.tax_id.map(TaxIdInput::from),
            linkedin_url: request.linkedin_url,
            postal_code: request.postal_code,
            country_code: request.country_code,
            locale: request
                .locale
                .map(|locale| NoticeLocale::from(locale).as_str().to_owned()),
        },
    )?;
    let preferences = request
        .job_preferences
        .map(|requested| validate_preferences(requested, &valid, &unit_country, &[]))
        .transpose()?;
    let retention_until = retention_until(&unit_country, unit_days, &valid, now)?;
    // The number lock is the last lock of the transaction (ADR 0010 section 5).
    repo::number_locks::lock(
        &mut tx,
        &state.digest_keys,
        valid.phone.iter().map(String::as_str),
    )
    .await
    .map_err(write_error)?;
    let holders =
        repo::candidates::conflicts(&mut tx, scope.business_unit.id, None, (&valid).into()).await?;
    if !holders.is_empty() {
        drop(tx);
        return Err(ApiError::CandidateKeyHeld {
            conflicts: visible_conflicts(&state, &scope, holders),
        });
    }
    let candidate = match repo::candidates::create(
        &mut tx,
        &state.digest_keys,
        scope.business_unit.id,
        CandidateId::new(),
        &valid,
        created_by(&scope.ctx),
        now,
        retention_until,
    )
    .await
    {
        Ok(candidate) => candidate,
        Err(WriteError::KeyHeld(_)) => {
            drop(tx);
            return Err(backstop_conflict(&scope, &state, None, &valid).await);
        }
        Err(WriteError::Database(error)) => return Err(write_error(error)),
    };
    if let Some(preferences) = &preferences {
        repo::candidates::set_job_preferences(
            &mut tx,
            scope.business_unit.id,
            candidate.id,
            preferences,
        )
        .await
        .map_err(write_error)?;
    }
    audit(
        &mut tx,
        &scope,
        candidate.id,
        AuditEvent::CandidateCreated,
        &request_id,
        now,
    )
    .await?;
    audit_contact_keys(
        &mut tx,
        &scope,
        candidate.id,
        None,
        &valid,
        &request_id,
        now,
    )
    .await?;
    // The privacy notice is owed to the candidate because their data was not collected from them
    // (GDPR art. 14): an attempt for the email, or the undelivered outcome, in this transaction.
    // The email is sent after the commit.
    let attempt = notice::on_created(
        &mut tx,
        &state.digest_keys,
        scope.business_unit.id,
        candidate.id,
        valid.email.as_deref(),
        phone_channel(&state, scope.ctx.organization_id, valid.phone.is_some()),
        state.auth.public_origin.as_deref(),
        &notice_audit(&scope, &request_id),
        now,
    )
    .await?;
    enqueue_notice(
        &state,
        &mut tx,
        scope.business_unit.id,
        candidate.id,
        attempt,
    )
    .await?;
    // The record as the transaction leaves it, with its notice.
    let candidate = repo::candidates::get(&mut tx, scope.business_unit.id, candidate.id)
        .await?
        .ok_or(ApiError::NotFound)?;
    let summaries =
        consent_summaries(&mut tx, &scope, std::slice::from_ref(&candidate), now).await?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    tracing::info!(
        candidate_id = %candidate.id,
        business_unit_id = %scope.business_unit.id,
        "candidate created"
    );
    send_notice(
        &state,
        scope.ctx.organization_id,
        scope.business_unit.id,
        candidate.id,
        attempt,
        &request_id,
    );
    send_phone_notice(&state, scope.ctx.organization_id, candidate.id);
    let consents = summary_of(&summaries, candidate.id);
    let body = body(&scope, &state, candidate, consents, &HashMap::new());
    Ok((StatusCode::CREATED, Json(body)))
}

/// List a business unit's candidates.
///
/// Needs `candidates.read` in the unit. Newest first, `limit` per page (default 50, at most
/// 100); pass `next_cursor` back as `cursor` for the next page. Anonymized candidates are left
/// out unless `include_anonymized=true`.
#[utoipa::path(
    get,
    path = "/v1/business-units/{business_unit_id}/candidates",
    tag = "candidates",
    operation_id = "listCandidates",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ListCandidatesQuery,
    ),
    responses(
        (status = 200, description = "A page of the unit's candidates.", body = CandidateList),
        (status = 400, description = "Malformed Request: a query parameter has the wrong type, `limit` is outside 1 to 100, or `cursor` is not one this API returned.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated: no session, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller may not read the unit or lacks `candidates.read` in it.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such unit in the caller's organization, or it is archived and the caller lacks `business_units.manage`.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_candidates(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Query(query): Query<ListCandidatesQuery>,
) -> Result<Json<CandidateList>, ApiError> {
    scope
        .ctx
        .require_in(scope.business_unit.id, UnitPermission::CandidatesRead)?;
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(ApiError::MalformedRequest);
    }
    let after = query
        .cursor
        .as_deref()
        .map(|text| ListCursor::decode(text).ok_or(ApiError::MalformedRequest))
        .transpose()?;
    let mut tx = scope.ctx.tenant_tx().await?;
    // One more than the page, to know whether another page follows.
    let mut found = repo::candidates::list(
        &mut tx,
        scope.business_unit.id,
        query.include_anonymized.unwrap_or(false),
        after,
        limit + 1,
    )
    .await?;
    let more = found.len() > limit as usize;
    found.truncate(limit as usize);
    let summaries = consent_summaries(&mut tx, &scope, &found, state.clock.now()).await?;
    let resumes = candidate_summaries(&mut tx, &state, scope.business_unit.id, &found).await?;
    tx.commit().await?;
    let next_cursor = found
        .last()
        .filter(|_| more)
        .map(|last| last.cursor().encode());
    Ok(Json(CandidateList {
        items: found
            .into_iter()
            .map(|candidate| {
                let consents = summary_of(&summaries, candidate.id);
                body(&scope, &state, candidate, consents, &resumes)
            })
            .collect(),
        next_cursor,
    }))
}

/// A candidate.
///
/// Needs `candidates.read` in the unit.
#[utoipa::path(
    get,
    path = "/v1/business-units/{business_unit_id}/candidates/{candidate_id}",
    tag = "candidates",
    operation_id = "getCandidate",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("candidate_id" = String, Path, format = "uuid", description = "The candidate's ID."),
    ),
    responses(
        (status = 200, description = "The candidate.", body = CandidateBody),
        (status = 401, description = "Unauthenticated: no session, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller may not read the unit or lacks `candidates.read` in it.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), or no such candidate in the unit.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_candidate(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw_id)): Path<(String, String)>,
) -> Result<Json<CandidateBody>, ApiError> {
    let id = candidate_id(&raw_id)?;
    let mut tx = scope.ctx.tenant_tx().await?;
    let candidate = read(&mut tx, &state, &scope, id).await?;
    tx.commit().await?;
    Ok(Json(candidate))
}

/// What `getCandidate` answers, read in `tx`, with its permission check.
pub(crate) async fn read(
    tx: &mut TenantTx,
    state: &AppState,
    scope: &BusinessUnitScope,
    id: CandidateId,
) -> Result<CandidateBody, ApiError> {
    let candidate = repo::candidates::get(tx, scope.business_unit.id, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    scope
        .ctx
        .require_in(scope.business_unit.id, UnitPermission::CandidatesRead)?;
    let summaries = consent_summaries(
        tx,
        scope,
        std::slice::from_ref(&candidate),
        state.clock.now(),
    )
    .await?;
    let resumes = candidate_summaries(
        tx,
        state,
        scope.business_unit.id,
        std::slice::from_ref(&candidate),
    )
    .await?;
    let consents = summary_of(&summaries, candidate.id);
    Ok(body(scope, state, candidate, consents, &resumes))
}

/// How and when staff gave an outstanding privacy notice outside Veytor.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RecordPrivacyNotice {
    #[schema(example = "letter")]
    received_via: String,
    #[schema(format = "date")]
    given_on: String,
}

/// Record an outstanding privacy notice. Requires `candidates.manage` in the unit.
#[utoipa::path(
    post,
    path = "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/privacy-notice",
    tag = "candidates",
    operation_id = "recordCandidatePrivacyNotice",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("candidate_id" = String, Path, format = "uuid", description = "The candidate's ID."),
    ),
    request_body = RecordPrivacyNotice,
    responses(
        (status = 200, description = "The candidate with the recorded notice.", body = CandidateBody),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "The caller lacks candidates.manage or failed the origin check.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "No such candidate in the business unit.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "The candidate already received the notice or is not owed one.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "The candidate was anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Invalid date or delivery method.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable: a lock timeout rolled back the write and provides Retry-After. Outcome Unknown (`outcome-unknown`): the commit could have succeeded. Check the current state before retrying.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn record_privacy_notice(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_id)): Path<(String, String)>,
    ApiJson(request): ApiJson<RecordPrivacyNotice>,
) -> Result<Json<CandidateBody>, ApiError> {
    let id = candidate_id(&raw_id)?;
    let unit = scope.business_unit.id;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let write_error = |error| database_error(error, state.lock_timeout);
    if let Err(denied) = scope.ctx.require_in(unit, UnitPermission::CandidatesManage) {
        // Keep the unit-scoped 404 for a missing candidate. This read takes no row lock.
        repo::candidates::get(&mut tx, unit, id)
            .await
            .map_err(write_error)?
            .ok_or(ApiError::NotFound)?;
        return Err(denied.into());
    }
    let mut candidate = repo::candidates::get_for_update(&mut tx, unit, id)
        .await
        .map_err(write_error)?
        .ok_or(ApiError::NotFound)?;
    if candidate.is_anonymized() {
        return Err(ApiError::CandidateAnonymized);
    }
    let via = ReceivedVia::parse(&request.received_via).ok_or_else(|| {
        ApiError::Validation(vec![FieldError::with_code(
            "/received_via",
            "received_via.invalid",
            "Select how the notice was given.",
        )])
    })?;
    let now = state.clock.now();
    let utc = jiff::tz::TimeZone::UTC;
    let date = request.given_on.parse::<jiff::civil::Date>().ok();
    let given_on = date
        .filter(|date| candidate.created_at.to_zoned(utc.clone()).date() <= *date)
        .filter(|date| *date <= now.to_zoned(utc.clone()).date())
        .and_then(|date| date.at(0, 0, 0, 0).to_zoned(utc).ok())
        .map(|date| date.timestamp())
        .ok_or_else(|| {
            ApiError::Validation(vec![FieldError::with_code(
                "/given_on",
                "given_on.out_of_range",
                "Use a date from candidate creation through today.",
            )])
        })?;
    let recorded = notice::record(
        &mut tx,
        unit,
        id,
        via,
        given_on,
        &notice_audit(&scope, &request_id),
        now,
    )
    .await
    .map_err(|error| match error {
        notice::RecordError::AlreadyGiven => ApiError::Conflict {
            detail: "The privacy notice was already given.",
        },
        notice::RecordError::NotOwed => ApiError::Conflict {
            detail: "The candidate is not owed a privacy notice.",
        },
        notice::RecordError::Database(error) => write_error(error),
    })?;
    candidate.privacy_notice = Some(PublicNotice {
        status: NoticeStatus::Recorded,
        outcome: recorded.outcome,
        at: recorded.at,
        due_at: recorded.due_at,
    });
    let summaries =
        consent_summaries(&mut tx, &scope, std::slice::from_ref(&candidate), now).await?;
    let resumes = candidate_summaries(
        &mut tx,
        &state,
        scope.business_unit.id,
        std::slice::from_ref(&candidate),
    )
    .await?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    Ok(Json(body(
        &scope,
        &state,
        candidate,
        summary_of(&summaries, id),
        &resumes,
    )))
}

/// Update a candidate.
///
/// Needs `candidates.manage` in the unit. Any field of `createCandidate` may change; missing
/// fields keep their values. A change sets `last_activity_at` and recomputes `retention_until`;
/// a request that changes nothing changes neither. An anonymized candidate never changes
/// (`410`).
#[utoipa::path(
    patch,
    path = "/v1/business-units/{business_unit_id}/candidates/{candidate_id}",
    tag = "candidates",
    operation_id = "updateCandidate",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("candidate_id" = String, Path, format = "uuid", description = "The candidate's ID."),
    ),
    request_body = UpdateCandidate,
    responses(
        (status = 200, description = "The candidate after the change.", body = CandidateBody),
        (status = 401, description = "Unauthenticated: no session, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller may not read the unit or lacks `candidates.manage` in it, or sends `expected_job_preferences` while `job_preferences` is masked for them; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), or no such candidate in the unit.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Candidate Key Held (`candidate-key-held`): see `createCandidate`. Job Preferences Changed (`job-preferences-changed`): the stored preferences are not the `expected_job_preferences` of the request; read the candidate again. Nothing changed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "Candidate Anonymized: the candidate's personal data was erased.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed, with the codes of `createCandidate`.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable: a lock timeout rolled back the write and provides Retry-After. Outcome Unknown (`outcome-unknown`): the commit could have succeeded. Check the current state before retrying.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn update_candidate(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_id)): Path<(String, String)>,
    ApiJson(request): ApiJson<UpdateCandidate>,
) -> Result<Json<CandidateBody>, ApiError> {
    let id = candidate_id(&raw_id)?;
    let unit = scope.business_unit.id;
    // Only a candidate with a resume needs the resume queue. Its first use registers it through
    // the pool, so this is read before the transaction that writes holds a connection.
    let resumes = if request.email.is_some() || request.phone.is_some() {
        let mut read = scope.ctx.guarded_tx(state.lock_timeout).await?;
        let held = has_resume_data(&mut read, unit, id).await?;
        drop(read);
        if held {
            Some(state.resume_queue().await?)
        } else {
            None
        }
    } else {
        None
    };
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let write_error = |error| database_error(error, state.lock_timeout);
    // The candidate's row is locked first (spec §4, lock order).
    let current = repo::candidates::get_for_update(&mut tx, unit, id)
        .await
        .map_err(write_error)?
        .ok_or(ApiError::NotFound)?;
    scope
        .ctx
        .require_in(unit, UnitPermission::CandidatesManage)?;
    let Some(stored) = current.fields() else {
        return Err(ApiError::CandidateAnonymized);
    };
    if let Some(expected) = request.expected_job_preferences {
        require_preferences(&scope, &state, expected, &current.job_preferences)?;
    }
    // The unit's country and retention setting as of now, read without a lock: a change of either that
    // locked this candidate first has committed by the time `get_for_update` returns, so this
    // reads the new country; one that comes later waits for this row and recomputes it after
    // this commit. Locking the unit here would deadlock with that change, which holds the unit
    // row and then waits for candidate rows.
    let controller = repo::business_units::get(&mut tx, unit)
        .await?
        .ok_or(ApiError::NotFound)?;
    // A code on file is kept as stored, so a change elsewhere never fails on it. It ends with a
    // change of country: the same code may name another place there.
    let postal_code_sent = request.postal_code.is_some();
    let mut valid = validate(
        &state,
        &scope,
        &controller.country_code,
        CandidateDraft {
            full_name: request.full_name.unwrap_or(stored.full_name.clone()),
            email: request.email.unwrap_or(stored.email.clone()),
            phone: request.phone.unwrap_or(stored.phone.clone()),
            phone_country_code: request.phone_country_code,
            // A missing member keeps the tax ID on file as it is: only its digest is stored.
            tax_id: match request.tax_id {
                None => stored.tax_id.clone().map(TaxIdInput::Stored),
                Some(tax_id) => tax_id.map(TaxIdInput::from),
            },
            linkedin_url: request.linkedin_url.unwrap_or(stored.linkedin_url.clone()),
            postal_code: request.postal_code.flatten(),
            country_code: request
                .country_code
                .unwrap_or(stored.country.map(|code| code.as_str().to_owned())),
            locale: Some(
                request
                    .locale
                    .map(NoticeLocale::from)
                    .unwrap_or(stored.locale)
                    .as_str()
                    .to_owned(),
            ),
        },
    )?;
    let in_unit = |country: Option<CountryCode>| {
        country.or_else(|| CountryCode::parse(&controller.country_code))
    };
    if !postal_code_sent && in_unit(valid.country) == in_unit(stored.country) {
        valid.postal_code.clone_from(&stored.postal_code);
    }
    // Only preferences that differ from the stored ones are written.
    let preferences = request
        .job_preferences
        .map(|requested| {
            validate_preferences(
                requested,
                &valid,
                &controller.country_code,
                &current.job_preferences.contract_types,
            )
        })
        .transpose()?
        .filter(|requested| *requested != current.job_preferences);
    let now = state.clock.now();
    if valid == stored && preferences.is_none() {
        let summaries =
            consent_summaries(&mut tx, &scope, std::slice::from_ref(&current), now).await?;
        let resumes =
            candidate_summaries(&mut tx, &state, unit, std::slice::from_ref(&current)).await?;
        tx.commit().await?;
        state.live.notify_poll();
        let consents = summary_of(&summaries, current.id);
        return Ok(Json(body(&scope, &state, current, consents, &resumes)));
    }
    let retention_until = retention_until(
        &controller.country_code,
        controller.retention_days,
        &valid,
        now,
    )?;
    // The candidate is locked; the number locks of the old and the new phone come last, in
    // ascending key order (ADR 0010 section 5).
    repo::number_locks::lock(
        &mut tx,
        &state.digest_keys,
        stored
            .phone
            .iter()
            .chain(valid.phone.iter())
            .map(String::as_str),
    )
    .await
    .map_err(write_error)?;
    let holders = repo::candidates::conflicts(&mut tx, unit, Some(id), (&valid).into()).await?;
    if !holders.is_empty() {
        drop(tx);
        return Err(ApiError::CandidateKeyHeld {
            conflicts: visible_conflicts(&state, &scope, holders),
        });
    }
    let (candidate, _) = match repo::candidates::update(
        &mut tx,
        &state.digest_keys,
        unit,
        id,
        &valid,
        now,
        retention_until,
    )
    .await
    {
        Ok(updated) => updated.ok_or(ApiError::NotFound)?,
        Err(WriteError::KeyHeld(_)) => {
            drop(tx);
            return Err(backstop_conflict(&scope, &state, Some(id), &valid).await);
        }
        Err(WriteError::Database(error)) => return Err(write_error(error)),
    };
    if let Some(preferences) = &preferences {
        repo::candidates::set_job_preferences(&mut tx, unit, id, preferences)
            .await
            .map_err(write_error)?;
    }
    // A change of the name or a contact reaches every open board of the candidate's
    // jobs as one IDs-only event (spec §7.10): the phone decides which resumes count for
    // the card. The candidate row is locked.
    if stored.full_name != valid.full_name
        || stored.email != valid.email
        || stored.phone != valid.phone
    {
        ats_core::pipeline::events::record_candidates_changed(&mut tx, unit, id)
            .await
            .map_err(write_error)?;
    }
    let mut fields = changed_fields(&stored, &valid);
    if preferences.is_some() {
        fields.push(CandidateField::JobPreferences);
    }
    audit(
        &mut tx,
        &scope,
        id,
        AuditEvent::CandidateUpdated { fields },
        &request_id,
        now,
    )
    .await?;
    audit_contact_keys(&mut tx, &scope, id, Some(&stored), &valid, &request_id, now).await?;
    let key_notices =
        prepare_key_notices(&mut tx, &state, &scope, id, &stored, &valid, &request_id).await?;
    // A change of the email may end the attempt the notice is on, or reopen a notice that went to
    // the old address, in this transaction; the email is sent after the commit.
    let contact_changed = stored.email != valid.email || stored.phone != valid.phone;
    let attempt = if !contact_changed {
        None
    } else {
        let channel = phone_channel(&state, scope.ctx.organization_id, valid.phone.is_some());
        let email_attempt = notice::after_change(
            &mut tx,
            &state.digest_keys,
            unit,
            id,
            stored.email.as_deref(),
            valid.email.as_deref(),
            channel,
            state.auth.public_origin.as_deref(),
            &notice_audit(&scope, &request_id),
            now,
        )
        .await?;
        // A correction of the phone ends the number's open notice row and, when the notice is
        // still owed by phone (or was sent to the number that changed), gives it to the new keys.
        let phone_attempt = if stored.phone == valid.phone {
            None
        } else {
            notice::after_phone_change(
                &mut tx,
                &state.digest_keys,
                unit,
                id,
                stored.phone.as_deref(),
                valid.phone.as_deref(),
                valid.email.as_deref(),
                channel,
                state.auth.public_origin.as_deref(),
                &notice_audit(&scope, &request_id),
                now,
            )
            .await?
        };
        email_attempt.or(phone_attempt)
    };
    enqueue_notice(&state, &mut tx, unit, id, attempt).await?;
    // Which resumes an AI call may read follows the keys (resume matching spec §7.11).
    if contact_changed {
        record_addresses(&mut tx, &state.digest_keys, unit, id)
            .await
            .map_err(write_error)?;
    }
    if contact_changed
        && has_resume_data(&mut tx, unit, id)
            .await
            .map_err(write_error)?
    {
        // A resume stored since the read above: nothing is written, and a retry finds it.
        let queue = resumes.ok_or_else(|| {
            ApiError::service_unavailable("a resume was stored while the contact keys changed")
        })?;
        Hooks {
            keys: &state.digest_keys,
            queue,
        }
        .key_changed(&mut tx, unit, id, now)
        .await
        .map_err(write_error)?;
    }
    // The row as `update` returned it does not hold preferences written after it.
    let candidate = if contact_changed || preferences.is_some() {
        repo::candidates::get(&mut tx, unit, id)
            .await?
            .ok_or(ApiError::NotFound)?
    } else {
        candidate
    };
    let summaries =
        consent_summaries(&mut tx, &scope, std::slice::from_ref(&candidate), now).await?;
    let resumes =
        candidate_summaries(&mut tx, &state, unit, std::slice::from_ref(&candidate)).await?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    send_notice(
        &state,
        scope.ctx.organization_id,
        scope.business_unit.id,
        id,
        attempt,
        &request_id,
    );
    send_phone_notice(&state, scope.ctx.organization_id, id);
    send_key_notices(&state, scope.ctx.organization_id, key_notices);
    tracing::info!(candidate_id = %id, business_unit_id = %unit, "candidate updated");
    let consents = summary_of(&summaries, candidate.id);
    Ok(Json(body(&scope, &state, candidate, consents, &resumes)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_and_country_tell_a_missing_member_from_null() {
        let missing: UpdateCandidate = serde_json::from_str("{}").unwrap();
        assert_eq!((missing.phone, missing.country_code), (None, None));
        let null: UpdateCandidate =
            serde_json::from_str(r#"{"phone":null,"country_code":null}"#).unwrap();
        assert_eq!((null.phone, null.country_code), (Some(None), Some(None)));
        assert!(serde_json::from_str::<UpdateCandidate>(r#"{"business_unit_id":"x"}"#).is_err());
        assert!(serde_json::from_str::<UpdateCandidate>(r#"{"locale":"fr-FR"}"#).is_err());
    }

    #[test]
    fn requests_and_bodies_never_show_personal_data_in_debug_output() {
        let create: CreateCandidate = serde_json::from_str(
            r#"{"full_name":"Ana Souza","email":"ana@example.com","phone":"+5511987654321"}"#,
        )
        .unwrap();
        let update: UpdateCandidate = serde_json::from_str(
            r#"{"full_name":"Ana Souza","email":"ana@example.com","phone":"+5511987654321"}"#,
        )
        .unwrap();
        let body = CandidateBody {
            resume: None,
            job_preferences: None,
            id: Uuid::nil(),
            business_unit_id: Uuid::nil(),
            full_name: Some("Ana Souza".to_owned()),
            email: Some("ana@example.com".to_owned()),
            phone: Some("+5511987654321".to_owned()),
            tax_id: Some(TaxIdOnFile {
                kind: "cpf".to_owned(),
                on_file: true,
            }),
            linkedin_url: Some("https://www.linkedin.com/in/ana-souza".to_owned()),
            postal_code: Some("94103".to_owned()),
            country_code: None,
            locale: CandidateLocale::EnUs,
            phone_revision: 0,
            phone_enrolled_at: None,
            created_at: String::new(),
            last_activity_at: String::new(),
            retention_until: String::new(),
            anonymized_at: None,
            privacy_notice: None,
            consents: ConsentSummary::from_states(|_| {
                ConsentState::of(None, jiff::Timestamp::UNIX_EPOCH, 1, false)
            }),
            masked_fields: Vec::new(),
        };
        for shown in [
            format!("{create:?}"),
            format!("{update:?}"),
            format!("{body:?}"),
        ] {
            for secret in ["Ana", "Souza", "ana@example.com", "5511987654321"] {
                assert!(!shown.contains(secret), "{shown}");
            }
        }
    }

    #[test]
    fn the_api_names_both_locales_as_the_notices_do() {
        for locale in NoticeLocale::ALL {
            let name = serde_json::to_value(CandidateLocale::from(locale)).unwrap();
            assert_eq!(name, locale.as_str());
            assert_eq!(NoticeLocale::from(CandidateLocale::from(locale)), locale);
        }
    }
}
