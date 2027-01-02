//! Messaging channel accounts (async screening spec §5.1, §7.3; ADR 0018 A1): the provider
//! accounts an organization sends screening messages through.
//!
//! Every operation needs `messaging.manage`, which only owners and admins hold and never a key:
//! the account holds provider secrets. A secret is encrypted for the organization before it is
//! stored, write-only, and never returned, logged, or audited. Each write runs in one guarded
//! transaction that re-reads the caller under the locks (ADR 0007 §1); the provider's own check of
//! the account runs before it, outside any lock, and the write commits only while the account is
//! the one that check read (ADR 0018 A1).

use std::collections::BTreeSet;

use ats_core::auth::permissions::OrgPermission;
use ats_core::ids::{ChannelAccountId, OrganizationId};
use ats_core::messaging::ChannelKind;
use ats_core::messaging::accounts::{
    self, AccountCheck, AccountField, AccountPatchInput, AccountStatus, CurrentAccount,
    NewAccountInput, SecretError, TemplateLanguages, TemplateSet, Templates,
};
use ats_core::messaging::guard::{self, Caller, GuardError};
use ats_core::messaging::hash_key::{HashKey, HashKeyError};
use ats_core::privacy::audit::{AuditEvent, NewAuditEntry, Subject, TraceId};
use ats_core::repo;
use ats_core::repo::messaging_accounts::{
    AccountChanges, AccountWriteError, NewStoredAccount, StoredAccount,
};
use ats_core::secret::Secret;
use ats_core::tenancy::TenantTx;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::http::header::{CACHE_CONTROL, HeaderValue};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::{AuthContext, DeferredSession};
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;
use crate::routes::team::{credential_accepted, end_guarded};

/// The kind of channel an account serves. The email channel needs no account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MessagingAccountKind {
    /// WhatsApp Cloud API; the adapter is `whatsapp_cloud`.
    Whatsapp,
    /// SMS through Twilio; the adapter is `twilio`.
    Sms,
}

impl From<MessagingAccountKind> for ChannelKind {
    fn from(kind: MessagingAccountKind) -> Self {
        match kind {
            MessagingAccountKind::Whatsapp => Self::Whatsapp,
            MessagingAccountKind::Sms => Self::Sms,
        }
    }
}

impl MessagingAccountKind {
    fn of(kind: ChannelKind) -> Result<Self, ApiError> {
        match kind {
            ChannelKind::Whatsapp => Ok(Self::Whatsapp),
            ChannelKind::Sms => Ok(Self::Sms),
            ChannelKind::Email => Err(ApiError::internal(UnexpectedKind)),
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("a stored messaging account has the email kind")]
struct UnexpectedKind;

/// Whether an account sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MessagingAccountStatus {
    Active,
    /// Sends nothing and its webhooks get `401`. Disabling is final.
    Disabled,
}

/// The approved template of one purpose at the provider, per locale.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MessagingTemplateSet {
    /// The template's name at the provider: lowercase letters, digits, and underscores.
    pub name: String,
    pub languages: MessagingTemplateLanguages,
}

/// The provider's language code of a template, for each locale.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MessagingTemplateLanguages {
    /// Such as `en_US`.
    #[serde(rename = "en-US")]
    pub en_us: String,
    /// Such as `pt_BR`.
    #[serde(rename = "pt-BR")]
    pub pt_br: String,
}

/// A WhatsApp account's approved templates: `opening` carries the pack's opening text and two
/// quick-reply buttons, `1` and `2`; `resume` reopens a closed 24-hour window; the
/// `interview_*` templates carry the interview messages of scheduling. `{}` for an account
/// without any, and always for `sms`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MessagingTemplates {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub opening: Option<MessagingTemplateSet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub resume: Option<MessagingTemplateSet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub interview_invitation: Option<MessagingTemplateSet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub interview_confirmation: Option<MessagingTemplateSet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub interview_cancelled: Option<MessagingTemplateSet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub interview_reminder: Option<MessagingTemplateSet>,
}

fn set_body(set: TemplateSet) -> MessagingTemplateSet {
    MessagingTemplateSet {
        name: set.name,
        languages: MessagingTemplateLanguages {
            en_us: set.languages.en_us,
            pt_br: set.languages.pt_br,
        },
    }
}

fn set_core(set: MessagingTemplateSet) -> TemplateSet {
    TemplateSet {
        name: set.name,
        languages: TemplateLanguages {
            en_us: set.languages.en_us,
            pt_br: set.languages.pt_br,
        },
    }
}

impl From<Templates> for MessagingTemplates {
    fn from(templates: Templates) -> Self {
        Self {
            opening: templates.opening.map(set_body),
            resume: templates.resume.map(set_body),
            interview_invitation: templates.interview_invitation.map(set_body),
            interview_confirmation: templates.interview_confirmation.map(set_body),
            interview_cancelled: templates.interview_cancelled.map(set_body),
            interview_reminder: templates.interview_reminder.map(set_body),
        }
    }
}

impl From<MessagingTemplates> for Templates {
    fn from(templates: MessagingTemplates) -> Self {
        Self {
            opening: templates.opening.map(set_core),
            resume: templates.resume.map(set_core),
            interview_invitation: templates.interview_invitation.map(set_core),
            interview_confirmation: templates.interview_confirmation.map(set_core),
            interview_cancelled: templates.interview_cancelled.map(set_core),
            interview_reminder: templates.interview_reminder.map(set_core),
        }
    }
}

/// A channel account. Never a secret.
#[derive(Serialize, ToSchema)]
pub struct MessagingAccount {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub kind: MessagingAccountKind,
    /// `whatsapp_cloud` or `twilio`.
    pub adapter: String,
    pub display_name: String,
    /// WhatsApp: the Cloud API phone number ID. SMS: the sending number in E.164.
    pub sender_id: String,
    /// WhatsApp: the WhatsApp Business Account ID. SMS: the Twilio account SID.
    pub provider_account_id: String,
    pub templates: MessagingTemplates,
    pub status: MessagingAccountStatus,
    /// Where the provider sends webhooks: `PUBLIC_ORIGIN` and
    /// `/v1/webhooks/messaging/{adapter}/{id}`; the path alone when the server has no
    /// `PUBLIC_ORIGIN`.
    pub webhook_url: String,
    /// Always `true`: the access token (WhatsApp) or auth token (SMS) is required.
    pub has_access_secret: bool,
    /// Whether a webhook secret is stored: `true` for `whatsapp`, `false` for `sms`.
    pub has_webhook_secret: bool,
    #[schema(format = "date-time")]
    pub created_at: String,
    #[schema(format = "date-time")]
    pub updated_at: String,
}

impl std::fmt::Debug for MessagingAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MessagingAccount([REDACTED])")
    }
}

/// A created account. `verify_token` is shown in this response only.
#[derive(Serialize, ToSchema)]
pub struct CreatedMessagingAccount {
    #[serde(flatten)]
    pub account: MessagingAccount,
    /// WhatsApp only: the token of the webhook subscription handshake, generated by the server
    /// (32 random bytes, base64url). Set it as the verify token of the webhook in the Meta app.
    /// It is never shown again.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub verify_token: Option<String>,
}

impl std::fmt::Debug for CreatedMessagingAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CreatedMessagingAccount([REDACTED])")
    }
}

/// The organization's accounts.
#[derive(Serialize, ToSchema)]
pub struct MessagingAccountList {
    pub items: Vec<MessagingAccount>,
}

impl std::fmt::Debug for MessagingAccountList {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MessagingAccountList([REDACTED])")
    }
}

/// An account to create.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateMessagingAccount {
    pub kind: MessagingAccountKind,
    /// 1 to 80 characters.
    pub display_name: String,
    /// WhatsApp: the Cloud API phone number ID (digits). SMS: the sending number in E.164.
    pub sender_id: String,
    /// WhatsApp: the WhatsApp Business Account ID (digits). SMS: the Twilio account SID (`AC` and
    /// 32 hexadecimal characters). A provider account belongs to one organization.
    pub provider_account_id: String,
    /// WhatsApp: the access token. SMS: the auth token, which also signs its webhooks. 1 to 4096
    /// characters. Write-only.
    #[schema(write_only)]
    pub access_secret: String,
    /// WhatsApp: the app secret that signs webhooks; required. Not allowed for `sms`. 1 to 4096
    /// characters. Write-only.
    #[serde(default)]
    #[schema(write_only)]
    pub webhook_secret: Option<String>,
    /// WhatsApp only.
    #[serde(default)]
    pub templates: Option<MessagingTemplates>,
}

/// A change to an account: each field of the creation except `kind`, all optional. A secret that is omitted
/// keeps the stored one.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateMessagingAccount {
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub sender_id: Option<String>,
    #[serde(default)]
    pub provider_account_id: Option<String>,
    #[serde(default)]
    #[schema(write_only)]
    pub access_secret: Option<String>,
    #[serde(default)]
    #[schema(write_only)]
    pub webhook_secret: Option<String>,
    #[serde(default)]
    pub templates: Option<MessagingTemplates>,
}

fn body(state: &AppState, account: StoredAccount) -> Result<MessagingAccount, ApiError> {
    let adapter = account
        .kind
        .adapter()
        .ok_or_else(|| ApiError::internal(UnexpectedKind))?;
    let path = format!("/v1/webhooks/messaging/{adapter}/{}", account.id);
    let webhook_url = match &state.auth.public_origin {
        Some(origin) => format!("{}{path}", origin.trim_end_matches('/')),
        None => path,
    };
    Ok(MessagingAccount {
        id: account.id.as_uuid(),
        kind: MessagingAccountKind::of(account.kind)?,
        adapter: adapter.to_owned(),
        display_name: account.display_name,
        sender_id: account.sender_id,
        provider_account_id: account.provider_account_id,
        templates: account.templates.into(),
        status: match account.status {
            AccountStatus::Active => MessagingAccountStatus::Active,
            AccountStatus::Disabled => MessagingAccountStatus::Disabled,
        },
        webhook_url,
        has_access_secret: true,
        has_webhook_secret: account.webhook_secret.is_some(),
        created_at: account.created_at.to_string(),
        updated_at: account.updated_at.to_string(),
    })
}

fn validation(issues: Vec<ats_core::business_units::FieldIssue>) -> ApiError {
    ApiError::Validation(issues.into_iter().map(FieldError::from).collect())
}

fn account_id(raw: &str) -> Result<ChannelAccountId, ApiError> {
    Uuid::parse_str(raw)
        .map(ChannelAccountId::from_uuid)
        .map_err(|_| ApiError::NotFound)
}

fn secret_error(error: SecretError) -> ApiError {
    match error {
        SecretError::NotConfigured => ApiError::EncryptionNotConfigured,
        other => ApiError::internal(other),
    }
}

async fn checked_hash_key(state: &AppState) -> Result<&HashKey, ApiError> {
    let key = state
        .screening_hash_key
        .as_ref()
        .ok_or_else(|| ApiError::service_unavailable(HashKeyError::Missing))?;
    key.check_database(&state.pool)
        .await
        .map_err(ApiError::service_unavailable)?;
    Ok(key)
}

fn guard_error(error: GuardError, state: &AppState) -> ApiError {
    match error {
        GuardError::Unauthenticated => ApiError::Unauthenticated,
        GuardError::Db(ats_core::db::DbError::LockTimeout) => {
            ApiError::lock_timeout(state.lock_timeout)
        }
        GuardError::Db(error) => error.into(),
    }
}

fn write_error(error: AccountWriteError, state: &AppState) -> ApiError {
    match error {
        AccountWriteError::ActiveExists => ApiError::Conflict {
            detail: "The organization already has an active account of this kind. Disable it first.",
        },
        AccountWriteError::ProviderAccountTaken => {
            ApiError::Validation(vec![FieldError::with_code(
                "/provider_account_id",
                "provider_account_id.unavailable",
                "This provider account cannot be used.",
            )])
        }
        AccountWriteError::WebhookSecretTaken => ApiError::Validation(vec![FieldError::with_code(
            "/webhook_secret",
            "webhook_secret.unavailable",
            "This webhook secret cannot be used.",
        )]),
        AccountWriteError::Db(ats_core::db::DbError::LockTimeout) => {
            ApiError::lock_timeout(state.lock_timeout)
        }
        AccountWriteError::Db(error) => error.into(),
    }
}

/// The caller of a write: a session, since `messaging.manage` is never held by a key.
fn caller(ctx: &AuthContext) -> Result<Caller<'static>, ApiError> {
    let session = ctx.session().ok_or(ApiError::Forbidden)?;
    Ok(Caller::Session {
        user_id: session.user_id(),
        session_id: session.session_id(),
    })
}

/// Open the caller's guarded transaction through the authenticated context and lock the
/// organization before any account or credential row.
async fn begin_account_write(
    ctx: &AuthContext,
    state: &AppState,
    kind: ChannelKind,
) -> Result<TenantTx, ApiError> {
    let mut tx = ctx
        .guarded_tx(state.lock_timeout)
        .await
        .map_err(|error| match error {
            ApiError::LockTimeout { .. } => ApiError::lock_timeout(state.lock_timeout),
            other => other,
        })?;
    repo::organizations::lock(&mut tx)
        .await
        .map_err(|error| guard_error(error.into(), state))?;
    repo::messaging_accounts::lock_channel(&mut tx, kind)
        .await
        .map_err(|error| guard_error(error.into(), state))?;
    Ok(tx)
}

async fn run_check(state: &AppState, check: &AccountCheck) -> Result<(), ApiError> {
    if let Some(validator) = state.account_validators.get(check.kind) {
        validator.validate(check).await.map_err(validation)?;
    }
    Ok(())
}

fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// List the messaging accounts.
///
/// Every account of the organization, oldest first, disabled ones included. Never a secret.
/// Needs `messaging.manage`.
#[utoipa::path(
    get,
    path = "/v1/messaging/accounts",
    tag = "messaging",
    operation_id = "listMessagingAccounts",
    responses(
        (status = 200, description = "The organization's accounts.", body = MessagingAccountList),
        (status = 401, description = "Unauthenticated: no session or API key, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller lacks `messaging.manage`.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_messaging_accounts(
    State(state): State<AppState>,
    ctx: AuthContext,
) -> Result<Json<MessagingAccountList>, ApiError> {
    ctx.require(OrgPermission::MessagingManage)?;
    let mut tx = ctx.tenant_tx().await?;
    let accounts = repo::messaging_accounts::list(&mut tx).await?;
    tx.commit().await?;
    let items = accounts
        .into_iter()
        .map(|account| body(&state, account))
        .collect::<Result<_, _>>()?;
    Ok(Json(MessagingAccountList { items }))
}

/// Create a messaging account.
///
/// At most one `active` account per kind. The secrets are encrypted for this organization before
/// they are stored and never come back. A WhatsApp account's response carries `verify_token`,
/// shown once. A provider account (the business account ID or the account SID) can belong to one
/// organization only. Without `SECRETS_ENCRYPTION_KEYS` on the server the request fails with
/// `503 encryption-not-configured`. A missing or mismatched `SCREENING_HASH_KEY` also refuses
/// secret writes with `503 service-unavailable`. Needs `messaging.manage`.
#[utoipa::path(
    post,
    path = "/v1/messaging/accounts",
    tag = "messaging",
    operation_id = "createMessagingAccount",
    request_body = CreateMessagingAccount,
    responses(
        (status = 201, description = "The account, and for WhatsApp its verify token.", body = CreatedMessagingAccount),
        (status = 401, description = "Unauthenticated: no live user session.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller lacks `messaging.manage` (an API key never holds it); or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Conflict: the organization already has an active account of this kind.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed. Codes: `display_name.invalid_length`, `display_name.control_characters`, `sender_id.invalid`, `provider_account_id.invalid`, `provider_account_id.unavailable`, `access_secret.invalid`, `webhook_secret.required`, `webhook_secret.invalid`, `webhook_secret.not_allowed`, `webhook_secret.unavailable`, `templates.not_allowed`, `templates.name_invalid`, `templates.language_invalid`, `kind.unsupported`; or a field is missing, unknown, or of the wrong type. The provider's own check may add more.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Encryption Not Configured: the server has no `SECRETS_ENCRYPTION_KEYS`. Service Unavailable: the screening hash key is unavailable, or a database lock wait timed out (retry). Nothing was stored.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn create_messaging_account(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    deferred: DeferredSession,
    request: Result<ApiJson<CreateMessagingAccount>, ApiError>,
) -> Result<Response, ApiError> {
    let result = async {
        let ApiJson(request) = request?;
        create_account(&state, request_id, &deferred.0, request).await
    }
    .await;
    if credential_accepted(&result) {
        deferred.record_accepted(&state).await;
    }
    result
}

async fn create_account(
    state: &AppState,
    request_id: Option<Extension<RequestId>>,
    ctx: &AuthContext,
    request: CreateMessagingAccount,
) -> Result<Response, ApiError> {
    ctx.require(OrgPermission::MessagingManage)?;
    let caller = caller(ctx)?;
    let valid = accounts::validate_new(NewAccountInput {
        kind: request.kind.into(),
        display_name: request.display_name,
        sender_id: request.sender_id,
        provider_account_id: request.provider_account_id,
        access_secret: Secret::new(request.access_secret),
        webhook_secret: request.webhook_secret.map(Secret::new),
        templates: request.templates.map(Templates::from),
    })
    .map_err(validation)?;
    let keys = state.secrets.as_deref();
    if keys.is_none() {
        return Err(ApiError::EncryptionNotConfigured);
    }
    let hash_key = checked_hash_key(state).await?;
    run_check(
        state,
        &AccountCheck {
            kind: valid.kind,
            sender_id: valid.sender_id.clone(),
            provider_account_id: valid.provider_account_id.clone(),
            access_secret: valid.access_secret.clone(),
            templates: valid.templates.clone(),
        },
    )
    .await?;
    let organization_id = ctx.organization_id;
    let encrypt = |column, value: &Secret<String>| {
        accounts::encrypt_secret(keys, organization_id, column, value).map_err(secret_error)
    };
    let verify_token = (valid.kind == ChannelKind::Whatsapp)
        .then(accounts::generate_verify_token)
        .transpose()
        .map_err(ApiError::internal)?;
    let webhook_digest = valid
        .webhook_secret
        .as_ref()
        .map(|secret| hash_key.webhook_secret_digest(secret));
    let new = NewStoredAccount {
        id: ChannelAccountId::new(),
        kind: valid.kind,
        display_name: valid.display_name,
        sender_id: valid.sender_id,
        provider_account_id: valid.provider_account_id,
        access_secret: encrypt(accounts::ACCESS_COLUMN, &valid.access_secret)?,
        webhook_secret: valid
            .webhook_secret
            .as_ref()
            .map(|secret| encrypt(accounts::WEBHOOK_COLUMN, secret))
            .transpose()?,
        webhook_secret_digest: webhook_digest,
        verify_token: verify_token
            .as_ref()
            .map(|token| encrypt(accounts::VERIFY_COLUMN, token))
            .transpose()?,
        templates: valid.templates,
    };
    let mut tx = begin_account_write(ctx, state, new.kind).await?;
    let outcome = async {
        let checked = guard::recheck(&mut tx, caller, state.clock.as_ref())
            .await
            .map_err(|e| guard_error(e, state))?;
        if !checked.permissions.has(OrgPermission::MessagingManage) {
            return Err(ApiError::Forbidden);
        }
        let existing = repo::messaging_accounts::list(&mut tx).await?;
        if existing
            .iter()
            .any(|a| a.kind == new.kind && a.status == AccountStatus::Active)
        {
            return Err(write_error(AccountWriteError::ActiveExists, state));
        }
        let stored = repo::messaging_accounts::insert(&mut tx, &new, checked.now)
            .await
            .map_err(|e| write_error(e, state))?;
        append_audit(
            &mut tx,
            ctx,
            &request_id,
            Subject::MessagingAccount(stored.id),
            AuditEvent::MessagingAccountCreated {
                kind: stored.kind.as_str(),
            },
            checked.now,
        )
        .await?;
        Ok::<_, ApiError>(stored)
    }
    .await;
    let stored = end_guarded(tx, outcome, state.lock_timeout).await?;
    tracing::info!(
        event = "messaging.account_created",
        outcome = "success",
        organization_id = %organization_id,
        account_id = %stored.id,
        kind = stored.kind.as_str(),
        trace_id = trace_id(&request_id),
        "security event"
    );
    let created = CreatedMessagingAccount {
        account: body(state, stored)?,
        verify_token: verify_token.map(|token| token.expose().clone()),
    };
    Ok(no_store(
        (StatusCode::CREATED, Json(created)).into_response(),
    ))
}

async fn append_audit(
    tx: &mut TenantTx,
    ctx: &AuthContext,
    request_id: &Option<Extension<RequestId>>,
    subject: Subject,
    event: AuditEvent,
    now: jiff::Timestamp,
) -> Result<(), ApiError> {
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: None,
            actor: ctx.actor(),
            subject,
            event,
            trace_id: TraceId::parse(trace_id(request_id)),
            occurred_at: now,
        },
    )
    .await?;
    Ok(())
}

/// Change a messaging account.
///
/// Any field of the creation except `kind`. A secret that is omitted keeps the stored one. When
/// the change touches `templates`, `provider_account_id`, `sender_id`, or `access_secret`, the
/// provider checks the account as it will be (stored values with the change applied) before
/// anything is stored. An account that changed while the request ran answers `409 conflict`: read
/// it again and retry. A disabled account cannot be changed. Needs `messaging.manage`.
#[utoipa::path(
    patch,
    path = "/v1/messaging/accounts/{account_id}",
    tag = "messaging",
    operation_id = "updateMessagingAccount",
    params(("account_id" = String, Path, format = "uuid", description = "The account's ID.")),
    request_body = UpdateMessagingAccount,
    responses(
        (status = 200, description = "The account after the change.", body = MessagingAccount),
        (status = 401, description = "Unauthenticated: no live user session.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller lacks `messaging.manage`; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such account in the caller's organization.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Conflict: the account changed while the request ran, or it is disabled.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed. The codes of `createMessagingAccount`; `session_open` when `sender_id` or `provider_account_id` changes while a screening session is open on the account; or a field is unknown or of the wrong type.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Encryption Not Configured: a secret was submitted and the server has no `SECRETS_ENCRYPTION_KEYS`. Service Unavailable: a secret was submitted and the screening hash key is unavailable, or a database lock wait timed out (retry).", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn update_messaging_account(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    deferred: DeferredSession,
    Path(raw_id): Path<String>,
    request: Result<ApiJson<UpdateMessagingAccount>, ApiError>,
) -> Result<Json<MessagingAccount>, ApiError> {
    let result = async {
        let ApiJson(request) = request?;
        update_account(&state, request_id, &deferred.0, &raw_id, request).await
    }
    .await;
    if credential_accepted(&result) {
        deferred.record_accepted(&state).await;
    }
    result
}

async fn update_account(
    state: &AppState,
    request_id: Option<Extension<RequestId>>,
    ctx: &AuthContext,
    raw_id: &str,
    request: UpdateMessagingAccount,
) -> Result<Json<MessagingAccount>, ApiError> {
    let id = account_id(raw_id)?;
    let organization_id = ctx.organization_id;
    // The account as the request reads it, before the provider check and outside any lock. An
    // ID of another organization is `404` whoever asks; `403` is for this organization's own.
    let mut tx = ctx.tenant_tx().await?;
    let read = repo::messaging_accounts::get(&mut tx, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    tx.commit().await?;
    ctx.require(OrgPermission::MessagingManage)?;
    let caller = caller(ctx)?;
    let patch = accounts::validate_patch(
        read.kind,
        AccountPatchInput {
            display_name: request.display_name,
            sender_id: request.sender_id,
            provider_account_id: request.provider_account_id,
            access_secret: request.access_secret.map(Secret::new),
            webhook_secret: request.webhook_secret.map(Secret::new),
            templates: request.templates.map(Templates::from),
        },
    )
    .map_err(validation)?;
    let current = CurrentAccount {
        display_name: &read.display_name,
        sender_id: &read.sender_id,
        provider_account_id: &read.provider_account_id,
        templates: &read.templates,
    };
    let changed = accounts::changed_fields(&patch, &current);
    let keys = state.secrets.as_deref();
    if keys.is_none() && (patch.access_secret.is_some() || patch.webhook_secret.is_some()) {
        return Err(ApiError::EncryptionNotConfigured);
    }
    let hash_key = if patch.access_secret.is_some() || patch.webhook_secret.is_some() {
        Some(checked_hash_key(state).await?)
    } else {
        None
    };
    if read.status == AccountStatus::Active
        && accounts::needs_provider_check(&changed)
        && state.account_validators.get(read.kind).is_some()
    {
        let access_secret = match &patch.access_secret {
            Some(secret) => secret.clone(),
            None => accounts::decrypt_secret(
                keys,
                organization_id,
                accounts::ACCESS_COLUMN,
                &read.access_secret,
            )
            .map_err(secret_error)?,
        };
        run_check(
            state,
            &AccountCheck {
                kind: read.kind,
                sender_id: patch
                    .sender_id
                    .clone()
                    .unwrap_or_else(|| read.sender_id.clone()),
                provider_account_id: patch
                    .provider_account_id
                    .clone()
                    .unwrap_or_else(|| read.provider_account_id.clone()),
                access_secret,
                templates: patch
                    .templates
                    .clone()
                    .unwrap_or_else(|| read.templates.clone()),
            },
        )
        .await?;
    }
    let encrypt = |column, value: &Secret<String>| {
        accounts::encrypt_secret(keys, organization_id, column, value).map_err(secret_error)
    };
    let access_secret = patch
        .access_secret
        .as_ref()
        .map(|secret| encrypt(accounts::ACCESS_COLUMN, secret))
        .transpose()?;
    let webhook_secret = patch
        .webhook_secret
        .as_ref()
        .map(|secret| {
            Ok::<_, ApiError>((
                encrypt(accounts::WEBHOOK_COLUMN, secret)?,
                hash_key
                    .ok_or_else(|| ApiError::service_unavailable(HashKeyError::Missing))?
                    .webhook_secret_digest(secret),
            ))
        })
        .transpose()?;
    let mut tx = begin_account_write(ctx, state, read.kind).await?;
    let outcome = async {
        let locked = repo::messaging_accounts::get_for_update(&mut tx, id)
            .await
            .map_err(|e| guard_error(e.into(), state))?;
        let checked = guard::recheck(&mut tx, caller, state.clock.as_ref())
            .await
            .map_err(|e| guard_error(e, state))?;
        if !checked.permissions.has(OrgPermission::MessagingManage) {
            return Err(ApiError::Forbidden);
        }
        let locked = locked.ok_or(ApiError::NotFound)?;
        // The provider checked the account as it read it: write only while it is still that account.
        if locked.verification_revision != read.verification_revision
            || locked.templates != read.templates
            || locked.status != read.status
            || locked.display_name != read.display_name
        {
            return Err(ApiError::Conflict {
                detail: "The account changed while the request ran. Read it again and retry.",
            });
        }
        if locked.status == AccountStatus::Disabled {
            return Err(ApiError::Conflict {
                detail: "A disabled account cannot be changed.",
            });
        }
        if changed.is_empty() {
            return Ok((locked, false));
        }
        let held = accounts::open_session_issues(&changed);
        if !held.is_empty() && repo::messaging_accounts::has_open_session(&mut tx, id).await? {
            return Err(validation(held));
        }
        let changes = AccountChanges {
            display_name: patch.display_name,
            sender_id: patch.sender_id,
            provider_account_id: patch.provider_account_id,
            access_secret,
            webhook_secret,
            templates: patch.templates,
            bump_revision: changed.iter().any(|f| f.is_verification_material()),
        };
        let stored = repo::messaging_accounts::update(&mut tx, id, &changes, checked.now)
            .await
            .map_err(|e| write_error(e, state))?
            .ok_or(ApiError::NotFound)?;
        let fields: BTreeSet<AccountField> = changed;
        append_audit(
            &mut tx,
            ctx,
            &request_id,
            Subject::MessagingAccount(stored.id),
            AuditEvent::MessagingAccountUpdated {
                fields: fields.iter().map(|f| f.as_str()).collect(),
            },
            checked.now,
        )
        .await?;
        Ok::<_, ApiError>((stored, true))
    }
    .await;
    let (stored, written) = end_guarded(tx, outcome, state.lock_timeout).await?;
    if written {
        tracing::info!(
            event = "messaging.account_updated",
            outcome = "success",
            organization_id = %organization_id,
            account_id = %stored.id,
            trace_id = trace_id(&request_id),
            "security event"
        );
    }
    Ok(Json(body(state, stored)?))
}

/// Disable a messaging account.
///
/// A disabled account sends nothing and its webhooks get `401`. Disabling is final and
/// idempotent: there is no way back and no `DELETE`, because the account's ID stays in its
/// sessions. Needs `messaging.manage`.
#[utoipa::path(
    post,
    path = "/v1/messaging/accounts/{account_id}/disable",
    tag = "messaging",
    operation_id = "disableMessagingAccount",
    params(("account_id" = String, Path, format = "uuid", description = "The account's ID.")),
    responses(
        (status = 200, description = "The account, disabled.", body = MessagingAccount),
        (status = 401, description = "Unauthenticated: no live user session.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller lacks `messaging.manage`; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such account in the caller's organization.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "A database lock wait timed out. Retry the request.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
)]
pub async fn disable_messaging_account(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    deferred: DeferredSession,
    Path(raw_id): Path<String>,
) -> Result<Json<MessagingAccount>, ApiError> {
    let result = disable_account(&state, request_id, &deferred.0, &raw_id).await;
    if credential_accepted(&result) {
        deferred.record_accepted(&state).await;
    }
    result
}

async fn disable_account(
    state: &AppState,
    request_id: Option<Extension<RequestId>>,
    ctx: &AuthContext,
    raw_id: &str,
) -> Result<Json<MessagingAccount>, ApiError> {
    let id = account_id(raw_id)?;
    let organization_id: OrganizationId = ctx.organization_id;
    let mut tx = ctx.tenant_tx().await?;
    let kind = repo::messaging_accounts::get(&mut tx, id)
        .await?
        .ok_or(ApiError::NotFound)?
        .kind;
    tx.commit().await?;
    ctx.require(OrgPermission::MessagingManage)?;
    let caller = caller(ctx)?;
    let mut tx = begin_account_write(ctx, state, kind).await?;
    let outcome = async {
        let locked = repo::messaging_accounts::get_for_update(&mut tx, id)
            .await
            .map_err(|e| guard_error(e.into(), state))?;
        let checked = guard::recheck(&mut tx, caller, state.clock.as_ref())
            .await
            .map_err(|e| guard_error(e, state))?;
        if !checked.permissions.has(OrgPermission::MessagingManage) {
            return Err(ApiError::Forbidden);
        }
        let locked = locked.ok_or(ApiError::NotFound)?;
        if locked.status == AccountStatus::Disabled {
            return Ok((locked, false));
        }
        let stored = repo::messaging_accounts::disable(&mut tx, id, checked.now)
            .await?
            .ok_or(ApiError::NotFound)?;
        append_audit(
            &mut tx,
            ctx,
            &request_id,
            Subject::MessagingAccount(stored.id),
            AuditEvent::MessagingAccountDisabled,
            checked.now,
        )
        .await?;
        Ok::<_, ApiError>((stored, true))
    }
    .await;
    let (stored, written) = end_guarded(tx, outcome, state.lock_timeout).await?;
    if written {
        tracing::info!(
            event = "messaging.account_disabled",
            outcome = "success",
            organization_id = %organization_id,
            account_id = %stored.id,
            trace_id = trace_id(&request_id),
            "security event"
        );
    }
    Ok(Json(body(state, stored)?))
}
