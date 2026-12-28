//! Reading candidate data for an AI feature (consent and privacy spec §7.2; ADR 0004 §2).
//!
//! Every function here takes a [`ConsentProof`] of the transaction it reads in and returns a
//! [`CandidateAiInput`], whose text has no public accessor: the only way it reaches a provider is
//! [`crate::ai::LlmGateway::complete_for_candidate`], with the ticket of the same candidate. The
//! functions that read candidate data for a staff screen are separate ([`crate::repo::candidates`])
//! and return ordinary types; their values never go to [`crate::ai::LlmGateway::complete`].

use std::collections::HashMap;

use std::fmt;

use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::ai::{Label, ProvenImage};
use crate::db::DbError;
use crate::fit::explain::{paged_text, requirements_text};
use crate::ids::{CandidateId, OrganizationId};
use crate::jobs::Criterion;
use crate::privacy::guard::{ConsentError, ConsentProof};
use crate::repo;
use crate::resumes::profile::normalize_name;
use crate::resumes::{PageSpan, ParsedProfile};
use crate::tenancy::TenantTx;

/// Candidate data read for one AI call. `Debug` shows the label and the length only.
#[derive(Clone, PartialEq, Eq)]
pub struct CandidateAiInput {
    organization_id: OrganizationId,
    candidate_id: CandidateId,
    label: Label,
    text: String,
}

impl fmt::Debug for CandidateAiInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CandidateAiInput")
            .field("candidate_id", &self.candidate_id)
            .field("label", &self.label.as_str())
            .field("chars", &self.text.chars().count())
            .finish()
    }
}

impl CandidateAiInput {
    pub fn organization_id(&self) -> OrganizationId {
        self.organization_id
    }

    /// The candidate it was read for.
    pub fn candidate_id(&self) -> CandidateId {
        self.candidate_id
    }

    pub fn label(&self) -> Label {
        self.label
    }

    /// The text, for the gateway and the input digest only.
    pub(crate) fn text(&self) -> &str {
        &self.text
    }
}

/// The candidate's profile from their record: name and country of residence, as the `profile`
/// input. Later epics add the resume and the application answers, each through a function here.
pub async fn profile(
    tx: &mut TenantTx,
    proof: &ConsentProof,
) -> Result<CandidateAiInput, ConsentError> {
    proof.check(tx)?;
    let candidate = repo::candidates::get(tx, proof.business_unit_id(), proof.candidate_id())
        .await?
        .ok_or(ConsentError::NotFound)?;
    let fields = candidate
        .fields()
        .ok_or(ConsentError::CandidateAnonymized)?;
    let country = fields
        .country
        .map_or_else(|| "unknown".to_owned(), |c| c.as_str().to_owned());
    Ok(CandidateAiInput {
        organization_id: proof.organization_id(),
        candidate_id: proof.candidate_id(),
        label: Label::new("profile").expect("a valid label"),
        text: format!(
            "Name: {}\nCountry of residence: {country}",
            fields.full_name
        ),
    })
}

/// The visible text of one of the candidate's parses, as the `untrusted_candidate_data` input.
/// Hidden text is not in it.
pub async fn resume_text(
    tx: &mut TenantTx,
    proof: &ConsentProof,
    parse: Uuid,
) -> Result<CandidateAiInput, ConsentError> {
    proof.check(tx)?;
    let text: Option<String> = sqlx::query_scalar(&repo::tenant_sql(
        "SELECT source_text FROM resume_parses
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
           AND id = $4",
    ))
    .bind(proof.organization_id().as_uuid())
    .bind(proof.business_unit_id().as_uuid())
    .bind(proof.candidate_id().as_uuid())
    .bind(parse)
    .fetch_optional(tx.conn())
    .await
    .map_err(DbError::from)?
    .flatten();
    Ok(CandidateAiInput {
        organization_id: proof.organization_id(),
        candidate_id: proof.candidate_id(),
        label: Label::new("untrusted_candidate_data").expect("a valid label"),
        text: text.ok_or(ConsentError::NotFound)?,
    })
}

/// The sanitized profile text of the candidate's latest parse ([`crate::talent::sanitize`]), as
/// the input of its talent pool embedding. The caller read that parse in `proof`'s transaction.
pub(crate) fn talent_profile(
    tx: &mut TenantTx,
    proof: &ConsentProof,
    text: &str,
) -> Result<CandidateAiInput, ConsentError> {
    proof.check(tx)?;
    Ok(CandidateAiInput {
        organization_id: proof.organization_id(),
        candidate_id: proof.candidate_id(),
        label: Label::new("untrusted_candidate_data").expect("a valid label"),
        text: text.to_owned(),
    })
}

/// The visible text of one of the candidate's parses with a `[page N]` line before each page, for
/// an explanation. The text of an OCR parse is AI output, so it is read only under the proof's
/// grant (resume parsing spec §4): any other is `NotFound`.
pub async fn resume_pages(
    tx: &mut TenantTx,
    proof: &ConsentProof,
    parse: Uuid,
) -> Result<CandidateAiInput, ConsentError> {
    proof.check(tx)?;
    let row: Option<(Option<String>, Option<String>)> = sqlx::query_as(&repo::tenant_sql(
        "SELECT source_text, page_map::text FROM resume_parses
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
           AND id = $4 AND (extractor <> 'vision_ocr' OR consent_grant_id = $5)",
    ))
    .bind(proof.organization_id().as_uuid())
    .bind(proof.business_unit_id().as_uuid())
    .bind(proof.candidate_id().as_uuid())
    .bind(parse)
    .bind(proof.consent_id().as_uuid())
    .fetch_optional(tx.conn())
    .await
    .map_err(DbError::from)?;
    let Some((Some(source), page_map)) = row else {
        return Err(ConsentError::NotFound);
    };
    let page_map: Vec<PageSpan> = page_map
        .map(|map| serde_json::from_str(&map))
        .transpose()
        .map_err(|err| DbError::Query(Box::new(err)))?
        .unwrap_or_default();
    Ok(CandidateAiInput {
        organization_id: proof.organization_id(),
        candidate_id: proof.candidate_id(),
        label: Label::new("untrusted_candidate_data").expect("a valid label"),
        text: paged_text(&source, &page_map),
    })
}

/// The job an explanation compares the resume with, as the `job_requirements` input. It holds no
/// candidate data; it is bound to the proof so that it travels with the call that does.
pub fn job_requirements(
    proof: &ConsentProof,
    title: &str,
    description: &str,
    criteria: &[Criterion],
) -> CandidateAiInput {
    CandidateAiInput {
        organization_id: proof.organization_id(),
        candidate_id: proof.candidate_id(),
        label: Label::new("job_requirements").expect("a valid label"),
        text: requirements_text(title, description, criteria),
    }
}

/// The image document of one of the candidate's resumes, to be sanitized into the call's image
/// input ([`crate::ai::ProvenImage::sanitize`]).
pub async fn resume_image(
    tx: &mut TenantTx,
    proof: &ConsentProof,
    document: Uuid,
) -> Result<ProvenImage, ConsentError> {
    proof.check(tx)?;
    let object_key: Option<String> = sqlx::query_scalar(&repo::tenant_sql(
        "SELECT object_key FROM candidate_documents
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
           AND id = $4",
    ))
    .bind(proof.organization_id().as_uuid())
    .bind(proof.business_unit_id().as_uuid())
    .bind(proof.candidate_id().as_uuid())
    .bind(document)
    .fetch_optional(tx.conn())
    .await
    .map_err(DbError::from)?;
    Ok(ProvenImage {
        organization_id: proof.organization_id(),
        candidate_id: proof.candidate_id(),
        consent_id: proof.consent_id(),
        document_id: document,
        object_key: object_key.ok_or(ConsentError::NotFound)?,
    })
}

/// One skill of a parse, ready to embed.
#[derive(Debug, Clone)]
pub struct SkillInput {
    /// The skill's position in the profile.
    pub index: usize,
    /// SHA-256 of the normalized name: a stored vector is reused only while it is equal.
    pub text_digest: [u8; 32],
    pub input: CandidateAiInput,
}

/// The skills of one of the candidate's parses, each name normalized (resume parsing spec §6.6).
/// A name that normalizes to nothing is left out. Only a profile stored under the proof's grant
/// is read (§4): any other is `NotFound`.
pub async fn skill_names(
    tx: &mut TenantTx,
    proof: &ConsentProof,
    parse: Uuid,
) -> Result<Vec<SkillInput>, ConsentError> {
    skill_names_many(tx, &[(proof, parse)])
        .await?
        .remove(&parse)
        .ok_or(ConsentError::NotFound)
}

/// [`skill_names`] of many parses in one statement, by parse. Each parse is read under its own
/// proof; one with no profile stored under that proof's grant is left out.
pub(crate) async fn skill_names_many(
    tx: &mut TenantTx,
    parses: &[(&ConsentProof, Uuid)],
) -> Result<HashMap<Uuid, Vec<SkillInput>>, ConsentError> {
    let mut units = Vec::with_capacity(parses.len());
    let mut candidates = Vec::with_capacity(parses.len());
    let mut ids = Vec::with_capacity(parses.len());
    let mut grants = Vec::with_capacity(parses.len());
    let mut proofs: HashMap<Uuid, &ConsentProof> = HashMap::new();
    for &(proof, parse) in parses {
        proof.check(tx)?;
        units.push(proof.business_unit_id().as_uuid());
        candidates.push(proof.candidate_id().as_uuid());
        ids.push(parse);
        grants.push(proof.consent_id().as_uuid());
        proofs.insert(parse, proof);
    }
    let rows: Vec<(Uuid, Option<String>)> = sqlx::query_as(&repo::tenant_sql(
        "SELECT p.id, p.parsed_profile_json::text
         FROM unnest($2::uuid[], $3::uuid[], $4::uuid[], $5::uuid[])
           AS wanted(unit, candidate, parse, grant_id)
         JOIN resume_parses p ON p.business_unit_id = wanted.unit
           AND p.candidate_id = wanted.candidate AND p.id = wanted.parse
           AND p.consent_grant_id = wanted.grant_id
         WHERE /*tenant*/p.organization_id = $1",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(&units)
    .bind(&candidates)
    .bind(&ids)
    .bind(&grants)
    .fetch_all(tx.conn())
    .await
    .map_err(DbError::from)?;
    let mut found = HashMap::new();
    for (parse, profile) in rows {
        let (Some(profile), Some(proof)) = (profile, proofs.get(&parse)) else {
            continue;
        };
        found.insert(parse, skills_of(proof, &profile)?);
    }
    Ok(found)
}

fn skills_of(proof: &ConsentProof, profile: &str) -> Result<Vec<SkillInput>, ConsentError> {
    let profile: ParsedProfile =
        serde_json::from_str(profile).map_err(|err| DbError::Query(Box::new(err)))?;
    Ok(profile
        .skills
        .iter()
        .enumerate()
        .filter_map(|(index, skill)| {
            let text = normalize_name(&skill.name);
            (!text.is_empty()).then(|| SkillInput {
                index,
                text_digest: Sha256::digest(text.as_bytes()).into(),
                input: CandidateAiInput {
                    organization_id: proof.organization_id(),
                    candidate_id: proof.candidate_id(),
                    label: Label::new("untrusted_candidate_data").expect("a valid label"),
                    text,
                },
            })
        })
        .collect())
}
