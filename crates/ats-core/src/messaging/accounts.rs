//! Channel accounts (spec §5.1, §7.3; ADR 0018 A1): validation of what staff submit, the
//! encryption of the provider secrets, and the account check that adapters register.
//!
//! Every secret is encrypted with `SECRETS_ENCRYPTION_KEYS` before it is stored, bound to the
//! organization, the table, and the column (ADR 0003 §6), and is write-only: no response, log
//! line, audit row, or error carries it. No function here returns a secret except
//! [`decrypt_secret`], for the code that sends or verifies with it.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;

use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};

use super::ChannelKind;
use crate::ai::BoxFuture;
use crate::business_units::FieldIssue;
use crate::country_packs::NoticeLocale;
use crate::ids::OrganizationId;
use crate::secret::Secret;
use crate::secrets::{DecryptError, EncryptError, SecretContext, SecretKeys};

/// The table the secrets are stored in: part of their associated data.
pub const TABLE: &str = "messaging_channel_accounts";
/// The columns that hold ciphertext: part of the associated data of each.
pub const ACCESS_COLUMN: &str = "access_secret";
pub const WEBHOOK_COLUMN: &str = "webhook_secret";
pub const VERIFY_COLUMN: &str = "verify_token";

pub const MAX_DISPLAY_NAME_CHARS: usize = 80;
pub const MAX_SECRET_CHARS: usize = 4096;

/// The associated data of an organization's secret in `column`.
pub fn secret_context(organization_id: OrganizationId, column: &'static str) -> SecretContext {
    SecretContext {
        organization_id,
        table: TABLE,
        column,
        row_id: None,
    }
}

/// Whether an account sends (`active`) or is shut off for good (`disabled`, spec §7.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountStatus {
    Active,
    Disabled,
}

impl AccountStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Disabled => "disabled",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "active" => Some(Self::Active),
            "disabled" => Some(Self::Disabled),
            _ => None,
        }
    }
}

/// The approved templates of one purpose, per locale: the template's name at the provider and its
/// language code there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TemplateSet {
    pub name: String,
    pub languages: TemplateLanguages,
}

/// The provider's language code of a template for each locale of the packs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TemplateLanguages {
    #[serde(rename = "en-US")]
    pub en_us: String,
    #[serde(rename = "pt-BR")]
    pub pt_br: String,
}

impl TemplateLanguages {
    pub fn code(&self, locale: NoticeLocale) -> &str {
        match locale {
            NoticeLocale::EnUs => &self.en_us,
            NoticeLocale::PtBr => &self.pt_br,
        }
    }
}

/// A WhatsApp account's templates (spec §5.1): `{}` for an account without any yet. Unknown
/// members are refused on write; absent members default (REL-02).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Templates {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opening: Option<TemplateSet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume: Option<TemplateSet>,
    /// The four interview messages (interview scheduling spec §7.9).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interview_invitation: Option<TemplateSet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interview_confirmation: Option<TemplateSet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interview_cancelled: Option<TemplateSet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interview_reminder: Option<TemplateSet>,
}

impl Templates {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// What staff submit to create an account, before validation.
#[derive(Debug, Clone)]
pub struct NewAccountInput {
    pub kind: ChannelKind,
    pub display_name: String,
    pub sender_id: String,
    pub provider_account_id: String,
    pub access_secret: Secret<String>,
    pub webhook_secret: Option<Secret<String>>,
    pub templates: Option<Templates>,
}

/// A validated new account. Strings are trimmed; the secrets are checked for length only.
#[derive(Debug, Clone)]
pub struct ValidNewAccount {
    pub kind: ChannelKind,
    pub display_name: String,
    pub sender_id: String,
    pub provider_account_id: String,
    pub access_secret: Secret<String>,
    pub webhook_secret: Option<Secret<String>>,
    pub templates: Templates,
}

/// What staff submit to change an account: every field of the creation except the kind. A secret
/// that is `None` keeps the stored one (spec §7.3).
#[derive(Debug, Clone, Default)]
pub struct AccountPatchInput {
    pub display_name: Option<String>,
    pub sender_id: Option<String>,
    pub provider_account_id: Option<String>,
    pub access_secret: Option<Secret<String>>,
    pub webhook_secret: Option<Secret<String>>,
    pub templates: Option<Templates>,
}

/// A validated change.
#[derive(Debug, Clone, Default)]
pub struct ValidPatch {
    pub display_name: Option<String>,
    pub sender_id: Option<String>,
    pub provider_account_id: Option<String>,
    pub access_secret: Option<Secret<String>>,
    pub webhook_secret: Option<Secret<String>>,
    pub templates: Option<Templates>,
}

fn issue(pointer: &'static str, code: &'static str, message: &'static str) -> FieldIssue {
    FieldIssue {
        pointer,
        code,
        message,
    }
}

/// What refuses a change of `changed` while a session is open: the routing identity of the
/// account stays (ADR 0018 A1).
pub fn open_session_issues(changed: &BTreeSet<AccountField>) -> Vec<FieldIssue> {
    [
        (AccountField::SenderId, "/sender_id"),
        (AccountField::ProviderAccountId, "/provider_account_id"),
    ]
    .into_iter()
    .filter(|(field, _)| changed.contains(field))
    .map(|(_, pointer)| {
        issue(
            pointer,
            "session_open",
            "Cannot change while a screening session is open on this account.",
        )
    })
    .collect()
}

/// A bidi control (U+202A to U+202E, U+2066 to U+2069): a format character that makes text
/// display in another order than it is stored.
fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

pub(super) fn has_control_characters(value: &str) -> bool {
    value.chars().any(|c| c.is_control() || is_bidi_control(c))
}

fn display_name(value: &str, issues: &mut Vec<FieldIssue>) -> Option<String> {
    let trimmed = value.trim();
    if !(1..=MAX_DISPLAY_NAME_CHARS).contains(&trimmed.chars().count()) {
        issues.push(issue(
            "/display_name",
            "display_name.invalid_length",
            "Enter a name of 1 to 80 characters.",
        ));
        None
    } else if has_control_characters(trimmed) {
        issues.push(issue(
            "/display_name",
            "display_name.control_characters",
            "Remove control characters.",
        ));
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn all_digits(value: &str, max: usize) -> bool {
    (1..=max).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_digit())
}

/// An E.164 number: `+`, a non-zero digit, then 7 to 14 more digits.
fn is_e164(value: &str) -> bool {
    value.strip_prefix('+').is_some_and(|digits| {
        (8..=15).contains(&digits.len())
            && digits.bytes().all(|b| b.is_ascii_digit())
            && !digits.starts_with('0')
    })
}

fn sender_id(kind: ChannelKind, value: &str, issues: &mut Vec<FieldIssue>) -> Option<String> {
    let trimmed = value.trim();
    let ok = match kind {
        ChannelKind::Whatsapp => all_digits(trimmed, 32),
        ChannelKind::Sms => is_e164(trimmed),
        ChannelKind::Email => false,
    };
    if ok {
        Some(trimmed.to_owned())
    } else {
        issues.push(issue(
            "/sender_id",
            "sender_id.invalid",
            match kind {
                ChannelKind::Sms => "Enter the sending number in E.164 form, such as +15551230000.",
                _ => "Enter the phone number ID of the WhatsApp Cloud API number.",
            },
        ));
        None
    }
}

fn provider_account_id(
    kind: ChannelKind,
    value: &str,
    issues: &mut Vec<FieldIssue>,
) -> Option<String> {
    let trimmed = value.trim();
    let ok = match kind {
        ChannelKind::Whatsapp => all_digits(trimmed, 32),
        // A Twilio account SID: `AC` and 32 hexadecimal characters.
        ChannelKind::Sms => {
            trimmed.len() == 34
                && trimmed.starts_with("AC")
                && trimmed[2..].bytes().all(|b| b.is_ascii_hexdigit())
        }
        ChannelKind::Email => false,
    };
    if ok {
        Some(trimmed.to_owned())
    } else {
        issues.push(issue(
            "/provider_account_id",
            "provider_account_id.invalid",
            match kind {
                ChannelKind::Sms => "Enter the Twilio account SID.",
                _ => "Enter the WhatsApp Business Account ID.",
            },
        ));
        None
    }
}

fn secret(
    value: &Secret<String>,
    pointer: &'static str,
    code: &'static str,
    issues: &mut Vec<FieldIssue>,
) -> Option<Secret<String>> {
    let trimmed = value.expose().trim();
    if (1..=MAX_SECRET_CHARS).contains(&trimmed.chars().count()) && !has_control_characters(trimmed)
    {
        Some(Secret::new(trimmed.to_owned()))
    } else {
        issues.push(issue(
            pointer,
            code,
            "Enter a value of 1 to 4096 characters without control characters.",
        ));
        None
    }
}

fn access_secret(value: &Secret<String>, issues: &mut Vec<FieldIssue>) -> Option<Secret<String>> {
    secret(value, "/access_secret", "access_secret.invalid", issues)
}

fn webhook_secret(
    kind: ChannelKind,
    value: &Secret<String>,
    issues: &mut Vec<FieldIssue>,
) -> Option<Secret<String>> {
    if kind != ChannelKind::Whatsapp {
        issues.push(issue(
            "/webhook_secret",
            "webhook_secret.not_allowed",
            "Only a WhatsApp account has a webhook secret.",
        ));
        return None;
    }
    secret(value, "/webhook_secret", "webhook_secret.invalid", issues)
}

fn template_name(value: &str) -> bool {
    (1..=512).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// A provider language code such as `en`, `en_US`, or `pt_BR`.
fn language_code(value: &str) -> bool {
    let (language, region) = match value.split_once('_') {
        Some((language, region)) => (language, Some(region)),
        None => (value, None),
    };
    (2..=3).contains(&language.len())
        && language.bytes().all(|b| b.is_ascii_lowercase())
        && region.is_none_or(|r| r.len() == 2 && r.bytes().all(|b| b.is_ascii_uppercase()))
}

fn template_set(
    set: &TemplateSet,
    name_pointer: &'static str,
    en_pointer: &'static str,
    pt_pointer: &'static str,
    issues: &mut Vec<FieldIssue>,
) {
    if !template_name(&set.name) {
        issues.push(issue(
            name_pointer,
            "templates.name_invalid",
            "A template name is lowercase letters, digits, and underscores.",
        ));
    }
    for (pointer, code) in [
        (en_pointer, &set.languages.en_us),
        (pt_pointer, &set.languages.pt_br),
    ] {
        if !language_code(code) {
            issues.push(issue(
                pointer,
                "templates.language_invalid",
                "Enter the provider's language code, such as en_US.",
            ));
        }
    }
}

fn templates(kind: ChannelKind, value: &Templates, issues: &mut Vec<FieldIssue>) {
    if kind != ChannelKind::Whatsapp {
        if !value.is_empty() {
            issues.push(issue(
                "/templates",
                "templates.not_allowed",
                "Only a WhatsApp account has templates.",
            ));
        }
        return;
    }
    if let Some(opening) = &value.opening {
        template_set(
            opening,
            "/templates/opening/name",
            "/templates/opening/languages/en-US",
            "/templates/opening/languages/pt-BR",
            issues,
        );
    }
    if let Some(resume) = &value.resume {
        template_set(
            resume,
            "/templates/resume/name",
            "/templates/resume/languages/en-US",
            "/templates/resume/languages/pt-BR",
            issues,
        );
    }
    if let Some(set) = &value.interview_invitation {
        template_set(
            set,
            "/templates/interview_invitation/name",
            "/templates/interview_invitation/languages/en-US",
            "/templates/interview_invitation/languages/pt-BR",
            issues,
        );
    }
    if let Some(set) = &value.interview_confirmation {
        template_set(
            set,
            "/templates/interview_confirmation/name",
            "/templates/interview_confirmation/languages/en-US",
            "/templates/interview_confirmation/languages/pt-BR",
            issues,
        );
    }
    if let Some(set) = &value.interview_cancelled {
        template_set(
            set,
            "/templates/interview_cancelled/name",
            "/templates/interview_cancelled/languages/en-US",
            "/templates/interview_cancelled/languages/pt-BR",
            issues,
        );
    }
    if let Some(set) = &value.interview_reminder {
        template_set(
            set,
            "/templates/interview_reminder/name",
            "/templates/interview_reminder/languages/en-US",
            "/templates/interview_reminder/languages/pt-BR",
            issues,
        );
    }
}

/// Trims and checks every field of a new account. No issue echoes a value.
pub fn validate_new(input: NewAccountInput) -> Result<ValidNewAccount, Vec<FieldIssue>> {
    let mut issues = Vec::new();
    if !ChannelKind::WITH_ACCOUNT.contains(&input.kind) {
        issues.push(issue(
            "/kind",
            "kind.unsupported",
            "The email channel needs no account.",
        ));
    }
    let kind = input.kind;
    let display = display_name(&input.display_name, &mut issues);
    let sender = sender_id(kind, &input.sender_id, &mut issues);
    let provider = provider_account_id(kind, &input.provider_account_id, &mut issues);
    let access = access_secret(&input.access_secret, &mut issues);
    let webhook = match (&input.webhook_secret, kind) {
        (Some(value), _) => webhook_secret(kind, value, &mut issues),
        (None, ChannelKind::Whatsapp) => {
            issues.push(issue(
                "/webhook_secret",
                "webhook_secret.required",
                "A WhatsApp account needs its app secret to verify webhooks.",
            ));
            None
        }
        (None, _) => None,
    };
    let templates_value = input.templates.unwrap_or_default();
    templates(kind, &templates_value, &mut issues);
    match (display, sender, provider, access) {
        (Some(display_name), Some(sender_id), Some(provider_account_id), Some(access_secret))
            if issues.is_empty() =>
        {
            Ok(ValidNewAccount {
                kind,
                display_name,
                sender_id,
                provider_account_id,
                access_secret,
                webhook_secret: webhook,
                templates: templates_value,
            })
        }
        _ => Err(issues),
    }
}

/// Trims and checks every submitted field of a change to an account of `kind`.
pub fn validate_patch(
    kind: ChannelKind,
    input: AccountPatchInput,
) -> Result<ValidPatch, Vec<FieldIssue>> {
    let mut issues = Vec::new();
    let patch = ValidPatch {
        display_name: input
            .display_name
            .as_deref()
            .and_then(|v| display_name(v, &mut issues)),
        sender_id: input
            .sender_id
            .as_deref()
            .and_then(|v| sender_id(kind, v, &mut issues)),
        provider_account_id: input
            .provider_account_id
            .as_deref()
            .and_then(|v| provider_account_id(kind, v, &mut issues)),
        access_secret: input
            .access_secret
            .as_ref()
            .and_then(|v| access_secret(v, &mut issues)),
        webhook_secret: input
            .webhook_secret
            .as_ref()
            .and_then(|v| webhook_secret(kind, v, &mut issues)),
        templates: input.templates,
    };
    if let Some(value) = &patch.templates {
        templates(kind, value, &mut issues);
    }
    if issues.is_empty() {
        Ok(patch)
    } else {
        Err(issues)
    }
}

/// Why a secret could not be stored or read.
#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    /// `SECRETS_ENCRYPTION_KEYS` is not set: nothing is stored in clear.
    #[error("secret encryption is not configured")]
    NotConfigured,
    #[error(transparent)]
    Encrypt(#[from] EncryptError),
    #[error(transparent)]
    Decrypt(#[from] DecryptError),
    /// The stored bytes decrypt to something that is not text.
    #[error("the stored secret is not text")]
    NotText,
}

/// Encrypts `value` for `organization_id`'s `column`.
pub fn encrypt_secret(
    keys: Option<&SecretKeys>,
    organization_id: OrganizationId,
    column: &'static str,
    value: &Secret<String>,
) -> Result<Vec<u8>, SecretError> {
    let keys = keys.ok_or(SecretError::NotConfigured)?;
    Ok(keys.encrypt(
        value.expose().as_bytes(),
        &secret_context(organization_id, column),
    )?)
}

/// Decrypts a stored secret of `organization_id`'s `column`. A ciphertext copied from another
/// organization's row or another column does not decrypt.
pub fn decrypt_secret(
    keys: Option<&SecretKeys>,
    organization_id: OrganizationId,
    column: &'static str,
    stored: &[u8],
) -> Result<Secret<String>, SecretError> {
    let keys = keys.ok_or(SecretError::NotConfigured)?;
    let plain = keys.decrypt(stored, &secret_context(organization_id, column))?;
    std::str::from_utf8(plain.expose())
        .map(|text| Secret::new(text.to_owned()))
        .map_err(|_| SecretError::NotText)
}

/// The verification token of a WhatsApp account's subscription handshake: 32 random bytes,
/// base64url without padding. Shown once, stored encrypted.
pub fn generate_verify_token() -> Result<Secret<String>, EncryptError> {
    use base64::Engine as _;
    let mut bytes = [0u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| EncryptError)?;
    Ok(Secret::new(
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes),
    ))
}

/// A field of an account that a change names in `messaging.account_updated`: the name, never the
/// value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum AccountField {
    DisplayName,
    SenderId,
    ProviderAccountId,
    AccessSecret,
    WebhookSecret,
    Templates,
}

impl AccountField {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DisplayName => "display_name",
            Self::SenderId => "sender_id",
            Self::ProviderAccountId => "provider_account_id",
            Self::AccessSecret => "access_secret",
            Self::WebhookSecret => "webhook_secret",
            Self::Templates => "templates",
        }
    }

    /// Whether a change to this field changes what a webhook is verified with or where the
    /// account routes (ADR 0018 A2): it advances `verification_revision`.
    pub fn is_verification_material(self) -> bool {
        matches!(
            self,
            Self::SenderId | Self::ProviderAccountId | Self::AccessSecret | Self::WebhookSecret
        )
    }
}

/// What the provider check of ADR 0018 A1 reads: the effective account, the stored values with
/// the change applied. `Debug` leaves the secrets out.
#[derive(Clone)]
pub struct AccountCheck {
    pub kind: ChannelKind,
    pub sender_id: String,
    pub provider_account_id: String,
    pub access_secret: Secret<String>,
    pub templates: Templates,
}

impl fmt::Debug for AccountCheck {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccountCheck")
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

/// The provider's own check of an account, called outside any database lock before the write
/// commits (ADR 0018 A1). S2 registers the WhatsApp validator and S4 the SMS one; `Err` is a
/// `422` with these pointers and nothing changes.
pub trait AccountValidator: Send + Sync {
    fn validate<'a>(
        &'a self,
        check: &'a AccountCheck,
    ) -> BoxFuture<'a, Result<(), Vec<FieldIssue>>>;
}

/// The registered account validators, one per kind. A kind without one is stored without a
/// provider check, until its adapter registers its validator (S2, S4).
#[derive(Clone, Default)]
pub struct AccountValidators {
    whatsapp: Option<Arc<dyn AccountValidator>>,
    sms: Option<Arc<dyn AccountValidator>>,
}

impl fmt::Debug for AccountValidators {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccountValidators")
            .field("whatsapp", &self.whatsapp.is_some())
            .field("sms", &self.sms.is_some())
            .finish()
    }
}

impl AccountValidators {
    pub fn with(mut self, kind: ChannelKind, validator: Arc<dyn AccountValidator>) -> Self {
        match kind {
            ChannelKind::Whatsapp => self.whatsapp = Some(validator),
            ChannelKind::Sms => self.sms = Some(validator),
            ChannelKind::Email => {}
        }
        self
    }

    pub fn get(&self, kind: ChannelKind) -> Option<&Arc<dyn AccountValidator>> {
        match kind {
            ChannelKind::Whatsapp => self.whatsapp.as_ref(),
            ChannelKind::Sms => self.sms.as_ref(),
            ChannelKind::Email => None,
        }
    }
}

/// The fields a change names, in a fixed order, for the audit row and for the revision rule.
pub fn changed_fields(patch: &ValidPatch, current: &CurrentAccount<'_>) -> BTreeSet<AccountField> {
    let mut fields = BTreeSet::new();
    if patch
        .display_name
        .as_deref()
        .is_some_and(|v| v != current.display_name)
    {
        fields.insert(AccountField::DisplayName);
    }
    if patch
        .sender_id
        .as_deref()
        .is_some_and(|v| v != current.sender_id)
    {
        fields.insert(AccountField::SenderId);
    }
    if patch
        .provider_account_id
        .as_deref()
        .is_some_and(|v| v != current.provider_account_id)
    {
        fields.insert(AccountField::ProviderAccountId);
    }
    // A submitted secret counts as a change: the stored one is not compared in clear.
    if patch.access_secret.is_some() {
        fields.insert(AccountField::AccessSecret);
    }
    if patch.webhook_secret.is_some() {
        fields.insert(AccountField::WebhookSecret);
    }
    if patch
        .templates
        .as_ref()
        .is_some_and(|v| v != current.templates)
    {
        fields.insert(AccountField::Templates);
    }
    fields
}

/// The stored, non-secret values a change is compared with.
#[derive(Debug, Clone, Copy)]
pub struct CurrentAccount<'a> {
    pub display_name: &'a str,
    pub sender_id: &'a str,
    pub provider_account_id: &'a str,
    pub templates: &'a Templates,
}

/// Whether a change needs the provider check of ADR 0018 A1: it changes `templates`,
/// `provider_account_id`, `sender_id`, or `access_secret` (spec §7.3).
pub fn needs_provider_check(changed: &BTreeSet<AccountField>) -> bool {
    changed.iter().any(|field| {
        matches!(
            field,
            AccountField::Templates
                | AccountField::ProviderAccountId
                | AccountField::SenderId
                | AccountField::AccessSecret
        )
    })
}

#[cfg(test)]
mod tests;
