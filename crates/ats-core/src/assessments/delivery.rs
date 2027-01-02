//! Invitation delivery (ADR 0008 §2). Each database step reacquires the candidate
//! before the submission. The provider call happens between committed transactions.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, types::Json};
use uuid::Uuid;

use super::{
    credential::AssessmentLinkKey,
    paging::{Cursor, Pace, Pass},
    runner::recipient_digest,
};
use crate::{
    country_packs::{CountryCode, CountryPackRegistry},
    db::DbError,
    email::{
        EmailBackend, EmailError, EmailSender, EmailSettings, IdempotencyKey, Mailbox,
        OutboundEmail,
    },
    ids::{AssessmentSubmissionId, BusinessUnitId, CandidateId, OrganizationId},
    privacy::audit::{Actor, AssessmentAction, AuditEvent, NewAuditEntry, Subject},
    queue::AssessmentInvitation,
    repo::{self, tenant_sql},
    tenancy::{TenantScope, TenantTx},
};

const CLAIM_LENGTH: Duration = Duration::from_secs(120);
const SEND_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_ATTEMPTS: i32 = 5;

/// The account identity comes from trusted provisioning. Construct the sender from
/// the same settings used to bind the route, so handoff never resolves a mutable alias.
pub struct Route {
    binding: String,
    domain: String,
    sender: Arc<dyn EmailSender>,
}

impl Route {
    pub fn new(account: &str, settings: &EmailSettings) -> Result<Self, EmailError> {
        if account.is_empty() {
            return Err(EmailError::NotConfigured);
        }
        // Assessment invitations expose only the routing address, even when the
        // installation uses a branded display name for other messages.
        let mut settings = settings.clone();
        settings.from = Mailbox::new(settings.from.address())?;
        let endpoint = match &settings.backend {
            EmailBackend::Smtp(smtp) => format!("smtp:{}:{}:{:?}", smtp.host, smtp.port, smtp.tls),
            EmailBackend::Resend(api) => format!("resend:{}", api.base_url),
        };
        Ok(Self {
            binding: binding(account, settings.from.address(), &endpoint),
            domain: settings.from.domain().to_owned(),
            sender: settings.sender()?,
        })
    }
}

fn binding(account: &str, sender: &str, endpoint: &str) -> String {
    let mut hash = Sha256::new();
    for field in [account, sender, endpoint] {
        hash.update((field.len() as u64).to_be_bytes());
        hash.update(field.as_bytes());
    }
    hex::encode(hash.finalize())
}

#[cfg(feature = "test-support")]
impl Route {
    pub fn for_test(account: &str, from: &str, sender: Arc<dyn EmailSender>) -> Self {
        let mailbox = Mailbox::new(from).expect("test sender");
        Self {
            binding: binding(account, from, "recording"),
            domain: mailbox.domain().to_owned(),
            sender,
        }
    }
}

#[derive(Clone, Copy)]
pub struct Delivery<'a> {
    pub pool: &'a PgPool,
    pub key: Option<&'a AssessmentLinkKey>,
    pub origin: &'a str,
    pub route: &'a Route,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Parked,
    Stale,
    Sent,
    Retry,
    Failed,
}

#[derive(Serialize, Deserialize)]
struct Frozen {
    // A legacy retry has no binding and must be replaced by a staff resend.
    #[serde(default)]
    request_digest: Option<String>,
    route: String,
    recipient: String,
    subject: String,
    body: String,
    origin: String,
    message_id: String,
    date: String,
}

pub struct Claim {
    job: AssessmentInvitation,
    token: Uuid,
    frozen: Frozen,
    started: Instant,
}

impl Claim {
    pub fn message_id(&self) -> &str {
        &self.frozen.message_id
    }
}

#[derive(sqlx::FromRow)]
struct State {
    attempts: i32,
    claim_token: Option<Uuid>,
    live: bool,
    eligible: bool,
    recipient_email_sha256: Option<String>,
    frozen_delivery: Option<Json<Frozen>>,
}

struct Locked {
    tx: TenantTx,
    unit: BusinessUnitId,
    candidate: repo::candidates::Candidate,
    state: State,
}

async fn lock(pool: &PgPool, job: AssessmentInvitation) -> Result<Option<Locked>, DbError> {
    let scope = TenantScope::new(OrganizationId::from_uuid(job.organization_id));
    let mut tx = TenantTx::begin_guarded(pool, &scope, Duration::from_secs(10)).await?;
    const LOOKUP: &str = "SELECT business_unit_id, candidate_id FROM assessment_submissions
        WHERE /*tenant*/organization_id = $1 AND id = $2";
    let Some((unit, candidate)) = sqlx::query_as::<_, (Uuid, Uuid)>(&tenant_sql(LOOKUP))
        .bind(job.organization_id)
        .bind(job.submission_id)
        .fetch_optional(tx.conn())
        .await?
    else {
        return Ok(None);
    };
    let unit = BusinessUnitId::from_uuid(unit);
    let Some(candidate) =
        repo::candidates::get_for_share(&mut tx, unit, CandidateId::from_uuid(candidate)).await?
    else {
        return Ok(None);
    };
    const LOCK: &str = "WITH locked AS MATERIALIZED (
            SELECT attempts, claim_token, frozen_delivery, recipient_email_sha256,
                claimed_until, results_erased_at, status, expires_at, deadline_at
            FROM assessment_submissions
            WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
                AND id = $4 AND signing_generation = $5 AND link_version = $6
                AND invitation_email IN ('pending','sending') FOR UPDATE
        )
        SELECT attempts, claim_token, frozen_delivery, recipient_email_sha256,
            coalesce(claimed_until > clock_timestamp(), false) AS live,
            (results_erased_at IS NULL AND (
                (status = 'invited' AND expires_at > clock_timestamp()) OR
                (status = 'started' AND deadline_at >= clock_timestamp())
            )) AS eligible
        FROM locked";
    let state = sqlx::query_as::<_, State>(&tenant_sql(LOCK))
        .bind(job.organization_id)
        .bind(unit.as_uuid())
        .bind(candidate.id.as_uuid())
        .bind(job.submission_id)
        .bind(job.signing_generation)
        .bind(job.link_version)
        .fetch_optional(tx.conn())
        .await?;
    Ok(state.map(|state| Locked {
        tx,
        unit,
        candidate,
        state,
    }))
}

impl Locked {
    fn eligible(&self) -> bool {
        !self.candidate.is_anonymized() && self.state.eligible
    }

    fn recipient_matches(&self) -> bool {
        self.candidate.email.as_deref().is_some_and(|email| {
            self.state.recipient_email_sha256.as_ref() == Some(&recipient_digest(email))
        })
    }

    async fn end(mut self, job: AssessmentInvitation, status: &str) -> Result<(), DbError> {
        const END: &str = "UPDATE assessment_submissions SET invitation_email = $7,
            claim_token = NULL, claimed_until = NULL, updated_at = clock_timestamp(),
            frozen_delivery = CASE WHEN $7 = 'pending' THEN frozen_delivery END
            WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
                AND id = $4 AND signing_generation = $5 AND link_version = $6";
        sqlx::query(&tenant_sql(END))
            .bind(job.organization_id)
            .bind(self.unit.as_uuid())
            .bind(self.candidate.id.as_uuid())
            .bind(job.submission_id)
            .bind(job.signing_generation)
            .bind(job.link_version)
            .bind(status)
            .execute(self.tx.conn())
            .await?;
        if status == "sent" {
            let at = repo::messaging_sessions::database_now(&mut self.tx).await?;
            repo::audit_logs::append(
                &mut self.tx,
                &NewAuditEntry {
                    business_unit_id: Some(self.unit),
                    actor: Actor::System,
                    subject: Subject::Candidate(self.candidate.id),
                    event: AuditEvent::Assessment {
                        action: AssessmentAction::InvitationEmailSent,
                        submission: AssessmentSubmissionId::from_uuid(job.submission_id),
                    },
                    trace_id: None,
                    occurred_at: at,
                },
            )
            .await?;
        }
        self.tx.commit().await
    }
}

impl Delivery<'_> {
    /// One pass from the oldest due row.
    pub async fn recover(
        &self,
        organization: OrganizationId,
        queue: &dyn crate::queue::AssessmentQueue,
    ) -> Result<usize, DbError> {
        self.recover_from(organization, queue, Pace::default(), &mut None)
            .await
    }

    /// Reoffer work whose task is missing or exhausted, least recently changed first,
    /// from where `cursor` stopped. The claim fence handles concurrent sweeps.
    /// Terminal deliveries are scrubbed even with no task.
    pub async fn recover_from(
        &self,
        organization: OrganizationId,
        queue: &dyn crate::queue::AssessmentQueue,
        pace: Pace,
        cursor: &mut Cursor,
    ) -> Result<usize, DbError> {
        let scope = TenantScope::new(organization);
        const DUE: &str = "SELECT id, signing_generation, link_version,
            (extract(epoch FROM updated_at)*1000000)::bigint FROM assessment_submissions
            WHERE /*tenant*/organization_id = $1 AND invitation_email IN ('pending','sending')
            AND (status NOT IN ('invited','started') OR results_erased_at IS NOT NULL
                 OR (status = 'invited' AND expires_at <= clock_timestamp())
                 OR (status = 'started' AND deadline_at < clock_timestamp())
                 OR (updated_at <= clock_timestamp() - interval '15 minutes'
                    AND (invitation_email = 'pending' OR claimed_until <= clock_timestamp())))
            AND ($2::bigint IS NULL
                 OR ((extract(epoch FROM updated_at)*1000000)::bigint, id) > ($2, $3::uuid))
            ORDER BY updated_at, id LIMIT $4";
        let mut pass = Pass::new(cursor, pace);
        let mut count = 0;
        let mut failed = false;
        'pages: loop {
            let (at, id) = pass.after();
            let mut tx =
                TenantTx::begin_guarded(self.pool, &scope, Duration::from_secs(10)).await?;
            let due: Vec<(Uuid, i64, i32, i64)> = sqlx::query_as(&tenant_sql(DUE))
                .bind(organization.as_uuid())
                .bind(at)
                .bind(id)
                .bind(pass.limit())
                .fetch_all(tx.conn())
                .await?;
            tx.commit().await?;
            let read = due.len();
            for (submission_id, signing_generation, link_version, at) in due {
                if pass.spent() {
                    break 'pages;
                }
                pass.advance(at, submission_id);
                let job = AssessmentInvitation {
                    organization_id: organization.as_uuid(),
                    submission_id,
                    signing_generation,
                    link_version,
                };
                // One row that fails must not keep the later ones waiting on every
                // sweep. A row that is locked now is taken by a later pass.
                match self.recover_one(job, queue).await {
                    Ok(requeued) => count += usize::from(requeued),
                    Err(DbError::LockTimeout) => {}
                    Err(_) => failed = true,
                }
            }
            if !pass.turn(read) {
                break;
            }
        }
        if failed {
            return Err(DbError::Query("assessment recovery needs retry".into()));
        }
        Ok(count)
    }

    async fn recover_one(
        &self,
        job: AssessmentInvitation,
        queue: &dyn crate::queue::AssessmentQueue,
    ) -> Result<bool, DbError> {
        let Some(mut locked) = lock(self.pool, job).await? else {
            return Ok(false);
        };
        if !locked.eligible() || (!locked.state.live && locked.state.attempts >= MAX_ATTEMPTS) {
            locked.end(job, "failed").await?;
            return Ok(false);
        }
        if !locked.recipient_matches() {
            locked.end(job, "recipient_changed").await?;
            return Ok(false);
        }
        if self.key.is_none() || locked.state.live {
            return Ok(false);
        }
        let available = queue.recovery_eligible(locked.tx.conn(), job).await?;
        if available {
            queue.invite(locked.tx.conn(), job).await?;
        }
        locked.tx.commit().await?;
        Ok(available)
    }

    pub async fn deliver(&self, job: AssessmentInvitation) -> Result<Outcome, DbError> {
        if self.key.is_none() {
            return Ok(Outcome::Parked);
        }
        match self.claim(job).await? {
            Some(claim) => self.handoff(claim).await,
            None => Ok(Outcome::Stale),
        }
    }

    /// A claim can only be obtained for the exact queued issuance. Retries reuse
    /// the original inputs even when the candidate's locale or the defaults change.
    pub async fn claim(&self, job: AssessmentInvitation) -> Result<Option<Claim>, DbError> {
        let Some(key) = self.key else {
            return Ok(None);
        };
        if job.signing_generation != 1 {
            return Ok(None);
        }
        let Some(mut locked) = lock(self.pool, job).await? else {
            return Ok(None);
        };
        if !locked.eligible() {
            locked.end(job, "failed").await?;
            return Ok(None);
        }
        if !locked.recipient_matches() {
            locked.end(job, "recipient_changed").await?;
            return Ok(None);
        }
        if locked.state.live {
            return Ok(None);
        }
        if locked.state.attempts >= MAX_ATTEMPTS {
            locked.end(job, "failed").await?;
            return Ok(None);
        }
        let mut frozen = match locked.state.frozen_delivery.take() {
            Some(frozen) => frozen.0,
            None => {
                let country = repo::business_units::country_code(&mut locked.tx, locked.unit)
                    .await?
                    .and_then(|code| CountryCode::parse(&code))
                    .ok_or_else(|| DbError::Query("invalid assessment unit country".into()))?;
                let template = CountryPackRegistry::for_country(country)
                    .assessment_invitation(locked.candidate.locale);
                let (subject, body) = template
                    .split_once('\n')
                    .ok_or_else(|| DbError::Query("invalid assessment invitation".into()))?;
                Frozen {
                    request_digest: None,
                    route: self.route.binding.clone(),
                    recipient: locked
                        .candidate
                        .email
                        .clone()
                        .expect("recipient verified under lock"),
                    subject: subject.to_owned(),
                    body: body.trim().to_owned(),
                    origin: self.origin.to_owned(),
                    date: repo::messaging_sessions::database_now(&mut locked.tx)
                        .await?
                        .to_string(),
                    message_id: format!("{}@{}", Uuid::new_v4(), self.route.domain),
                }
            }
        };
        if frozen.request_digest.is_none() && locked.state.attempts == 0 {
            frozen.request_digest = Some(frozen.digest(job, key)?);
        }
        let token = Uuid::new_v4();
        let started = Instant::now();
        const CLAIM: &str = "UPDATE assessment_submissions SET invitation_email = 'sending',
            attempts = attempts + 1, claim_token = $7,
            claimed_until = clock_timestamp() + $8::bigint * interval '1 second',
            frozen_delivery = $9, updated_at = clock_timestamp()
            WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
                AND id = $4 AND signing_generation = $5 AND link_version = $6
                AND attempts < 5 AND (invitation_email = 'pending' OR
                    (invitation_email = 'sending' AND claimed_until <= clock_timestamp()))";
        let result = sqlx::query(&tenant_sql(CLAIM))
            .bind(job.organization_id)
            .bind(locked.unit.as_uuid())
            .bind(locked.candidate.id.as_uuid())
            .bind(job.submission_id)
            .bind(job.signing_generation)
            .bind(job.link_version)
            .bind(token)
            .bind(CLAIM_LENGTH.as_secs() as i64)
            .bind(Json(&frozen))
            .execute(locked.tx.conn())
            .await?;
        locked.tx.commit().await?;
        Ok((result.rows_affected() == 1).then_some(Claim {
            job,
            token,
            frozen,
            started,
        }))
    }

    async fn guard(&self, claim: &Claim) -> Result<Option<Locked>, DbError> {
        let Some(locked) = lock(self.pool, claim.job).await? else {
            return Ok(None);
        };
        if !locked.state.live || locked.state.claim_token != Some(claim.token) {
            return Ok(None);
        }
        if !locked.eligible() {
            locked.end(claim.job, "failed").await?;
            return Ok(None);
        }
        if !locked.recipient_matches() {
            locked.end(claim.job, "recipient_changed").await?;
            return Ok(None);
        }
        Ok(Some(locked))
    }

    pub async fn handoff(&self, claim: Claim) -> Result<Outcome, DbError> {
        let Some(key) = self.key else {
            return Ok(Outcome::Parked);
        };
        let Some(locked) = self.guard(&claim).await? else {
            return Ok(Outcome::Stale);
        };
        if claim.frozen.request_digest.as_deref() != Some(&claim.frozen.digest(claim.job, key)?) {
            locked.end(claim.job, "failed").await?;
            return Ok(Outcome::Failed);
        }
        locked.tx.commit().await?;
        if claim.started.elapsed() + SEND_TIMEOUT >= CLAIM_LENGTH {
            return Ok(Outcome::Stale);
        }
        let message = self.message(&claim, key);
        let sent = match message {
            Ok(email) => tokio::time::timeout(SEND_TIMEOUT, self.route.sender.send(email))
                .await
                .is_ok_and(|result| result.is_ok()),
            Err(_) => false,
        };
        let Some(locked) = self.guard(&claim).await? else {
            return Ok(Outcome::Stale);
        };
        let (status, outcome) = if sent {
            ("sent", Outcome::Sent)
        } else if locked.state.attempts == MAX_ATTEMPTS {
            ("failed", Outcome::Failed)
        } else {
            ("pending", Outcome::Retry)
        };
        locked.end(claim.job, status).await?;
        Ok(outcome)
    }

    fn message(&self, claim: &Claim, key: &AssessmentLinkKey) -> Result<OutboundEmail, EmailError> {
        let frozen = &claim.frozen;
        if frozen.route != self.route.binding || frozen.origin != self.origin {
            return Err(EmailError::NotConfigured);
        }
        let job = claim.job;
        let identity = format!(
            "assessment-invitation:{}:{}:{}",
            job.submission_id, job.signing_generation, job.link_version
        );
        let idempotency = IdempotencyKey::new(&hex::encode(Sha256::digest(identity)))?;
        let date = frozen
            .date
            .parse::<Timestamp>()
            .map_err(|_| EmailError::InvalidHeader)?;
        Ok(OutboundEmail::new(
            vec![Mailbox::new(&frozen.recipient)?],
            &frozen.subject,
            frozen.render(job, key),
            idempotency,
        )?
        .with_message_id(&frozen.message_id)?
        .with_frozen_date(date)
        .with_provider_only_key()
        .without_delivery_id_logs())
    }
}

impl Frozen {
    fn render(&self, job: AssessmentInvitation, key: &AssessmentLinkKey) -> String {
        let token = key.issue(job.submission_id, job.link_version);
        let link = format!(
            "{}/assessments/open#token={token}",
            self.origin.trim_end_matches('/')
        );
        self.body.replace("{link}", &link)
    }

    fn digest(
        &self,
        job: AssessmentInvitation,
        key: &AssessmentLinkKey,
    ) -> Result<String, DbError> {
        let request = serde_json::to_vec(&(
            job,
            &self.route,
            &self.recipient,
            &self.subject,
            self.render(job, key),
            &self.date,
            &self.message_id,
        ))
        .map_err(|error| DbError::Query(Box::new(error)))?;
        Ok(hex::encode(Sha256::digest(request)))
    }
}
