//! The offer transitions (spec §7.2, §7.3).

use std::collections::{BTreeMap, BTreeSet};

use jiff::civil::Date;
use jiff::tz::TimeZone;
use sqlx::types::Json;
use subtle::ConstantTimeEq as _;

use crate::auth::permissions::{Permissions, UnitPermission};
use crate::auth::{OrgRole, UserStatus};
use crate::country_packs::{CountryPackRegistry, Currency};
use crate::ids::{ApplicationId, CandidateId, JobId, JobOfferId, UserId};
use crate::jobs::drafts::JobIssue;
use crate::jobs::{JobStatus, OpeningStatus, SalaryPeriod};
use crate::pipeline::applications::record_activity;
use crate::privacy::audit::{AuditEvent, NewAuditEntry, Subject};
use crate::repo;
use crate::repo::candidates::{Candidate, CreatedBy};
use crate::repo::jobs::Job;
use crate::repo::micros;
use crate::tenancy::TenantTx;

use super::letter::{self, Terms};
use super::repository::{self, Dispatched, Row, Submission};
use super::{
    Context, MAX_APPROVERS, MAX_COMMENT_CHARS, MAX_LETTER_CHARS, MAX_TERMS_CHARS, OfferError,
    OfferInput, OfferStatus, Submitter, contact_binding,
};

/// The largest amount of an offer, in minor units.
const MAX_AMOUNT: i64 = 100_000_000_000;
const DEFAULT_EXPIRES_IN_DAYS: i16 = 7;

/// What an approver sends with a decision.
pub struct Decision {
    pub revision: i32,
    /// The tag of the recipient the approver read; an approval needs it.
    pub recipient_tag: Option<String>,
    pub comment: Option<String>,
}

fn issue(pointer: &str, code: &'static str, message: &'static str) -> JobIssue {
    JobIssue {
        pointer: pointer.to_owned(),
        code,
        message,
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Lock {
    Share,
    Update,
}

/// Locks the candidate, which must not be anonymized.
async fn lock_candidate(
    tx: &mut TenantTx,
    ctx: &Context<'_>,
    id: CandidateId,
    lock: Lock,
) -> Result<Candidate, OfferError> {
    let candidate = match lock {
        Lock::Share => repo::candidates::get_for_share(tx, ctx.unit, id).await?,
        Lock::Update => repo::candidates::get_for_update(tx, ctx.unit, id).await?,
    }
    .ok_or(OfferError::NotFound)?;
    if candidate.is_anonymized() {
        return Err(OfferError::Anonymized);
    }
    Ok(candidate)
}

/// The offer's row without a lock, only to learn the immutable candidate and application.
async fn locate(tx: &mut TenantTx, ctx: &Context<'_>, id: JobOfferId) -> Result<Row, OfferError> {
    repository::get(tx, ctx.unit, id, false)
        .await?
        .ok_or(OfferError::NotFound)
}

async fn lock_offer(
    tx: &mut TenantTx,
    ctx: &Context<'_>,
    id: JobOfferId,
) -> Result<Row, OfferError> {
    repository::get(tx, ctx.unit, id, true)
        .await?
        .ok_or(OfferError::NotFound)
}

/// Candidate, then offer: the locks of a decision, an edit, and a withdrawal.
async fn lock_both(
    tx: &mut TenantTx,
    ctx: &Context<'_>,
    id: JobOfferId,
    lock: Lock,
) -> Result<(Candidate, Row), OfferError> {
    let located = locate(tx, ctx, id).await?;
    let candidate =
        lock_candidate(tx, ctx, CandidateId::from_uuid(located.candidate_id), lock).await?;
    let row = lock_offer(tx, ctx, id).await?;
    Ok((candidate, row))
}

/// Refuses an application in a `rejected`-category stage, read under its row lock (§7.15).
async fn require_not_rejected(
    tx: &mut TenantTx,
    ctx: &Context<'_>,
    application: ApplicationId,
) -> Result<(), OfferError> {
    if repository::application_stage_category(tx, ctx.unit, application).await? == "rejected" {
        return Err(OfferError::Rejected);
    }
    Ok(())
}

/// Locks the job `FOR SHARE`, which every job and opening transition waits for, and requires the
/// job and the opening `open`.
async fn require_open_opening(
    tx: &mut TenantTx,
    ctx: &Context<'_>,
    row: &Row,
) -> Result<Job, OfferError> {
    let job_id = JobId::from_uuid(row.job_id);
    let job = repo::jobs::get_for_share(tx, ctx.unit, job_id)
        .await?
        .ok_or(OfferError::NotFound)?;
    if job.status != JobStatus::Open {
        return Err(OfferError::JobState(job.status));
    }
    let openings = repo::jobs::openings(tx, ctx.unit, &[job_id]).await?;
    let opening = openings
        .iter()
        .find(|opening| opening.id.as_uuid() == row.job_opening_id)
        .ok_or_else(|| {
            OfferError::Invalid(vec![issue(
                "/job_opening_id",
                "offer.opening_unknown",
                "Choose an opening of the application's job.",
            )])
        })?;
    if opening.status != OpeningStatus::Open {
        return Err(OfferError::OpeningState(opening.status));
    }
    Ok(job)
}

/// The organization role of a user who holds `offers.approve` in the unit now, else `None`.
async fn eligible_approver(
    tx: &mut TenantTx,
    ctx: &Context<'_>,
    user: UserId,
) -> Result<Option<OrgRole>, OfferError> {
    let Some(found) = repo::users::get(tx, user).await? else {
        return Ok(None);
    };
    if found.status != UserStatus::Active {
        return Ok(None);
    }
    let memberships = repo::memberships::for_user(tx, user).await?;
    Ok(Permissions::for_user(found.org_role, &memberships)
        .require_in(ctx.unit, UnitPermission::OffersApprove)
        .is_ok()
        .then_some(found.org_role))
}

async fn record(
    tx: &mut TenantTx,
    ctx: &Context<'_>,
    candidate: CandidateId,
    event: AuditEvent,
) -> Result<(), OfferError> {
    let actor = match ctx.actor {
        CreatedBy::User(id) => crate::privacy::audit::Actor::User(id),
        CreatedBy::ApiKey(id) => crate::privacy::audit::Actor::ApiKey(id),
        CreatedBy::Candidate(id) => crate::privacy::audit::Actor::Candidate(id),
    };
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(ctx.unit),
            actor,
            subject: Subject::Candidate(candidate),
            event,
            trace_id: ctx.trace_id.clone(),
            occurred_at: ctx.now,
        },
    )
    .await?;
    Ok(())
}

async fn activity(
    tx: &mut TenantTx,
    ctx: &Context<'_>,
    candidate: &Candidate,
) -> Result<(), OfferError> {
    record_activity(tx, ctx.unit, candidate, ctx.now)
        .await
        .map_err(|error| match error {
            crate::pipeline::applications::ApplicationError::Database(error) => error.into(),
            _ => OfferError::NotFound,
        })
}

/// The optional terms the offer sets, which the letter must show.
fn set_terms(row: &Row) -> Vec<&'static str> {
    [
        ("sign_on_bonus", row.sign_on_bonus_cents.is_some()),
        (
            "variable_pay_target",
            row.variable_pay_target_cents.is_some(),
        ),
        (
            "additional_terms",
            row.additional_terms
                .as_deref()
                .is_some_and(|t| !t.is_empty()),
        ),
    ]
    .into_iter()
    .filter_map(|(name, set)| set.then_some(name))
    .collect()
}

fn default_letter(job: &Job, row: &Row) -> String {
    letter::default_letter(
        job.content.location.country,
        job.content.language,
        &set_terms(row),
    )
}

/// Applies `input` to `row` and checks every field it sets (§7.2, **Validation on every write**).
/// Returns the names of the fields that changed.
async fn apply(
    tx: &mut TenantTx,
    ctx: &Context<'_>,
    job: &Job,
    row: &mut Row,
    input: OfferInput,
) -> Result<Vec<&'static str>, OfferError> {
    let mut issues = Vec::new();
    let mut changed = Vec::new();
    macro_rules! set {
        ($field:ident, $value:expr, $name:literal) => {
            if let Some(value) = $value {
                if row.$field != value {
                    row.$field = value;
                    changed.push($name);
                }
            }
        };
    }
    for (value, pointer) in [
        (input.base_salary_cents, "/base_salary_cents"),
        (input.sign_on_bonus_cents, "/sign_on_bonus_cents"),
        (
            input.variable_pay_target_cents,
            "/variable_pay_target_cents",
        ),
    ] {
        if value
            .flatten()
            .is_some_and(|amount| !(1..=MAX_AMOUNT).contains(&amount))
        {
            issues.push(issue(
                pointer,
                "offer.amount_out_of_range",
                "Enter an amount from 1 to 100000000000 minor units.",
            ));
        }
    }
    if let Some(contract) = &input.contract_type
        && !CountryPackRegistry::contract_types(job.content.location.country)
            .iter()
            .any(|known| known.id == contract)
    {
        issues.push(issue(
            "/contract_type",
            "offer.contract_type_unknown",
            "Choose a contract type of the job's country.",
        ));
    }
    if let Some(currency) = &input.currency
        && Currency::parse(currency).is_none()
    {
        issues.push(issue(
            "/currency",
            "offer.currency_unknown",
            "Choose an ISO 4217 currency.",
        ));
    }
    if let Some(period) = &input.salary_period
        && SalaryPeriod::parse(period).is_none()
    {
        issues.push(issue(
            "/salary_period",
            "offer.salary_period_unknown",
            "Choose year, month, week, day, or hour.",
        ));
    }
    if let Some(days) = input.expires_in_days {
        match i16::try_from(days) {
            Ok(days) if (1..=30).contains(&days) => {
                set!(expires_in_days, Some(days), "expires_in_days");
            }
            _ => issues.push(issue(
                "/expires_in_days",
                "offer.expires_in_days_out_of_range",
                "Choose 1 to 30 days.",
            )),
        }
    }
    if let Some(terms) = &input.additional_terms
        && terms.chars().count() > MAX_TERMS_CHARS
    {
        issues.push(issue(
            "/additional_terms",
            "offer.additional_terms_too_long",
            "Use at most 5,000 characters.",
        ));
    }
    if let Some(body) = &input.letter_body {
        if body.chars().count() > MAX_LETTER_CHARS {
            issues.push(issue(
                "/letter_body",
                "offer.letter_too_long",
                "Use at most 20,000 characters.",
            ));
        } else if !letter::placeholders_are_known(body) {
            issues.push(issue(
                "/letter_body",
                "offer.unknown_placeholder",
                "The letter holds an unknown placeholder or a single brace.",
            ));
        }
    }
    for text in [&input.additional_terms, &input.letter_body]
        .into_iter()
        .flatten()
    {
        if text.contains('\0') {
            issues.push(issue(
                "",
                "offer.control_characters",
                "The text holds a control character.",
            ));
        }
    }
    if let Some(approvers) = &input.approver_user_ids {
        let distinct: BTreeSet<_> = approvers.iter().collect();
        if approvers.len() > MAX_APPROVERS || distinct.len() != approvers.len() {
            issues.push(issue(
                "/approver_user_ids",
                "offer.approvers_invalid",
                "Name 1 to 3 different approvers.",
            ));
        } else {
            for approver in approvers {
                if eligible_approver(tx, ctx, *approver).await?.is_none() {
                    issues.push(issue(
                        "/approver_user_ids",
                        "offer.approver_not_eligible",
                        "Every approver needs offers.approve in this business unit.",
                    ));
                    break;
                }
            }
        }
    }
    if !issues.is_empty() {
        return Err(OfferError::Invalid(issues));
    }

    let untouched_default =
        input.letter_body.is_none() && row.letter_body == Some(default_letter(job, row));
    set!(
        job_opening_id,
        input.job_opening_id.map(|id| id.as_uuid()),
        "job_opening_id"
    );
    set!(contract_type, input.contract_type, "contract_type");
    set!(
        start_date,
        input
            .start_date
            .map(|date| date.map(|date| date.to_string())),
        "start_date"
    );
    set!(currency, input.currency.map(Some), "currency");
    set!(
        base_salary_cents,
        input.base_salary_cents,
        "base_salary_cents"
    );
    set!(
        salary_period,
        input.salary_period.map(Some),
        "salary_period"
    );
    set!(
        sign_on_bonus_cents,
        input.sign_on_bonus_cents,
        "sign_on_bonus_cents"
    );
    set!(
        variable_pay_target_cents,
        input.variable_pay_target_cents,
        "variable_pay_target_cents"
    );
    set!(
        additional_terms,
        input.additional_terms.map(Some),
        "additional_terms"
    );
    set!(letter_body, input.letter_body.map(Some), "letter_body");
    set!(
        approver_user_ids,
        input
            .approver_user_ids
            .map(|ids| ids.iter().map(|id| id.as_uuid()).collect::<Vec<_>>()),
        "approver_user_ids"
    );
    // A default letter nobody edited follows the terms the offer sets.
    if untouched_default {
        row.letter_body = Some(default_letter(job, row));
    }
    Ok(changed)
}

/// Creates a `draft` offer for an application (§7.2, **Creating**).
pub async fn create(
    tx: &mut TenantTx,
    ctx: &Context<'_>,
    application: ApplicationId,
    input: OfferInput,
) -> Result<JobOfferId, OfferError> {
    let (job_id, candidate_id) = repository::application(tx, ctx.unit, application, false)
        .await?
        .ok_or(OfferError::NotFound)?;
    let candidate = lock_candidate(tx, ctx, candidate_id, Lock::Update).await?;
    repository::application(tx, ctx.unit, application, true)
        .await?
        .ok_or(OfferError::NotFound)?;
    if let Some(existing) = repository::live_of_application(tx, ctx.unit, application).await? {
        return Err(OfferError::Exists(existing));
    }
    let opening = input.job_opening_id.ok_or_else(|| {
        OfferError::Invalid(vec![issue(
            "/job_opening_id",
            "offer.opening_required",
            "Choose an opening.",
        )])
    })?;
    let job = repo::jobs::get_for_share(tx, ctx.unit, job_id)
        .await?
        .ok_or(OfferError::NotFound)?;
    let salary_period = job
        .content
        .salary
        .map_or(SalaryPeriod::Year, |salary| salary.period);
    let id = JobOfferId::new();
    let mut row = Row {
        id: id.as_uuid(),
        business_unit_id: ctx.unit.as_uuid(),
        job_id: job_id.as_uuid(),
        application_id: application.as_uuid(),
        candidate_id: candidate_id.as_uuid(),
        job_opening_id: opening.as_uuid(),
        status: OfferStatus::Draft.as_str().to_owned(),
        revision: 1,
        contract_type: job.content.contract_type.clone().unwrap_or_default(),
        start_date: None,
        currency: Some(job.content.currency.as_str().to_owned()),
        base_salary_cents: None,
        salary_period: Some(salary_period.as_str().to_owned()),
        sign_on_bonus_cents: None,
        variable_pay_target_cents: None,
        additional_terms: Some(String::new()),
        letter_body: None,
        rendered_letter: None,
        terms_snapshot: None,
        letter_sha256: None,
        approver_user_ids: Vec::new(),
        submitted_by: None,
        submitted_at: None,
        approved_at: None,
        submitted_recipient_sha256: None,
        approved_recipient_sha256: None,
        expires_in_days: DEFAULT_EXPIRES_IN_DAYS,
        sent_at: None,
        expires_at: None,
        provenance_email_sha256: None,
        created_by: Json(
            serde_json::from_str(&ctx.actor.to_json())
                .map_err(|_| crate::db::DbError::Query("invalid principal".into()))?,
        ),
        created_at: micros(ctx.now),
        updated_at: micros(ctx.now),
    };
    require_open_opening(tx, ctx, &row).await?;
    require_not_rejected(tx, ctx, application).await?;
    let letter_given = input.letter_body.is_some();
    apply(tx, ctx, &job, &mut row, input).await?;
    if !letter_given {
        row.letter_body = Some(default_letter(&job, &row));
    }
    repository::insert(tx, &row).await?;
    activity(tx, ctx, &candidate).await?;
    record(
        tx,
        ctx,
        candidate.id,
        AuditEvent::OfferCreated { offer_id: id },
    )
    .await?;
    Ok(id)
}

/// Edits a `draft`.
pub async fn update(
    tx: &mut TenantTx,
    ctx: &Context<'_>,
    id: JobOfferId,
    input: OfferInput,
) -> Result<(), OfferError> {
    let (candidate, mut row) = lock_both(tx, ctx, id, Lock::Share).await?;
    let status = row.status()?;
    if status != OfferStatus::Draft {
        return Err(OfferError::State(status));
    }
    let job = repo::jobs::get_for_share(tx, ctx.unit, JobId::from_uuid(row.job_id))
        .await?
        .ok_or(OfferError::NotFound)?;
    if let Some(opening) = input.job_opening_id
        && opening.as_uuid() != row.job_opening_id
    {
        let mut moved = row.clone();
        moved.job_opening_id = opening.as_uuid();
        require_open_opening(tx, ctx, &moved).await?;
    }
    let fields = apply(tx, ctx, &job, &mut row, input).await?;
    if fields.is_empty() {
        return Ok(());
    }
    row.updated_at = micros(ctx.now);
    if !repository::update_draft(tx, &row).await? {
        return Err(OfferError::State(status));
    }
    record(
        tx,
        ctx,
        candidate.id,
        AuditEvent::OfferUpdated {
            offer_id: id,
            fields,
        },
    )
    .await
}

async fn submitter(tx: &mut TenantTx, ctx: &Context<'_>) -> Result<Submitter, OfferError> {
    Ok(match ctx.actor {
        CreatedBy::User(id) => Submitter::User { id },
        CreatedBy::ApiKey(id) => Submitter::ApiKey {
            id,
            created_by: repo::api_keys::get(tx, id)
                .await?
                .ok_or(OfferError::NotFound)?
                .created_by,
        },
        // Only staff submit an offer: no operation of a candidate reaches this.
        CreatedBy::Candidate(_) => return Err(OfferError::NotFound),
    })
}

/// The values of every placeholder the offer can fill.
async fn letter_values(
    tx: &mut TenantTx,
    ctx: &Context<'_>,
    job: &Job,
    candidate: &Candidate,
    row: &Row,
    contract_label: &str,
) -> Result<BTreeMap<&'static str, String>, OfferError> {
    let language = job.content.language;
    let organization = repo::organizations::current(tx)
        .await?
        .ok_or(OfferError::NotFound)?;
    let unit = repo::business_units::get(tx, ctx.unit)
        .await?
        .ok_or(OfferError::NotFound)?;
    let location = &job.content.location;
    // The name public job pages show (spec §7.5): the unit's own name is internal.
    let business_unit_name = unit
        .branding_config
        .display_name
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| organization.name.clone());
    let mut values = BTreeMap::from([
        (
            "candidate_name",
            candidate.full_name.clone().unwrap_or_default(),
        ),
        ("job_title", job.content.title.clone()),
        ("organization_name", organization.name),
        ("business_unit_name", business_unit_name),
        ("contract_type", contract_label.to_owned()),
        (
            "work_location",
            letter::format_location(
                location.country,
                location.subdivision.as_deref(),
                location.city.as_deref(),
                job.content.workplace_type,
                language,
            ),
        ),
    ]);
    let currency = row.currency.as_deref().and_then(Currency::parse);
    let period = row.salary_period.as_deref().and_then(SalaryPeriod::parse);
    if let Some(date) = row
        .start_date
        .as_deref()
        .and_then(|date| date.parse::<Date>().ok())
    {
        values.insert("start_date", letter::format_date(date, language));
    }
    if let Some(currency) = currency {
        if let (Some(amount), Some(period)) = (row.base_salary_cents, period) {
            values.insert(
                "base_salary",
                letter::format_pay(amount, currency, period, language),
            );
        }
        for (name, amount) in [
            ("sign_on_bonus", row.sign_on_bonus_cents),
            ("variable_pay_target", row.variable_pay_target_cents),
        ] {
            if let Some(amount) = amount {
                values.insert(name, letter::format_money(amount, currency, language));
            }
        }
    }
    if let Some(terms) = row.additional_terms.clone().filter(|t| !t.is_empty()) {
        values.insert("additional_terms", terms);
    }
    Ok(values)
}

/// Freezes the letter, the terms, and the recipient, and asks every approver (§7.2, §7.5).
pub async fn submit(
    tx: &mut TenantTx,
    ctx: &Context<'_>,
    id: JobOfferId,
) -> Result<(), OfferError> {
    let located = locate(tx, ctx, id).await?;
    let application = ApplicationId::from_uuid(located.application_id);
    let candidate = lock_candidate(
        tx,
        ctx,
        CandidateId::from_uuid(located.candidate_id),
        Lock::Update,
    )
    .await?;
    repository::application(tx, ctx.unit, application, true)
        .await?
        .ok_or(OfferError::NotFound)?;
    let row = lock_offer(tx, ctx, id).await?;
    let status = row.status()?;
    if status != OfferStatus::Draft {
        return Err(OfferError::State(status));
    }
    require_not_rejected(tx, ctx, application).await?;
    let job = require_open_opening(tx, ctx, &row).await?;
    let opening = crate::ids::JobOpeningId::from_uuid(row.job_opening_id);
    if repository::opening_held(tx, ctx.unit, job.id, Some(opening), Some(id)).await? {
        return Err(OfferError::OpeningHeld);
    }

    let submitted_by = submitter(tx, ctx).await?;
    let mut issues = Vec::new();
    let start_date = row
        .start_date
        .as_deref()
        .and_then(|date| date.parse::<Date>().ok());
    match start_date {
        None => issues.push(issue(
            "/start_date",
            "offer.start_date_required",
            "Set a start date.",
        )),
        Some(date) if date < ctx.now.to_zoned(TimeZone::UTC).date() => issues.push(issue(
            "/start_date",
            "offer.start_date_in_past",
            "The start date is before today.",
        )),
        Some(_) => {}
    }
    if row.base_salary_cents.is_none() {
        issues.push(issue(
            "/base_salary_cents",
            "offer.base_salary_required",
            "Set a base salary.",
        ));
    }
    if row.approver_user_ids.is_empty() {
        issues.push(issue(
            "/approver_user_ids",
            "offer.approvers_required",
            "Name at least one approver.",
        ));
    }
    for approver in &row.approver_user_ids {
        let approver = UserId::from_uuid(*approver);
        match eligible_approver(tx, ctx, approver).await? {
            None => issues.push(issue(
                "/approver_user_ids",
                "offer.approver_not_eligible",
                "Every approver needs offers.approve in this business unit.",
            )),
            Some(role) if role != OrgRole::Owner && approver == submitted_by.user() => {
                issues.push(issue(
                    "/approver_user_ids",
                    "offer.self_approver_not_allowed",
                    "Only an owner may approve their own submission.",
                ));
            }
            Some(_) => {}
        }
    }

    let language = job.content.language;
    let country = job.content.location.country;
    let label = letter::contract_label(country, &row.contract_type, language);
    if label.is_none() {
        issues.push(issue(
            "/contract_type",
            "offer.contract_type_required",
            "Choose a contract type of the job's country.",
        ));
    }
    let body = row.letter_body.clone().unwrap_or_default();
    let required: Vec<&str> = ["base_salary", "start_date"]
        .into_iter()
        .chain(set_terms(&row))
        .collect();
    for name in required {
        if !letter::shows(&body, name) {
            issues.push(issue(
                "/letter_body",
                "offer.term_missing_from_letter",
                "The letter must show every term the offer sets.",
            ));
        }
    }
    let values = letter_values(
        tx,
        ctx,
        &job,
        &candidate,
        &row,
        label.as_deref().unwrap_or_default(),
    )
    .await?;
    let rendered = letter::render(&body, &values);
    // A missing base salary or start date already has its own problem.
    if rendered.is_err() && issues.is_empty() {
        issues.push(issue(
            "/letter_body",
            "offer.placeholder_without_value",
            "The letter holds a placeholder the offer has no value for.",
        ));
    } else if let Err(missing) = &rendered
        && missing
            .iter()
            .any(|name| !["base_salary", "start_date", "contract_type"].contains(name))
    {
        issues.push(issue(
            "/letter_body",
            "offer.placeholder_without_value",
            "The letter holds a placeholder the offer has no value for.",
        ));
    }
    let (Ok(rendered), true) = (rendered, issues.is_empty()) else {
        return Err(OfferError::NotReady(issues));
    };
    let (Some(start_date), Some(base_salary_cents), Some(currency), Some(salary_period)) = (
        start_date,
        row.base_salary_cents,
        row.currency.clone(),
        row.salary_period.clone(),
    ) else {
        return Err(OfferError::NotReady(issues));
    };
    let terms = Terms {
        additional_terms: row.additional_terms.clone().unwrap_or_default(),
        base_salary_cents,
        contract_type: row.contract_type.clone(),
        contract_type_label: label.unwrap_or_default(),
        currency,
        salary_period,
        sign_on_bonus_cents: row.sign_on_bonus_cents,
        start_date: start_date.to_string(),
        variable_pay_target_cents: row.variable_pay_target_cents,
    };
    let digest = letter::snapshot_sha256(&rendered, &terms);
    let recipient = contact_binding(ctx.keys, tx.organization_id(), &candidate);
    // The first submission is revision 1; each later one adds 1.
    let revision = row.revision + i32::from(row.submitted_at.is_some());
    let submission = Submission {
        revision,
        rendered_letter: &rendered,
        terms: &terms,
        letter_sha256: &digest,
        recipient: &recipient,
        submitted_by: &submitted_by,
    };
    match repository::submit(tx, &row, submission, ctx.now).await {
        Ok(true) => {}
        Ok(false) => return Err(OfferError::State(status)),
        // Another offer's submission took the opening first.
        Err(error) if is_unique_violation(&error) => return Err(OfferError::OpeningHeld),
        Err(error) => return Err(error.into()),
    }
    repository::insert_approvals(tx, &row, revision, &digest).await?;
    activity(tx, ctx, &candidate).await?;
    record(
        tx,
        ctx,
        candidate.id,
        AuditEvent::OfferSubmitted {
            offer_id: id,
            revision,
            approver_user_ids: row
                .approver_user_ids
                .iter()
                .copied()
                .map(UserId::from_uuid)
                .collect(),
        },
    )
    .await
}

fn is_unique_violation(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .is_some_and(|error| error.is_unique_violation())
}

fn comment(comment: Option<&str>, required: bool) -> Result<Option<String>, OfferError> {
    let comment = comment.map(str::trim).filter(|text| !text.is_empty());
    let invalid = |code, message| OfferError::Invalid(vec![issue("/comment", code, message)]);
    match comment {
        None if required => Err(invalid("comment.required", "A rejection needs a comment.")),
        Some(text) if text.chars().count() > MAX_COMMENT_CHARS => Err(invalid(
            "comment.too_long",
            "The comment is longer than 1,000 characters.",
        )),
        Some(text) if text.chars().any(|c| c.is_control() && c != '\n') => Err(invalid(
            "comment.control_characters",
            "The comment holds control characters.",
        )),
        other => Ok(other.map(str::to_owned)),
    }
}

/// The locks and checks an approval and a rejection share. Returns the approver's role.
async fn pending_decision(
    tx: &mut TenantTx,
    ctx: &Context<'_>,
    id: JobOfferId,
    revision: i32,
    approver: UserId,
) -> Result<(Candidate, Row, OrgRole), OfferError> {
    let (candidate, row) = lock_both(tx, ctx, id, Lock::Share).await?;
    let status = row.status()?;
    if status != OfferStatus::PendingApprover || row.revision != revision {
        return Err(OfferError::State(status));
    }
    let mine = repository::approvals(tx, &[row.id])
        .await?
        .into_iter()
        .find(|a| a.revision == row.revision && a.approver_user_id == approver.as_uuid())
        .ok_or(OfferError::NotAnApprover)?;
    if mine.decision.is_some() {
        return Err(OfferError::State(status));
    }
    let role = eligible_approver(tx, ctx, approver)
        .await?
        .ok_or(OfferError::NotAnApprover)?;
    Ok((candidate, row, role))
}

/// Whether `approver` submitted this revision themselves, or through a key they created.
fn submitted_it(row: &Row, approver: UserId) -> bool {
    row.submitted_by
        .as_ref()
        .is_some_and(|by| by.0.user() == approver)
}

/// One approver signs off the snapshot and the recipient they read (§7.2, **Approve**).
pub async fn approve(
    tx: &mut TenantTx,
    ctx: &Context<'_>,
    id: JobOfferId,
    approver: UserId,
    decision: Decision,
) -> Result<(), OfferError> {
    let (candidate, row, role) = pending_decision(tx, ctx, id, decision.revision, approver).await?;
    let self_approved = submitted_it(&row, approver);
    if self_approved && role != OrgRole::Owner {
        return Err(OfferError::SelfApproval);
    }
    let binding = contact_binding(ctx.keys, tx.organization_id(), &candidate);
    let tag = super::view::recipient_tag(ctx.keys, tx.organization_id(), &row);
    let tag_matches = tag
        .zip(decision.recipient_tag.as_deref())
        .is_some_and(|(expected, given)| bool::from(expected.as_bytes().ct_eq(given.as_bytes())));
    if row.submitted_recipient_sha256.as_deref() != Some(binding.as_str()) || !tag_matches {
        return Err(OfferError::RecipientChanged);
    }
    let text = comment(decision.comment.as_deref(), false)?;
    if !repository::decide(
        tx,
        &row,
        approver,
        "approved",
        text.as_deref(),
        self_approved,
        ctx.now,
    )
    .await?
    {
        return Err(OfferError::State(OfferStatus::PendingApprover));
    }
    repository::approve(tx, &row, ctx.now).await?;
    record(
        tx,
        ctx,
        candidate.id,
        AuditEvent::OfferApproved {
            offer_id: id,
            revision: row.revision,
            self_approved,
        },
    )
    .await
}

/// One approver sends the offer back to `draft`.
pub async fn reject(
    tx: &mut TenantTx,
    ctx: &Context<'_>,
    id: JobOfferId,
    approver: UserId,
    decision: Decision,
) -> Result<(), OfferError> {
    let (candidate, row, _) = pending_decision(tx, ctx, id, decision.revision, approver).await?;
    let text = comment(decision.comment.as_deref(), true)?;
    let conflict = || OfferError::State(OfferStatus::PendingApprover);
    if !repository::decide(
        tx,
        &row,
        approver,
        "rejected",
        text.as_deref(),
        false,
        ctx.now,
    )
    .await?
        || !repository::to_draft(tx, &row, OfferStatus::PendingApprover, ctx.now).await?
    {
        return Err(conflict());
    }
    repository::supersede(tx, row.id, ctx.now).await?;
    record(
        tx,
        ctx,
        candidate.id,
        AuditEvent::OfferRejected {
            offer_id: id,
            revision: row.revision,
        },
    )
    .await
}

async fn back_to_draft(
    tx: &mut TenantTx,
    ctx: &Context<'_>,
    id: JobOfferId,
    from: OfferStatus,
    event: AuditEvent,
) -> Result<(), OfferError> {
    let (candidate, row) = lock_both(tx, ctx, id, Lock::Share).await?;
    let status = row.status()?;
    if status != from || !repository::to_draft(tx, &row, from, ctx.now).await? {
        return Err(OfferError::State(status));
    }
    repository::supersede(tx, row.id, ctx.now).await?;
    record(tx, ctx, candidate.id, event).await
}

/// `pending_approver` → `draft`.
pub async fn recall(
    tx: &mut TenantTx,
    ctx: &Context<'_>,
    id: JobOfferId,
) -> Result<(), OfferError> {
    let event = AuditEvent::OfferRecalled { offer_id: id };
    back_to_draft(tx, ctx, id, OfferStatus::PendingApprover, event).await
}

/// `approved` → `draft`.
pub async fn reopen(
    tx: &mut TenantTx,
    ctx: &Context<'_>,
    id: JobOfferId,
) -> Result<(), OfferError> {
    let event = AuditEvent::OfferReopened { offer_id: id };
    back_to_draft(tx, ctx, id, OfferStatus::Approved, event).await
}

/// Any live status → `withdrawn`, which releases the opening.
pub async fn withdraw(
    tx: &mut TenantTx,
    ctx: &Context<'_>,
    id: JobOfferId,
) -> Result<(), OfferError> {
    let (candidate, row) = lock_both(tx, ctx, id, Lock::Share).await?;
    let status = row.status()?;
    if !repository::withdraw(tx, &row, "staff", ctx.now).await? {
        return Err(OfferError::State(status));
    }
    repository::supersede(tx, row.id, ctx.now).await?;
    record(
        tx,
        ctx,
        candidate.id,
        AuditEvent::OfferWithdrawn {
            offer_id: id,
            reason: "staff",
        },
    )
    .await
}

/// `approved` → `sent_to_candidate`, behind the dispatch lock. The send operation of the next
/// slice wraps this with its link and email; no route calls it yet.
pub async fn send(tx: &mut TenantTx, ctx: &Context<'_>, id: JobOfferId) -> Result<(), OfferError> {
    let located = locate(tx, ctx, id).await?;
    let application = ApplicationId::from_uuid(located.application_id);
    let candidate = lock_candidate(
        tx,
        ctx,
        CandidateId::from_uuid(located.candidate_id),
        Lock::Update,
    )
    .await?;
    repository::application(tx, ctx.unit, application, true)
        .await?
        .ok_or(OfferError::NotFound)?;
    let row = lock_offer(tx, ctx, id).await?;
    let status = row.status()?;
    if status != OfferStatus::Approved {
        return Err(OfferError::State(status));
    }
    require_not_rejected(tx, ctx, application).await?;
    require_open_opening(tx, ctx, &row).await?;
    let binding = contact_binding(ctx.keys, tx.organization_id(), &candidate);
    let authorized_by = if row.approved_recipient_sha256.as_deref() == Some(binding.as_str()) {
        None
    } else {
        match ctx.actor {
            CreatedBy::User(user) => Some(user),
            CreatedBy::ApiKey(_) | CreatedBy::Candidate(_) => {
                return Err(OfferError::RecipientChangeNeedsUser);
            }
        }
    };
    let dispatched = Dispatched {
        delivery: if candidate.email.is_some() {
            "email"
        } else {
            "no_email"
        },
        recipient: &binding,
        authorized_by,
    };
    if !repository::send(tx, &row, dispatched, ctx.now).await? {
        return Err(OfferError::State(status));
    }
    activity(tx, ctx, &candidate).await
}
