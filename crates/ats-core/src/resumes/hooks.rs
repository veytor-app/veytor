//! Which documents may be read by an AI call, and the hooks that create and re-run parses
//! (resume matching spec §§5.1a, 6.1 step 1, 7.11). Every function works in the caller's
//! transaction and calls no provider.

use jiff::Timestamp;
use sqlx::Row;
use uuid::Uuid;

use crate::candidates::identity::DigestKeys;
use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId};
use crate::queue::{EvaluateFitInput, ParseResumeInput, PurgeAiDerivedInput, ResumeQueue};
use crate::repo;
use crate::repo::candidates::Candidate;
use crate::repo::tenant_sql;
use crate::tenancy::TenantTx;

use super::Extractor;
use super::location::under_current_key;

/// The version of the extraction rules and of the extraction prompt (§5.1).
pub const PARSER_VERSION: &str = "rp1";

/// An accepted resume of the candidate; a Fast Apply one only once its submission is confirmed.
const DOCUMENTS: &str = "\
SELECT d.id, d.channel, d.sender_key_digest, d.content_kind, d.object_key,
       (extract(epoch FROM d.created_at) * 1000000)::bigint AS created_at,
       s.contact_key_kind, s.contact_key_digest
FROM candidate_documents d
LEFT JOIN application_submissions s
  ON s.organization_id = d.organization_id AND s.business_unit_id = d.business_unit_id
  AND s.document_id = d.id
WHERE /*tenant*/d.organization_id = $1 AND d.business_unit_id = $2 AND d.candidate_id = $3
  AND d.kind = 'resume' AND d.review_status = 'accepted'
  AND (d.channel <> 'fast_apply' OR s.confirmed_at IS NOT NULL)
ORDER BY d.created_at, d.id";

const INSERT: &str = "\
INSERT INTO resume_parses (id, organization_id, business_unit_id, candidate_id, document_id,
    status, extractor, parser_version, received_on, created_at)
VALUES ($4, $1, $2, $3, $5, 'pending', $6, $7,
    (to_timestamp($8::float8 / 1000000) AT TIME ZONE 'UTC')::date,
    to_timestamp($9::float8 / 1000000))";

const HAS_DATA: &str = "\
SELECT EXISTS (SELECT 1 FROM candidate_documents
               WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2
                 AND candidate_id = $3 AND kind = 'resume')
    OR EXISTS (SELECT 1 FROM resume_parses
               WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3)
    OR EXISTS (SELECT 1 FROM candidate_skill_embeddings
               WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3)
    OR EXISTS (SELECT 1 FROM application_fit_evaluations
               WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3)";

/// The parses of the candidate in the statuses a job still has to run.
const PARSES: &str = "\
SELECT id, document_id, status FROM resume_parses
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
ORDER BY created_at, id";

/// The candidate's applications to an open job.
const OPEN_APPLICATIONS: &str = "\
SELECT a.id FROM applications a
JOIN jobs j
  ON j.organization_id = a.organization_id AND j.business_unit_id = a.business_unit_id
  AND j.id = a.job_id
WHERE /*tenant*/a.organization_id = $1 AND a.business_unit_id = $2 AND a.candidate_id = $3
  AND j.status = 'open'
ORDER BY a.id";

/// A document an AI call may read now.
pub struct EligibleDocument {
    pub id: Uuid,
    pub content_kind: String,
    pub object_key: String,
    pub created_at: Timestamp,
}

/// The candidate's eligible documents under the keys `candidate` holds now. A document that came
/// under an address the candidate no longer holds is left out.
pub async fn eligible_documents(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    candidate: &Candidate,
) -> Result<Vec<EligibleDocument>, DbError> {
    if candidate.is_anonymized() {
        return Ok(Vec::new());
    }
    let organization = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(DOCUMENTS))
        .bind(organization.as_uuid())
        .bind(candidate.business_unit_id.as_uuid())
        .bind(candidate.id.as_uuid())
        .fetch_all(tx.conn())
        .await?;
    let mut eligible = Vec::new();
    for row in rows {
        if under_current_key(
            keys,
            organization,
            candidate.email.as_deref(),
            candidate.phone.as_deref(),
            &row,
        )? {
            eligible.push(EligibleDocument {
                id: row.try_get("id")?,
                content_kind: row.try_get("content_kind")?,
                object_key: row.try_get("object_key")?,
                created_at: repo::from_micros(row.try_get("created_at")?),
            });
        }
    }
    Ok(eligible)
}

/// Whether the candidate holds a resume or anything derived from one. Without either, a key change
/// has nothing to parse or purge, so it needs no queue.
pub async fn has_resume_data(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(&tenant_sql(HAS_DATA))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .fetch_one(tx.conn())
        .await?)
}

/// What a re-parse request did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reparse {
    /// The new `pending` parse.
    Created(Uuid),
    /// A parse of the document is already `pending`.
    Pending,
    /// The newest parse of the document already waits for consent: nothing was inserted.
    Waiting(Uuid),
    /// The document may not be read by an AI call now, or nothing can read it yet.
    NotEligible,
}

/// What [`Hooks::repair_parses`] did.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct RepairedParses {
    pub inserted: u64,
    pub requeued: u64,
}

/// What the hooks need besides the transaction.
#[derive(Clone, Copy)]
pub struct Hooks<'a> {
    pub keys: &'a DigestKeys,
    pub queue: &'a dyn ResumeQueue,
}

struct Stored {
    id: Uuid,
    document: Uuid,
    status: String,
}

impl Hooks<'_> {
    /// Inserts the `pending` parse of a document that became eligible and enqueues its job
    /// (§6.1 step 1). A document that is not eligible, or already has a parse, changes nothing.
    /// The caller holds the candidate's row.
    pub async fn document_eligible(
        &self,
        tx: &mut TenantTx,
        unit: BusinessUnitId,
        candidate: CandidateId,
        document: Uuid,
        now: Timestamp,
    ) -> Result<(), DbError> {
        let Some(row) = repo::candidates::get(tx, unit, candidate).await? else {
            return Ok(());
        };
        let parses = parses(tx, unit, candidate).await?;
        if parses.iter().any(|parse| parse.document == document) {
            // Already read: an application that just got this document is scored from it.
            return self.evaluate_applications(tx, unit, candidate).await;
        }
        let eligible = eligible_documents(tx, self.keys, &row).await?;
        match eligible.iter().find(|found| found.id == document) {
            Some(found) => self.insert(tx, unit, candidate, found, now).await.map(drop),
            None => Ok(()),
        }
    }

    /// Inserts the `pending` parse of every eligible document that has none, and enqueues its
    /// job. A `pending` parse of an eligible document whose job ended without finishing it gets
    /// a new job. The caller holds the candidate's row.
    pub(crate) async fn repair_parses(
        &self,
        tx: &mut TenantTx,
        candidate: &Candidate,
        now: Timestamp,
    ) -> Result<RepairedParses, DbError> {
        let (unit, id) = (candidate.business_unit_id, candidate.id);
        let parses = parses(tx, unit, id).await?;
        let mut repaired = RepairedParses::default();
        for document in eligible_documents(tx, self.keys, candidate).await? {
            let mut parsed = false;
            for parse in parses.iter().filter(|parse| parse.document == document.id) {
                parsed = true;
                if parse.status != "pending" {
                    continue;
                }
                let input = parse_input(tx, unit, id, parse.id);
                if !self.queue.parse_is_live(tx.conn(), &input).await? {
                    self.queue.parse(tx.conn(), &input).await?;
                    repaired.requeued += 1;
                }
            }
            if !parsed {
                let inserted = self.insert(tx, unit, id, &document, now).await?;
                repaired.inserted += u64::from(inserted.is_some());
            }
        }
        Ok(repaired)
    }

    /// A staff member's request to parse a document again (§7.1): a new `pending` parse and its
    /// job. A newest parse that waits for consent is returned instead, without a job: a grant
    /// or a key change runs it. The caller holds the candidate's row.
    pub async fn reparse(
        &self,
        tx: &mut TenantTx,
        unit: BusinessUnitId,
        candidate: CandidateId,
        document: Uuid,
        now: Timestamp,
    ) -> Result<Reparse, DbError> {
        let Some(row) = repo::candidates::get(tx, unit, candidate).await? else {
            return Ok(Reparse::NotEligible);
        };
        let eligible = eligible_documents(tx, self.keys, &row).await?;
        let Some(found) = eligible.iter().find(|found| found.id == document) else {
            return Ok(Reparse::NotEligible);
        };
        let parses = parses(tx, unit, candidate).await?;
        let of_document = || parses.iter().filter(|parse| parse.document == document);
        if of_document().any(|parse| parse.status == "pending") {
            return Ok(Reparse::Pending);
        }
        if let Some(newest) = of_document().next_back()
            && newest.status == "awaiting_consent"
        {
            return Ok(Reparse::Waiting(newest.id));
        }
        Ok(self
            .insert(tx, unit, candidate, found, now)
            .await?
            .map_or(Reparse::NotEligible, Reparse::Created))
    }

    /// The key-change hook (§7.11): called by every transaction that sets, changes or clears the
    /// candidate's email or phone, under the candidate lock. Inserts the missing parses of the
    /// documents eligible after the change and re-runs their unfinished ones, one per document.
    /// A correction can withdraw a screening grant in the same transaction, so the purge is
    /// enqueued too; it is bound to grants and changes nothing while the grant stands.
    pub async fn key_changed(
        &self,
        tx: &mut TenantTx,
        unit: BusinessUnitId,
        candidate: CandidateId,
        now: Timestamp,
    ) -> Result<(), DbError> {
        let Some(row) = repo::candidates::get(tx, unit, candidate).await? else {
            return Ok(());
        };
        let parses = parses(tx, unit, candidate).await?;
        for document in eligible_documents(tx, self.keys, &row).await? {
            if !parses.iter().any(|parse| parse.document == document.id) {
                self.insert(tx, unit, candidate, &document, now).await?;
            } else if let Some(parse) = run_of(&parses, document.id)
                && matches!(parse.status.as_str(), "pending" | "awaiting_consent")
            {
                self.enqueue(tx, unit, candidate, parse.id).await?;
            }
        }
        // The documents that are eligible changed, and the talent profile is built from them.
        crate::talent::enqueue_refresh(tx, unit, candidate).await?;
        self.evaluate_applications(tx, unit, candidate).await?;
        self.purge(tx, unit, candidate).await
    }

    /// A grant of `ai_scoring` (§7.11): runs the waiting parse of each eligible document, and
    /// purges what an earlier grant stored.
    pub async fn consent_granted(
        &self,
        tx: &mut TenantTx,
        unit: BusinessUnitId,
        candidate: CandidateId,
    ) -> Result<(), DbError> {
        let Some(row) = repo::candidates::get(tx, unit, candidate).await? else {
            return Ok(());
        };
        let parses = parses(tx, unit, candidate).await?;
        let eligible = eligible_documents(tx, self.keys, &row).await?;
        // One per document, so it is paid for once however many of its parses wait.
        for document in eligible {
            if let Some(parse) = run_of(&parses, document.id)
                && parse.status == "awaiting_consent"
            {
                self.enqueue(tx, unit, candidate, parse.id).await?;
            }
        }
        self.evaluate_applications(tx, unit, candidate).await?;
        self.purge(tx, unit, candidate).await
    }

    /// A withdrawal of `ai_scoring` (§7.11): enqueues the purge and tells every open board to
    /// refetch the candidate's cards, which no longer have a score (pipeline spec §7.10). The
    /// caller holds the candidate's row.
    pub async fn consent_withdrawn(
        &self,
        tx: &mut TenantTx,
        unit: BusinessUnitId,
        candidate: CandidateId,
    ) -> Result<(), DbError> {
        self.purge(tx, unit, candidate).await?;
        crate::pipeline::events::record_candidates_changed(tx, unit, candidate).await
    }

    /// Enqueues the purge of what is bound to a grant no longer active.
    pub(crate) async fn purge(
        &self,
        tx: &mut TenantTx,
        unit: BusinessUnitId,
        candidate: CandidateId,
    ) -> Result<(), DbError> {
        let input = PurgeAiDerivedInput {
            organization_id: tx.organization_id().as_uuid(),
            business_unit_id: unit.as_uuid(),
            candidate_id: candidate.as_uuid(),
        };
        self.queue.purge(tx.conn(), &input).await
    }

    /// Runs again what the purge reset, `reset` being the reset parses, one per document. A
    /// waiting parse that this purge did not reset is queued already, by the grant or by the job
    /// that reset it, or waits for a key change.
    pub(crate) async fn purged(
        &self,
        tx: &mut TenantTx,
        holder: &Candidate,
        reset: &[Uuid],
    ) -> Result<(), DbError> {
        let (unit, candidate) = (holder.business_unit_id, holder.id);
        let parses = parses(tx, unit, candidate).await?;
        for document in eligible_documents(tx, self.keys, holder).await? {
            if let Some(parse) = run_of(&parses, document.id)
                && parse.status == "awaiting_consent"
                && reset.contains(&parse.id)
            {
                self.enqueue(tx, unit, candidate, parse.id).await?;
            }
        }
        Ok(())
    }

    /// Enqueues the evaluation of every application of the candidate whose job is open (§7.6).
    /// The job itself ends at once for a score that is current.
    pub async fn evaluate_applications(
        &self,
        tx: &mut TenantTx,
        unit: BusinessUnitId,
        candidate: CandidateId,
    ) -> Result<(), DbError> {
        let organization = tx.organization_id().as_uuid();
        let applications: Vec<Uuid> = sqlx::query_scalar(&tenant_sql(OPEN_APPLICATIONS))
            .bind(organization)
            .bind(unit.as_uuid())
            .bind(candidate.as_uuid())
            .fetch_all(tx.conn())
            .await?;
        for application_id in applications {
            let input = EvaluateFitInput {
                organization_id: organization,
                business_unit_id: unit.as_uuid(),
                application_id,
                in_bulk: false,
            };
            self.queue.evaluate_fit(tx.conn(), &input).await?;
        }
        Ok(())
    }

    pub(crate) async fn enqueue(
        &self,
        tx: &mut TenantTx,
        unit: BusinessUnitId,
        candidate: CandidateId,
        parse: Uuid,
    ) -> Result<(), DbError> {
        let input = parse_input(tx, unit, candidate, parse);
        self.queue.parse(tx.conn(), &input).await
    }

    async fn insert(
        &self,
        tx: &mut TenantTx,
        unit: BusinessUnitId,
        candidate: CandidateId,
        document: &EligibleDocument,
        now: Timestamp,
    ) -> Result<Option<Uuid>, DbError> {
        let extractor = match document.content_kind.as_str() {
            "pdf" => Extractor::PdfText,
            "docx" => Extractor::DocxText,
            _ => Extractor::VisionOcr,
        };
        let id = Uuid::new_v4();
        sqlx::query(INSERT)
            .bind(tx.organization_id().as_uuid())
            .bind(unit.as_uuid())
            .bind(candidate.as_uuid())
            .bind(id)
            .bind(document.id)
            .bind(extractor.as_str())
            .bind(PARSER_VERSION)
            .bind(document.created_at.as_microsecond() as f64)
            .bind(now.as_microsecond() as f64)
            .execute(tx.conn())
            .await?;
        self.enqueue(tx, unit, candidate, id).await?;
        Ok(Some(id))
    }
}

/// The one parse of `document` that a grant, a key change or a purge may run: the newest that
/// has not failed. `parses` is ordered oldest first.
fn run_of(parses: &[Stored], document: Uuid) -> Option<&Stored> {
    parses
        .iter()
        .rfind(|parse| parse.document == document && parse.status != "failed")
}

fn parse_input(
    tx: &TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    parse: Uuid,
) -> ParseResumeInput {
    ParseResumeInput {
        organization_id: tx.organization_id().as_uuid(),
        business_unit_id: unit.as_uuid(),
        candidate_id: candidate.as_uuid(),
        parse_id: parse,
    }
}

async fn parses(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<Vec<Stored>, DbError> {
    sqlx::query(&tenant_sql(PARSES))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .fetch_all(tx.conn())
        .await?
        .into_iter()
        .map(|row| {
            Ok(Stored {
                id: row.try_get("id")?,
                document: row.try_get("document_id")?,
                status: row.try_get("status")?,
            })
        })
        .collect()
}

/// Whether `digest` (SHA-256) is that of any candidate document or parsed source text of the
/// transaction's organization.
pub async fn digest_known(tx: &mut TenantTx, digest: &[u8; 32]) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(&tenant_sql(
        "SELECT EXISTS (SELECT 1 FROM candidate_documents
                        WHERE /*tenant*/organization_id = $1 AND content_sha256 = $2)
             OR EXISTS (SELECT 1 FROM resume_parses
                        WHERE /*tenant*/organization_id = $1 AND source_text_sha256 = $2)",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(&digest[..])
    .fetch_one(tx.conn())
    .await?)
}
