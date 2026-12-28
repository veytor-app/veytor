//! Career site settings and revisions (spec §7.3): every write of a document goes through
//! [`insert`], which validates it, stores a new draft, and records it in the audit trail.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::document::{CareerSiteBlock, CareerSiteDocument, DOCUMENT_VERSION};
use super::validate::{Violation, validate};
use crate::db::DbError;
use crate::ids::{BusinessUnitId, CareerSiteRevisionId, UserId};
use crate::jobs::JobLanguage;
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, RevisionKind, Subject, TraceId};
use crate::repo::audit_logs;
use crate::repo::business_units::{self, WriteError};
use crate::repo::career_site_revisions::{self as revisions, NewRevision, StoredRevision};
use crate::tenancy::TenantTx;

/// The history a revision keeps: the parent's and its own prompt.
pub const MAX_HISTORY: usize = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptKind {
    Generate,
    Refine,
}

/// One step of a revision's prompt history.
// No `Debug`: the prompt is staff free text (spec §4).
#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct PromptEntry {
    pub kind: PromptKind,
    pub prompt: String,
    pub author_user_id: Uuid,
    pub at: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RevisionStatus {
    Draft,
    Published,
    Archived,
}

/// A revision with its JSON columns read into their types.
pub struct Revision {
    pub id: CareerSiteRevisionId,
    pub status: RevisionStatus,
    pub parent_revision_id: Option<CareerSiteRevisionId>,
    pub language: JobLanguage,
    pub document: CareerSiteDocument,
    pub prompt_history: Vec<PromptEntry>,
    pub created_by: UserId,
    pub created_at: Timestamp,
    pub published_at: Option<Timestamp>,
}

#[derive(Debug, thiserror::Error)]
#[error("career_site_revisions.{0} holds a value this build does not know")]
struct UnknownValue(&'static str);

fn unknown(column: &'static str) -> DbError {
    DbError::Query(Box::new(UnknownValue(column)))
}

impl TryFrom<StoredRevision> for Revision {
    type Error = DbError;

    fn try_from(row: StoredRevision) -> Result<Self, DbError> {
        Ok(Self {
            id: row.id,
            status: match row.status.as_str() {
                "draft" => RevisionStatus::Draft,
                "published" => RevisionStatus::Published,
                "archived" => RevisionStatus::Archived,
                _ => return Err(unknown("status")),
            },
            parent_revision_id: row.parent_revision_id,
            language: JobLanguage::parse(&row.language).ok_or_else(|| unknown("language"))?,
            // The error of `serde_json` could quote the stored texts, so it is dropped.
            document: serde_json::from_str(&row.document)
                .map_err(|_| unknown("career_site_schema_json"))?,
            prompt_history: serde_json::from_str(&row.prompt_history)
                .map_err(|_| unknown("prompt_history_json"))?,
            created_by: row.created_by,
            created_at: row.created_at,
            published_at: row.published_at,
        })
    }
}

/// Gives every block without an ID a new one.
pub fn assign_block_ids(document: &mut CareerSiteDocument) {
    for block in &mut document.blocks {
        block.id_mut().get_or_insert_with(Uuid::new_v4);
    }
}

impl CareerSiteBlock {
    pub fn id_mut(&mut self) -> &mut Option<Uuid> {
        match self {
            Self::Hero { id, .. }
            | Self::StatsStrip { id, .. }
            | Self::CultureValues { id, .. }
            | Self::BenefitsGrid { id, .. }
            | Self::TeamTestimonials { id, .. }
            | Self::OpenRolesBoard { id, .. }
            | Self::FaqAccordion { id, .. }
            | Self::CtaBanner { id, .. }
            | Self::HiringProcess { id, .. }
            | Self::ProblemSpaces { id, .. }
            | Self::TalentPoolCta { id, .. }
            | Self::WorkModelHighlight { id, .. } => id,
        }
    }
}

/// A new draft, before validation.
pub struct NewDraft {
    pub unit: BusinessUnitId,
    pub parent_revision_id: Option<CareerSiteRevisionId>,
    pub language: JobLanguage,
    pub document: CareerSiteDocument,
    /// The prompt that produced the document; `None` for a manual save.
    pub prompt: Option<(PromptKind, String)>,
    pub author: UserId,
    pub actor: Actor,
    pub trace_id: Option<TraceId>,
    pub at: Timestamp,
}

#[derive(Debug, thiserror::Error)]
pub enum InsertError {
    /// Every violation of the document (spec §6.3).
    #[error("the document is not valid")]
    Invalid(Vec<Violation>),
    /// The unit has no revision with the parent's ID.
    #[error("no such parent revision")]
    ParentNotFound,
    #[error(transparent)]
    Db(#[from] DbError),
}

/// Stores a new draft in the caller's transaction, which the caller commits.
pub async fn insert(tx: &mut TenantTx, mut new: NewDraft) -> Result<Revision, InsertError> {
    validate(&new.document).map_err(InsertError::Invalid)?;
    new.document.version = DOCUMENT_VERSION;
    assign_block_ids(&mut new.document);
    let mut history = match new.parent_revision_id {
        Some(parent) => {
            get(tx, new.unit, parent)
                .await?
                .ok_or(InsertError::ParentNotFound)?
                .prompt_history
        }
        None => Vec::new(),
    };
    let kind = match new.prompt {
        Some((kind, prompt)) => {
            history.push(PromptEntry {
                kind,
                prompt,
                author_user_id: new.author.as_uuid(),
                at: new.at.to_string(),
            });
            match kind {
                PromptKind::Generate => RevisionKind::Generate,
                PromptKind::Refine => RevisionKind::Refine,
            }
        }
        None => RevisionKind::Manual,
    };
    history.drain(..history.len().saturating_sub(MAX_HISTORY));

    let id = CareerSiteRevisionId::new();
    let json = |value: serde_json::Result<String>| {
        value.expect("a document and its history always serialize")
    };
    revisions::insert(
        tx,
        new.unit,
        &NewRevision {
            id,
            parent_revision_id: new.parent_revision_id,
            language: new.language.as_str(),
            document: &json(serde_json::to_string(&new.document)),
            prompt_history: &json(serde_json::to_string(&history)),
            created_by: new.author,
            created_at: new.at,
        },
    )
    .await?;
    audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(new.unit),
            actor: new.actor,
            subject: Subject::BusinessUnit(new.unit),
            event: AuditEvent::CareerSiteRevisionCreated {
                revision_id: id,
                kind,
            },
            trace_id: new.trace_id,
            occurred_at: new.at,
        },
    )
    .await?;
    Ok(get(tx, new.unit, id).await?.ok_or_else(|| unknown("id"))?)
}

/// One revision of the unit.
pub async fn get(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: CareerSiteRevisionId,
) -> Result<Option<Revision>, DbError> {
    revisions::get(tx, unit, id)
        .await?
        .map(Revision::try_from)
        .transpose()
}

/// A revision of the history list, with its own prompt.
pub struct ListedRevision {
    pub revision: Revision,
    pub prompt: Option<String>,
}

pub struct RevisionPage {
    pub items: Vec<ListedRevision>,
    /// Where the next page starts; `None` on the last page.
    pub next: Option<(Timestamp, CareerSiteRevisionId)>,
}

/// The unit's revisions, newest first. The documents are read but the histories are not.
pub async fn list(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    after: Option<(Timestamp, CareerSiteRevisionId)>,
    limit: u32,
) -> Result<RevisionPage, DbError> {
    let mut rows = revisions::list(tx, unit, after, limit + 1).await?;
    let more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    let next = rows
        .last()
        .filter(|_| more)
        .map(|(row, _)| (row.created_at, row.id));
    let items = rows
        .into_iter()
        .map(|(row, prompt)| {
            Ok(ListedRevision {
                revision: row.try_into()?,
                prompt,
            })
        })
        .collect::<Result<_, DbError>>()?;
    Ok(RevisionPage { items, next })
}

pub struct Settings {
    pub career_site_slug: Option<String>,
    pub published_revision_id: Option<CareerSiteRevisionId>,
    pub latest_revision_id: Option<CareerSiteRevisionId>,
}

pub async fn settings(tx: &mut TenantTx, unit: BusinessUnitId) -> Result<Settings, DbError> {
    let career_site_slug = business_units::career_site_slug(tx, unit).await?;
    let published_revision_id = revisions::published_id(tx, unit).await?;
    let (latest_revision_id, _) = revisions::latest_and_ever_published(tx, unit).await?;
    Ok(Settings {
        career_site_slug,
        published_revision_id,
        latest_revision_id,
    })
}

/// `[a-z0-9-]`, 3 to 63 characters, no `-` at either end, and not `jobs` (spec §5.2).
pub fn is_valid_slug(slug: &str) -> bool {
    (3..=63).contains(&slug.len())
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !slug.starts_with('-')
        && !slug.ends_with('-')
        && slug != "jobs"
}

#[derive(Debug, thiserror::Error)]
pub enum SlugError {
    #[error("not a career site slug")]
    Invalid,
    #[error("no such business unit")]
    UnitNotFound,
    /// The slug is fixed after the first publish.
    #[error("the slug cannot change after the first publish")]
    Fixed,
    #[error("the career site slug is taken")]
    Taken,
    #[error(transparent)]
    Db(#[from] DbError),
}

/// Sets the unit's slug. The unit's row lock orders it against a publish.
pub async fn set_slug(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    slug: &str,
) -> Result<(), SlugError> {
    if !is_valid_slug(slug) {
        return Err(SlugError::Invalid);
    }
    business_units::get_for_update(tx, unit)
        .await?
        .ok_or(SlugError::UnitNotFound)?;
    if business_units::career_site_slug(tx, unit).await?.as_deref() == Some(slug) {
        return Ok(());
    }
    if revisions::latest_and_ever_published(tx, unit).await?.1 {
        return Err(SlugError::Fixed);
    }
    business_units::set_career_site_slug(tx, unit, slug)
        .await
        .map_err(|err| match err {
            WriteError::SlugTaken => SlugError::Taken,
            WriteError::Database(err) => SlugError::Db(err),
            WriteError::NameTaken => SlugError::Db(unknown("career_site_slug")),
        })
}
