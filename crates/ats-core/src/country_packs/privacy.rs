//! Country Pack privacy profiles (consent and privacy spec §6).
//!
//! This module holds what every pack shares: the closed set of consent [`Purpose`]s, the
//! [`PrivacyProfile`] shape and its [`PrivacyProfile::combine`] rule, and the [`Notices`] engine
//! that reads, validates, and hashes a pack's notice templates. The values and the notice texts
//! of each pack live in its own directory (`<id>/mod.rs` and `<id>/notices/`, REL-06).
//!
//! A notice file is named `<kind>.<locale>.md`, where `kind` is `privacy` or a purpose and
//! `locale` is `en-US` or `pt-BR`. It starts with a version header:
//!
//! ```text
//! ---
//! version: 1
//! ---
//! The template, with placeholders such as {organization_name}.
//! ```
//!
//! The notice's SHA-256 covers the template after the header, with its placeholders unfilled and
//! its line endings normalized to `\n`. It is therefore the same for every organization and every
//! build, and each pack pins its hashes in `<id>/notices/hashes.tsv` (a test compares them).

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use sha2::{Digest, Sha256};

use super::PackId;

/// A consent purpose: processing that needs the candidate's own opt-in in every pack (spec §6.1,
/// decision P1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Purpose {
    /// Any AI evaluation, ranking, matching, or summary of the candidate's data.
    AiScoring,
    /// Recording, transcribing, or analysing an interview with AI.
    InterviewRecording,
    /// Keeping the candidate's data after the hiring process ends, for future roles.
    TalentPool,
}

impl Purpose {
    /// Every purpose, in a fixed order.
    pub const ALL: [Purpose; 3] = [
        Purpose::AiScoring,
        Purpose::InterviewRecording,
        Purpose::TalentPool,
    ];

    /// The stable ID: `ai_scoring`, `interview_recording`, or `talent_pool`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AiScoring => "ai_scoring",
            Self::InterviewRecording => "interview_recording",
            Self::TalentPool => "talent_pool",
        }
    }

    /// The purpose with the stable ID `value`, if any.
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|purpose| purpose.as_str() == value)
    }
}

impl fmt::Display for Purpose {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Which notice: the privacy notice or the notice of one purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NoticeKind {
    /// What is processed, why, by whom, for how long, the rights, and the portal address.
    Privacy,
    /// The notice a candidate sees before granting `Purpose`.
    Purpose(Purpose),
}

impl NoticeKind {
    /// Every kind: the privacy notice first, then one per purpose.
    pub const ALL: [NoticeKind; 4] = [
        NoticeKind::Privacy,
        NoticeKind::Purpose(Purpose::AiScoring),
        NoticeKind::Purpose(Purpose::InterviewRecording),
        NoticeKind::Purpose(Purpose::TalentPool),
    ];

    /// The stable ID: `privacy` or the purpose's ID. It is also the notice file's stem.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Privacy => "privacy",
            Self::Purpose(purpose) => purpose.as_str(),
        }
    }

    fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }
}

impl fmt::Display for NoticeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A locale that every notice is written in. `en-US` is the fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum NoticeLocale {
    #[serde(rename = "en-US")]
    EnUs,
    #[serde(rename = "pt-BR")]
    PtBr,
}

impl NoticeLocale {
    /// Every locale, the fallback first.
    pub const ALL: [NoticeLocale; 2] = [NoticeLocale::EnUs, NoticeLocale::PtBr];

    /// The BCP 47 tag: `en-US` or `pt-BR`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EnUs => "en-US",
            Self::PtBr => "pt-BR",
        }
    }

    /// The locale with the exact tag `value`, if any.
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|locale| locale.as_str() == value)
    }
}

impl fmt::Display for NoticeLocale {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A placeholder a notice template may contain, filled at display time. Placeholders are not
/// part of a notice's hash.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Placeholder {
    OrganizationName,
    BusinessUnitName,
    PrivacyContact,
    RetentionDays,
    PortalUrl,
}

impl Placeholder {
    pub const ALL: [Placeholder; 5] = [
        Placeholder::OrganizationName,
        Placeholder::BusinessUnitName,
        Placeholder::PrivacyContact,
        Placeholder::RetentionDays,
        Placeholder::PortalUrl,
    ];

    /// The name between the braces in a template, such as `organization_name`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OrganizationName => "organization_name",
            Self::BusinessUnitName => "business_unit_name",
            Self::PrivacyContact => "privacy_contact",
            Self::RetentionDays => "retention_days",
            Self::PortalUrl => "portal_url",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.as_str() == value)
    }
}

/// The values a notice is filled with when it is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoticeValues {
    pub organization_name: String,
    pub business_unit_name: String,
    pub privacy_contact: String,
    pub retention_days: u32,
    pub portal_url: String,
}

/// One notice in one locale. Its identity is `(pack, kind, version, locale, sha256)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pack: PackId,
    kind: NoticeKind,
    version: u32,
    locale: NoticeLocale,
    template: String,
    sha256: [u8; 32],
}

impl Notice {
    pub fn pack(&self) -> PackId {
        self.pack
    }

    pub fn kind(&self) -> NoticeKind {
        self.kind
    }

    pub fn version(&self) -> u32 {
        self.version
    }

    pub fn locale(&self) -> NoticeLocale {
        self.locale
    }

    /// The template, with its placeholders unfilled.
    pub fn template(&self) -> &str {
        &self.template
    }

    /// The SHA-256 of the template.
    pub fn sha256(&self) -> [u8; 32] {
        self.sha256
    }

    /// The SHA-256 of the template, as 64 lowercase hex characters.
    pub fn sha256_hex(&self) -> String {
        hex::encode(self.sha256)
    }

    /// The text a candidate sees: the template with every placeholder filled.
    pub fn render(&self, values: &NoticeValues) -> String {
        let mut out = String::with_capacity(self.template.len());
        for segment in segments(&self.template) {
            match segment {
                Segment::Text(text) => out.push_str(text),
                Segment::Placeholder(Placeholder::OrganizationName) => {
                    out.push_str(&values.organization_name)
                }
                Segment::Placeholder(Placeholder::BusinessUnitName) => {
                    out.push_str(&values.business_unit_name)
                }
                Segment::Placeholder(Placeholder::PrivacyContact) => {
                    // A controller without a privacy contact points to the portal instead.
                    if values.privacy_contact.is_empty() {
                        out.push_str(&values.portal_url);
                    } else {
                        out.push_str(&values.privacy_contact);
                    }
                }
                Segment::Placeholder(Placeholder::RetentionDays) => {
                    out.push_str(&values.retention_days.to_string())
                }
                Segment::Placeholder(Placeholder::PortalUrl) => out.push_str(&values.portal_url),
            }
        }
        out
    }
}

impl Notice {
    /// The text a phone session shows (ADR 0010 section 5): every line that states a retention
    /// period is replaced by a neutral sentence in the notice's locale, with no day count and no
    /// "only". A phone session knows only the business unit's own profile, which can be shorter
    /// or longer than the period that applies to the person, so the sentence points to the unit's
    /// privacy contact, or to the organization when the unit has none (Board decision of
    /// 2026-12-16), and never gives an empty address. The hash of the notice is the hash of the
    /// template, as for any other session.
    pub fn render_neutral(&self, values: &NoticeValues) -> String {
        let recipient = if values.privacy_contact.is_empty() {
            &values.organization_name
        } else {
            &values.privacy_contact
        };
        let sentence = match self.locale {
            NoticeLocale::EnUs => format!(
                "we keep your data for as long as the law and our retention policy allow. For the period that applies to you, contact {recipient}."
            ),
            NoticeLocale::PtBr => format!(
                "mantemos os seus dados pelo tempo que a lei e a nossa política de retenção permitirem. Para saber o prazo que se aplica a você, fale com {recipient}."
            ),
        };
        let mut lines = Vec::new();
        for line in self.template.split('\n') {
            if segments(line).any(|s| matches!(s, Segment::Placeholder(Placeholder::RetentionDays)))
            {
                // Keep the bold label that opens the line (`**How long:**`).
                let label = line
                    .strip_prefix("**")
                    .and_then(|rest| rest.find("**").map(|end| &line[..end + 4]));
                lines.push(match label {
                    Some(label) => format!("{label} {sentence}"),
                    None => sentence.to_owned(),
                });
            } else {
                lines.push(line.to_owned());
            }
        }
        let neutral = Notice {
            template: lines.join("\n"),
            ..self.clone()
        };
        neutral.render(values)
    }
}

/// The SHA-256 of a notice template: over its bytes with `\r\n` normalized to `\n`, so that a
/// checkout's line endings never change it.
pub fn notice_sha256(template: &str) -> [u8; 32] {
    Sha256::digest(template.replace("\r\n", "\n").as_bytes()).into()
}

/// A pack's notices: the privacy notice and one notice per purpose, each in every locale with
/// one version per kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notices {
    pack: PackId,
    entries: BTreeMap<(NoticeKind, NoticeLocale), Notice>,
}

/// Why a pack's notice files were refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NoticeError {
    #[error("{file}: the file name is not <kind>.<locale>.md")]
    FileName { file: String },
    #[error("{file}: listed twice")]
    Duplicate { file: String },
    #[error("{file}: the header is not \"---\\nversion: <n>\\n---\\n\" with n >= 1")]
    Header { file: String },
    #[error("{file}: the template is empty")]
    Empty { file: String },
    #[error("{file}: unknown or unclosed placeholder {placeholder:?}")]
    Placeholder { file: String, placeholder: String },
    #[error("{kind}.{locale}.md is missing")]
    Missing {
        kind: NoticeKind,
        locale: NoticeLocale,
    },
    #[error("{kind}: the locales have different versions")]
    VersionMismatch { kind: NoticeKind },
}

impl Notices {
    /// Reads a pack's notice files, given as `(file name, contents)`. Every kind must be present
    /// in every locale, with the same version in each locale of a kind.
    pub fn parse(pack: PackId, files: &[(&str, &str)]) -> Result<Self, NoticeError> {
        let mut entries = BTreeMap::new();
        for (file, contents) in files {
            let (kind, locale) = parse_file_name(file).ok_or_else(|| NoticeError::FileName {
                file: (*file).to_owned(),
            })?;
            let (version, template) =
                parse_header(contents).ok_or_else(|| NoticeError::Header {
                    file: (*file).to_owned(),
                })?;
            if template.trim().is_empty() {
                return Err(NoticeError::Empty {
                    file: (*file).to_owned(),
                });
            }
            check_placeholders(template).map_err(|placeholder| NoticeError::Placeholder {
                file: (*file).to_owned(),
                placeholder,
            })?;
            let template = template.replace("\r\n", "\n");
            let notice = Notice {
                pack,
                kind,
                version,
                locale,
                sha256: notice_sha256(&template),
                template,
            };
            if entries.insert((kind, locale), notice).is_some() {
                return Err(NoticeError::Duplicate {
                    file: (*file).to_owned(),
                });
            }
        }
        for kind in NoticeKind::ALL {
            let mut versions = NoticeLocale::ALL.into_iter().map(|locale| {
                entries
                    .get(&(kind, locale))
                    .map(Notice::version)
                    .ok_or(NoticeError::Missing { kind, locale })
            });
            let first = versions.next().expect("at least one locale")?;
            for version in versions {
                if version? != first {
                    return Err(NoticeError::VersionMismatch { kind });
                }
            }
        }
        Ok(Self { pack, entries })
    }

    pub fn pack(&self) -> PackId {
        self.pack
    }

    /// The notice of `kind` in `locale`. Every pack has every kind in every locale.
    pub fn get(&self, kind: NoticeKind, locale: NoticeLocale) -> &Notice {
        &self.entries[&(kind, locale)]
    }

    /// The current version of `kind`.
    pub fn version(&self, kind: NoticeKind) -> u32 {
        self.get(kind, NoticeLocale::EnUs).version
    }

    /// Every notice, by kind and then locale.
    pub fn iter(&self) -> impl Iterator<Item = &Notice> {
        self.entries.values()
    }
}

fn parse_file_name(file: &str) -> Option<(NoticeKind, NoticeLocale)> {
    let stem = file.strip_suffix(".md")?;
    let (kind, locale) = stem.split_once('.')?;
    Some((NoticeKind::parse(kind)?, NoticeLocale::parse(locale)?))
}

/// The version and the template of a notice file.
fn parse_header(contents: &str) -> Option<(u32, &str)> {
    let mut rest = contents;
    let mut line = || {
        let (line, tail) = rest.split_once('\n')?;
        rest = tail;
        Some(line.strip_suffix('\r').unwrap_or(line))
    };
    if line()? != "---" {
        return None;
    }
    let version = line()?.strip_prefix("version: ")?;
    if line()? != "---" {
        return None;
    }
    // Digits only: no sign, no spaces, no leading zero.
    if version.is_empty()
        || version.starts_with('0')
        || !version.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let version = version.parse().ok()?;
    Some((version, rest))
}

enum Segment<'a> {
    Text(&'a str),
    Placeholder(Placeholder),
}

/// Splits a validated template into text and placeholders.
fn segments(template: &str) -> impl Iterator<Item = Segment<'_>> {
    let mut rest = template;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        match rest.find('{') {
            Some(0) => {
                let end = rest.find('}').expect("validated template");
                let placeholder = Placeholder::parse(&rest[1..end]).expect("validated template");
                rest = &rest[end + 1..];
                Some(Segment::Placeholder(placeholder))
            }
            Some(start) => {
                let text = &rest[..start];
                rest = &rest[start..];
                Some(Segment::Text(text))
            }
            None => {
                let text = rest;
                rest = "";
                Some(Segment::Text(text))
            }
        }
    })
}

/// Every `{` opens a known placeholder that a `}` closes, and no `}` stands alone.
fn check_placeholders(template: &str) -> Result<(), String> {
    let mut rest = template;
    loop {
        let open = rest.find('{');
        let close = rest.find('}');
        match (open, close) {
            (None, None) => return Ok(()),
            (Some(open), Some(close)) if open < close => {
                let name = &rest[open + 1..close];
                if Placeholder::parse(name).is_none() {
                    return Err(name.to_owned());
                }
                rest = &rest[close + 1..];
            }
            (Some(open), None) => return Err(rest[open..].chars().take(40).collect()),
            // A `}` before any `{`.
            (_, Some(_)) => return Err("}".to_owned()),
        }
    }
}

/// Response deadlines for each right, in calendar days.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RightsDeadlines {
    pub export: u32,
    pub erasure: u32,
    pub review: u32,
}

/// How long a candidate's data is kept after their last activity, in days: a default, and the
/// bounds a business unit may choose within. Always `min_days <= default_days <= max_days`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetentionRule {
    default_days: u32,
    min_days: u32,
    max_days: u32,
}

impl RetentionRule {
    /// `None` unless `min_days <= default_days <= max_days`.
    pub const fn new(default_days: u32, min_days: u32, max_days: u32) -> Option<Self> {
        if min_days <= default_days && default_days <= max_days {
            Some(Self {
                default_days,
                min_days,
                max_days,
            })
        } else {
            None
        }
    }

    pub fn default_days(self) -> u32 {
        self.default_days
    }

    pub fn min_days(self) -> u32 {
        self.min_days
    }

    pub fn max_days(self) -> u32 {
        self.max_days
    }

    /// `days` moved into the bounds.
    pub fn clamp(self, days: u32) -> u32 {
        days.clamp(self.min_days, self.max_days)
    }
}

/// A Country Pack's privacy rules (spec §6.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivacyProfile {
    /// The pack whose notices the profile carries.
    pub pack: PackId,
    /// The privacy notice and one notice per purpose, versioned, per locale.
    pub notices: &'static Notices,
    /// Export, erasure, and review response deadlines.
    pub response_days: RightsDeadlines,
    /// Default, minimum, and maximum days after last activity.
    pub retention: RetentionRule,
    /// Days after last activity during which records must be kept.
    pub legal_hold_days: u32,
    pub talent_pool_validity_months: u32,
    /// A grant for an older notice version of the purpose is not active.
    pub min_valid_notice_version: BTreeMap<Purpose, u32>,
}

impl PrivacyProfile {
    /// The effective profile of a candidate governed by `business_unit` (the controller's pack)
    /// and `candidate_country` (spec §6.3):
    ///
    /// - response days: the smaller per right;
    /// - legal hold: the larger;
    /// - retention: min is the larger min, max is the smaller max but never below that min, and
    ///   the default is the smaller default clamped into those bounds;
    /// - talent pool validity: the smaller;
    /// - pack, notices, and minimum valid notice versions: the business unit's.
    ///
    /// It is idempotent, commutative except for what follows the notices (the pack, the notices,
    /// and the minimum valid notice versions), and never weaker than either input.
    pub fn combine(business_unit: &Self, candidate_country: &Self) -> Self {
        let (a, b) = (business_unit, candidate_country);
        let min_days = a.retention.min_days.max(b.retention.min_days);
        let max_days = a.retention.max_days.min(b.retention.max_days).max(min_days);
        let default_days = a
            .retention
            .default_days
            .min(b.retention.default_days)
            .clamp(min_days, max_days);
        Self {
            pack: a.pack,
            notices: a.notices,
            response_days: RightsDeadlines {
                export: a.response_days.export.min(b.response_days.export),
                erasure: a.response_days.erasure.min(b.response_days.erasure),
                review: a.response_days.review.min(b.response_days.review),
            },
            retention: RetentionRule {
                default_days,
                min_days,
                max_days,
            },
            legal_hold_days: a.legal_hold_days.max(b.legal_hold_days),
            talent_pool_validity_months: a
                .talent_pool_validity_months
                .min(b.talent_pool_validity_months),
            min_valid_notice_version: a.min_valid_notice_version.clone(),
        }
    }
}

#[cfg(test)]
mod tests;
