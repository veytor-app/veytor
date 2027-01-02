//! The versioned candidate export (consent and privacy spec §7.5).

use ats_core::auth::permissions::OrgPermission;
use ats_core::extensions::license::{EnterpriseFeature, EnterpriseModule};
use ats_core::ids::{CandidateId, OrganizationId};
use ats_core::offers;
use ats_core::portal::PortalAccess;
use ats_core::privacy::ExportAudience;
use ats_core::privacy::audit::{Actor, TraceId};
use ats_core::privacy::export::{self, Caller, Export, ExportError, ExportFor};
use ats_core::privacy::registry::{CandidateRef, ExportContext, PrivacyError};
use ats_core::repo;
use ats_core::scheduling::booking::{
    ConfirmationChannel, InvitationChannel, ReminderChannel, ReminderOffset,
    ScheduledEventCancelReason, ScheduledEventStatus, SchedulingLinkCancelReason,
    SchedulingLinkStatus,
};
use ats_core::storage::{ConfiguredStore, ObjectStore};
use ats_core::tenancy::TenantTx;
use axum::Extension;
use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::http::header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::response::{IntoResponse, Response};
use futures_util::stream::{self, StreamExt as _};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::error::Error;
use tokio::sync::{AcquireError, OwnedSemaphorePermit};

use utoipa::ToSchema;

use crate::app::AppState;
use crate::auth::AuthContext;
use crate::auth::csrf::cross_site_read;
use crate::auth::portal::{PortalContext, PortalSession};
use crate::auth::scope::BusinessUnitScope;
use crate::error::{ApiError, FieldError, ProblemDetails};
use crate::renamed;
use crate::request_id::RequestId;
use crate::resume_matching_contract::{
    ExplanationItem, FitTierName, ParsedProfile, ResumeWarning, SenderAuthentication,
};
use crate::routes::ai_audit_logs::WeightsBody;
use crate::routes::auth::trace_id;
use crate::routes::portal::PortalController;
use crate::routes::team::path_id;
use uuid::Uuid;

use crate::talent_pool_contract::{DesiredPay, RediscoverySuggestionStatus};

/// The schema of the document assembled by the registered candidate data providers.
#[derive(ToSchema)]
pub struct CandidateExport {
    /// Always `talvoro.candidate-export`.
    pub format: String,
    pub version: u32,
    #[schema(format = "date-time")]
    pub generated_at: String,
    pub controller: PortalController,
    pub candidate: ExportCandidate,
    pub consents: Vec<ExportConsent>,
    pub ai_evaluations: Vec<ExportEvaluation>,
    pub requests: Vec<ExportRequest>,
    pub files: Vec<ExportFile>,
    pub applications: Vec<ExportApplication>,
    pub scorecards: ScorecardExport,
    /// The offers sent to the candidate's current contact.
    pub offers: Vec<ExportOffer>,
    pub offers_status: ExportOffersStatus,
    /// Present only when `offers_status` is `partial`.
    #[schema(nullable = false)]
    pub offers_note: Option<String>,
    pub screenings: Vec<ExportScreening>,
    pub resume_parses: Vec<ExportResumeParse>,
    pub inbound_email_receipts: Vec<ExportInboundEmail>,
    /// The match scores of the candidate's applications.
    pub application_fit_evaluations: Vec<ExportFitEvaluation>,
    /// The explanations of those match scores.
    pub fit_explanations: Vec<ExportFitExplanation>,
    pub talent_pool: ExportTalentPool,
    pub application_submissions: Vec<ExportSubmission>,
    /// The rows of uploaded files, still kept, that name the candidate.
    pub import_rows: Vec<ExportImportRow>,
    /// The scheduling links sent to the candidate, with their interviews.
    pub interviews: Vec<ExportInterviewLink>,
    /// Recorded interviews, with speaker roles and no original labels or storage paths.
    pub recorded_interviews: Vec<ExportRecordedInterview>,
    /// The candidate's own entries in suspected spam clusters.
    pub spam_clusters: Vec<ExportSpamEntry>,
    /// `complete`, or `partial` when `omitted` or `offers_status` says that something was left out.
    pub status: String,
    pub omitted: Vec<ExportOmission>,
}

#[derive(ToSchema)]
pub struct ExportRecordedInterview {
    #[schema(value_type = String, format = "uuid")]
    pub id: uuid::Uuid,
    pub kind: ats_core::interviews::InterviewKind,
    pub status: ats_core::interviews::InterviewStatus,
    #[schema(format = "date-time")]
    pub created_at: String,
    #[schema(required = true, format = "date-time")]
    pub completed_at: Option<String>,
    #[schema(required = true)]
    pub transcript: Option<Vec<ats_core::interviews::Segment>>,
    #[schema(required = true)]
    pub recording: Option<ExportInterviewRecording>,
    pub attempts: Vec<ExportInterviewAttempt>,
    #[schema(required = true)]
    pub synthesis: Option<ExportInterviewSynthesis>,
}

#[derive(ToSchema)]
pub struct ExportInterviewSynthesis {
    #[schema(value_type = String, format = "uuid")]
    pub id: uuid::Uuid,
    pub status: ats_core::interviews::synthesis::SynthesisStatus,
    /// Omitted when the reader cannot see the draft. Null when it has no items yet.
    pub items: Option<Vec<ats_core::interviews::synthesis::Item>>,
}

#[derive(ToSchema)]
pub struct ExportInterviewRecording {
    /// Only in a portal export. Available for an hour after completion.
    pub url: Option<String>,
    pub content_type: String,
    pub size_bytes: u64,
    #[schema(required = true)]
    pub duration_ms: Option<u32>,
    pub sha256: String,
}

#[derive(ToSchema)]
pub struct ExportInterviewAttempt {
    pub mode: String,
    pub number: u16,
    pub status: String,
    #[schema(format = "date-time")]
    pub started_at: String,
    #[schema(required = true, format = "date-time")]
    pub ended_at: Option<String>,
}

/// One of the candidate's applications in a suspected spam cluster.
#[derive(ToSchema)]
pub struct ExportSpamEntry {
    pub job_title: String,
    pub status: ats_core::spam::model::ClusterStatus,
    pub reasons: Vec<ats_core::spam::model::ClusterReason>,
    /// What the review decided about the application. Null before a review.
    #[schema(required = true)]
    pub outcome: Option<ats_core::spam::model::MemberOutcome>,
    #[schema(format = "date-time")]
    pub added_at: String,
}

/// One row of an import that has not yet deleted its file content.
#[derive(ToSchema)]
pub struct ExportImportRow {
    #[schema(value_type = String, format = "uuid")]
    pub import_id: uuid::Uuid,
    pub line: u64,
    /// The mapped values. A tax ID is shown by its kind only.
    pub values: Value,
}

/// One scheduling link and the interviews booked through it.
#[derive(ToSchema)]
pub struct ExportInterviewLink {
    pub job_title: String,
    /// Null after erasure.
    #[schema(required = true)]
    pub title: Option<String>,
    pub duration_minutes: u16,
    pub status: SchedulingLinkStatus,
    #[schema(required = true)]
    pub cancelled_by: Option<SchedulingLinkCancelReason>,
    pub invitation_channel: InvitationChannel,
    #[schema(format = "date-time")]
    pub created_at: String,
    pub events: Vec<ExportInterview>,
}

#[derive(ToSchema)]
pub struct ExportInterview {
    #[schema(format = "date-time")]
    pub starts_at: String,
    #[schema(format = "date-time")]
    pub ends_at: String,
    /// The zone the candidate chose.
    #[schema(required = true)]
    pub time_zone: Option<String>,
    /// The interviewer's display name.
    pub interviewer: String,
    pub status: ScheduledEventStatus,
    #[schema(required = true)]
    pub cancelled_by: Option<ScheduledEventCancelReason>,
    pub reminder_channel: ReminderChannel,
    #[schema(required = true)]
    pub confirmation_channel: Option<ConfirmationChannel>,
    #[schema(format = "date-time")]
    pub booked_at: String,
    #[schema(required = true, format = "date-time")]
    pub cancelled_at: Option<String>,
    pub reminders_sent: Vec<ExportReminder>,
}

#[derive(ToSchema)]
pub struct ExportReminder {
    pub offset: ReminderOffset,
    pub channel: ReminderChannel,
    #[schema(required = true, format = "date-time")]
    pub sent_at: Option<String>,
}

/// The candidate's job preferences, and whether they are in the talent pool.
#[derive(ToSchema)]
pub struct ExportTalentPool {
    /// Both consents that the pool needs are active.
    pub in_talent_pool: bool,
    #[schema(required = true)]
    pub desired_pay: Option<DesiredPay>,
    pub desired_contract_types: Vec<String>,
    /// The jobs that rediscovery suggested the candidate for.
    pub rediscovery_suggestions: Vec<ExportRediscoverySuggestion>,
}

#[derive(ToSchema)]
pub struct ExportRediscoverySuggestion {
    #[schema(value_type = String, format = "uuid")]
    pub job_id: Uuid,
    /// Null in the candidate's own export unless the job is open.
    #[schema(required = true)]
    pub job_title: Option<String>,
    pub status: RediscoverySuggestionStatus,
    pub rank: u32,
    #[schema(format = "date-time")]
    pub created_at: String,
    #[schema(required = true, format = "date-time")]
    pub decided_at: Option<String>,
    /// Why the candidate was suggested, with no recruiter text and no distance. Null once the
    /// consent it was made under ended.
    #[schema(required = true)]
    pub justification: Option<Value>,
}

#[derive(ToSchema)]
pub struct ExportOffer {
    #[schema(required = true)]
    pub letter: Option<String>,
    /// The terms as they were submitted for approval.
    #[schema(required = true)]
    pub terms: Option<Value>,
    #[schema(required = true, format = "date-time")]
    pub sent_at: Option<String>,
}

/// `partial` when an offer sent to an earlier contact is withheld.
#[derive(ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExportOffersStatus {
    Complete,
    Partial,
}

/// One reading of a resume the candidate's record holds.
#[derive(ToSchema)]
pub struct ExportResumeParse {
    /// `pending`, `awaiting_consent`, `succeeded`, or `failed`.
    pub status: String,
    #[schema(format = "date")]
    pub received_on: String,
    /// Null without the active consent it was read under.
    #[schema(required = true)]
    pub profile: Option<ParsedProfile>,
    pub warnings: Vec<ResumeWarning>,
    pub hidden_text_removed: u32,
}

/// One mailed-in message stored for the candidate.
#[derive(ToSchema)]
pub struct ExportInboundEmail {
    #[schema(format = "uuid")]
    pub id: String,
    /// The job the message's address was for.
    #[schema(required = true, format = "uuid")]
    pub job_id: Option<String>,
    /// Whether this message created the candidate.
    pub candidate_created: bool,
    #[schema(format = "date-time")]
    pub created_at: String,
    /// What the mail relay reported; null when a person or another key posted the message.
    #[schema(required = true)]
    pub sender_authentication: Option<SenderAuthentication>,
    #[schema(value_type = Vec<String>)]
    pub document_ids: Vec<uuid::Uuid>,
}

/// The stored match score of one application. Similarities and factors are per mille.
#[derive(ToSchema)]
pub struct ExportFitEvaluation {
    #[schema(format = "uuid")]
    pub application_id: String,
    #[schema(format = "uuid")]
    pub job_id: String,
    pub score_100: u8,
    pub tier: FitTierName,
    pub overall_skill_sim: u16,
    pub recent_skill_sim: u16,
    /// Null when the job has no seniority level.
    #[schema(required = true)]
    pub seniority_fit: Option<u16>,
    pub criteria: Vec<ExportFitCriterion>,
    #[schema(format = "date-time")]
    pub evaluated_at: String,
}

/// The stored explanation of one application's match score.
#[derive(ToSchema)]
pub struct ExportFitExplanation {
    #[schema(format = "uuid")]
    pub application_id: String,
    pub items: Vec<ExplanationItem>,
    /// Claimed quotes that were not found in their source.
    pub downgraded_count: u32,
    #[schema(format = "date-time")]
    pub generated_at: String,
}

#[derive(ToSchema)]
pub struct ExportFitCriterion {
    #[schema(format = "uuid")]
    pub criterion_id: String,
    #[schema(required = true)]
    pub name: Option<String>,
    pub similarity: u16,
    /// Null when the profile has no skill.
    #[schema(required = true)]
    pub best_skill: Option<String>,
    #[schema(required = true)]
    pub best_recent_skill: Option<String>,
    #[schema(required = true)]
    pub months_since_used: Option<u16>,
    pub recency_factor: u16,
}

/// One screening session. An unverified recipient's entry has no `ai_review`, `questions`, or
/// `messages`.
#[derive(ToSchema)]
pub struct ExportScreening {
    pub job_title: String,
    pub channel: String,
    pub status: String,
    #[schema(format = "date-time")]
    pub started_at: String,
    #[schema(required = true, format = "date-time")]
    pub ended_at: Option<String>,
    pub recipient_unverified: bool,
    #[schema(nullable = false)]
    pub ai_review: Option<String>,
    #[schema(nullable = false)]
    pub questions: Option<Vec<ExportScreeningQuestion>>,
    pub overall_score: Option<i32>,
    pub overall_score_sender_unverified: Option<bool>,
    #[schema(nullable = false)]
    pub messages: Option<Vec<ExportScreeningMessage>>,
}

#[derive(ToSchema)]
pub struct ExportScreeningQuestion {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub text: String,
    pub criteria: Vec<crate::screening_contract::ScreeningSessionCriterion>,
    pub follow_up: Option<String>,
    #[schema(required = true)]
    pub score: Option<crate::screening_contract::ScreeningScore>,
}

#[derive(ToSchema)]
pub struct ExportScreeningMessage {
    /// Present on inbound text and confirmed audio messages.
    #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
    pub id: Option<Uuid>,
    #[schema(nullable = false)]
    pub audio: Option<ExportScreeningAudio>,
    pub direction: String,
    pub role: String,
    pub turn: i32,
    pub content_kind: String,
    #[schema(required = true)]
    pub body: Option<String>,
    #[schema(required = true)]
    pub transcript: Option<String>,
    /// The provider template sent in place of a text.
    #[schema(required = true)]
    pub template: Option<Value>,
    #[schema(format = "date-time")]
    pub at: String,
    /// An SMS sender is not authenticated by the channel.
    pub sender_unverified: bool,
}

/// Staff receive the recording's metadata without a bearer link.
#[derive(ToSchema)]
pub struct ExportScreeningAudio {
    pub seconds: i64,
    pub bytes: i32,
    pub sha256: String,
    #[schema(required = true)]
    pub link: Option<ExportAudioLink>,
}

#[derive(ToSchema)]
pub struct ExportAudioLink {
    pub url: String,
    #[schema(format = "date-time")]
    pub expires_at: String,
}

/// One application the candidate sent through a public form and confirmed.
#[derive(ToSchema)]
pub struct ExportSubmission {
    pub reference: String,
    /// Null for a talent pool submission.
    #[schema(required = true)]
    pub job_title: Option<String>,
    #[schema(format = "date-time")]
    pub created_at: String,
    #[schema(format = "date-time")]
    pub confirmed_at: String,
    /// `email_link` or `phone_code`.
    pub confirmed_via: String,
    pub submitted_contact: ExportSubmittedContact,
    pub answers: Vec<ExportAnswer>,
    pub privacy_notice: ExportNoticeIdentity,
    /// Purposes the person ticked on the form and the confirmation granted.
    pub purposes: Vec<String>,
}

#[derive(ToSchema)]
pub struct ExportSubmittedContact {
    pub full_name: String,
    pub email: Option<String>,
    pub phone: Option<String>,
    pub linkedin_url: Option<String>,
    pub country_code: Option<String>,
}

#[derive(ToSchema)]
pub struct ExportAnswer {
    pub question: String,
    /// `yes` or `no`.
    pub answer: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ExportOmission {
    /// `application_submissions`, `candidate_documents`, `resume_parses`,
    /// `application_fit_evaluations`, `ai_audit_entries` or `privacy_requests`.
    pub section: String,
    pub count: u64,
    /// `confirmed_under_previous_address`.
    pub reason: String,
}

/// Submitted content is projected for its authenticated export audience.
#[derive(ToSchema)]
pub struct ScorecardExport {
    pub submissions: Vec<ScorecardExportItem>,
    pub omitted_stages: Vec<ScorecardOmission>,
}

#[derive(serde::Serialize, ToSchema)]
#[serde(untagged)]
pub enum ScorecardExportItem {
    Staff(ats_core::scorecards::VisibleSubmission),
    Candidate(ats_core::scorecards::ExportedSubmission),
}

#[derive(ToSchema)]
pub struct ScorecardOmission {
    #[schema(format = "uuid")]
    pub stage_id: String,
    pub reason: String,
}

#[derive(ToSchema)]
pub struct ExportApplication {
    pub job_title: String,
    pub stage_history: Vec<ExportStageTransition>,
}

#[derive(ToSchema)]
pub struct ExportStageTransition {
    /// Null on the initial transition, which has no source stage.
    #[schema(required = true)]
    pub from_stage: Option<String>,
    pub to_stage: String,
    #[schema(format = "date-time")]
    pub moved_at: String,
}

#[derive(ToSchema)]
pub struct ExportCandidate {
    #[schema(format = "uuid")]
    pub id: String,
    #[schema(format = "uuid")]
    pub business_unit_id: String,
    pub full_name: String,
    /// `null` for a candidate who holds no email.
    pub email: Option<String>,
    pub phone: Option<String>,
    /// The canonical profile URL, or `null`.
    pub linkedin_url: Option<String>,
    pub postal_code: Option<String>,
    /// Which kind of person tax ID is on file, never its value; `null` when none is.
    pub tax_id: Option<ExportTaxId>,
    pub country_code: Option<String>,
    pub locale: String,
    #[schema(format = "date-time")]
    pub created_at: String,
    #[schema(format = "date-time")]
    pub last_activity_at: String,
    #[schema(format = "date-time")]
    pub retention_until: String,
}

#[derive(ToSchema)]
pub struct ExportTaxId {
    /// The kind of the country pack, such as `cpf`.
    pub kind: String,
    /// Always `true`: the value is never stored.
    pub on_file: bool,
}

#[derive(ToSchema)]
pub struct ExportConsent {
    #[schema(format = "uuid")]
    pub id: String,
    pub purpose: String,
    pub action: String,
    pub notice: ExportNoticeIdentity,
    pub source: String,
    pub evidence_message_id: Option<String>,
    #[schema(format = "date-time")]
    pub expires_at: Option<String>,
    #[schema(format = "date-time")]
    pub occurred_at: String,
}

#[derive(ToSchema)]
pub struct ExportNoticeIdentity {
    pub pack: String,
    pub version: u32,
    pub locale: String,
    pub sha256: String,
}

#[derive(ToSchema)]
#[serde(untagged)]
pub enum ExportEvaluation {
    Visible(Box<VisibleExportEvaluation>),
    RecipientUnverified(RecipientUnverifiedEvaluation),
}

/// A transcription from a previous contact. Only staff confirmation restores the details.
#[derive(Debug, Clone, serde::Serialize, ToSchema)]
pub struct RecipientUnverifiedEvaluation {
    #[schema(format = "uuid")]
    pub id: String,
    pub feature: String,
    #[schema(format = "date-time")]
    pub occurred_at: String,
    #[schema(schema_with = unverified)]
    pub recipient_unverified: bool,
}

fn unverified() -> utoipa::openapi::Object {
    use utoipa::openapi::{ObjectBuilder, Type};
    ObjectBuilder::new()
        .schema_type(Type::Boolean)
        .enum_values(Some([true]))
        .build()
}

#[derive(ToSchema)]
pub struct VisibleExportEvaluation {
    #[schema(format = "uuid")]
    pub id: String,
    #[schema(format = "uuid")]
    pub consent_id: String,
    pub purpose: String,
    pub feature: String,
    pub provider: String,
    pub model: String,
    pub prompt_version: String,
    pub weights: WeightsBody,
    /// The evaluation payload while it exists. Its shape depends on the feature.
    pub outcome: Option<Value>,
    #[schema(format = "date-time")]
    pub occurred_at: String,
}

#[derive(ToSchema)]
pub struct ExportRequest {
    #[schema(format = "uuid")]
    pub id: String,
    pub kind: String,
    pub status: String,
    #[schema(format = "uuid")]
    pub ai_audit_entry_id: Option<String>,
    pub message: Option<String>,
    pub resolution: Option<String>,
    pub has_response: bool,
    pub requested_by: String,
    #[schema(format = "date-time")]
    pub created_at: String,
    #[schema(format = "date-time")]
    pub due_at: String,
    #[schema(format = "date-time")]
    pub completed_at: Option<String>,
    #[schema(format = "date-time")]
    pub execute_after: Option<String>,
}

#[derive(ToSchema)]
pub struct ExportFile {
    pub kind: String,
    pub size_bytes: u64,
    /// Signed URL valid for one hour.
    pub url: String,
    #[schema(format = "date-time")]
    pub expires_at: String,
    /// Null for a file no application submission sent.
    #[schema(required = true, format = "date-time")]
    pub submission_confirmed_at: Option<String>,
}

/// Who the later transactions of a streamed export run as.
pub(crate) enum ExportSessionContext {
    Portal(Box<PortalContext>),
    Staff(Box<AuthContext>),
}

/// What a streamed export keeps between its transactions.
pub(crate) struct ExportStream {
    pub(crate) state: AppState,
    pub(crate) session: ExportSessionContext,
    pub(crate) audience: ExportAudience,
    pub(crate) actor: Actor,
    pub(crate) trace_id: Option<TraceId>,
    pub(crate) export: Export,
}

impl ExportStream {
    fn organization_id(&self) -> OrganizationId {
        match &self.session {
            ExportSessionContext::Portal(ctx) => ctx.principal.organization_id(),
            ExportSessionContext::Staff(ctx) => ctx.organization_id,
        }
    }
}

/// Where the body is.
enum Step {
    Page {
        after: i64,
        omitted: u64,
        first: bool,
        screenings: Option<Value>,
    },
    Done,
}

impl ExportStream {
    /// The portal's share of the pool for one transaction, waited for: the download has begun.
    async fn admission(&self) -> Result<Option<OwnedSemaphorePermit>, AcquireError> {
        match &self.session {
            ExportSessionContext::Portal(_) => self
                .state
                .portal_admission
                .clone()
                .acquire_owned()
                .await
                .map(Some),
            ExportSessionContext::Staff(_) => Ok(None),
        }
    }

    /// A transaction that holds the candidate's row, the first lock of every later step.
    async fn locked_tx(&self) -> Result<TenantTx, ApiError> {
        match &self.session {
            ExportSessionContext::Portal(ctx) => ctx.tenant_tx(PortalAccess::Read).await,
            ExportSessionContext::Staff(ctx) => {
                let mut tx = ctx.guarded_tx(self.state.lock_timeout).await?;
                let reference = self.export.reference();
                repo::ai_audit::lock_candidate(
                    &mut tx,
                    reference.business_unit_id,
                    reference.candidate_id,
                )
                .await?
                .filter(|locked| !locked.anonymized)
                .ok_or(ApiError::NotFound)?;
                Ok(tx)
            }
        }
    }

    /// The next part of the document. Its transaction has committed before any byte of it is
    /// returned.
    async fn part(&self, step: Step) -> Result<(Vec<u8>, Step), Box<dyn Error + Send + Sync>> {
        let Step::Page {
            after,
            omitted,
            first,
            mut screenings,
        } = step
        else {
            return Ok((Vec::new(), Step::Done));
        };
        let storage = self.state.storage.as_ref().map(ConfiguredStore::store);
        let context = export_context(&self.state, storage.as_deref(), self.organization_id());
        let admission = self.admission().await?;
        let mut tx = self.locked_tx().await?;
        let page = export::page(&mut tx, &self.export, &self.audience, after, &context).await?;
        tx.commit().await?;
        drop(admission);
        let mut bytes = Vec::new();
        let mut first = first;
        for evaluation in &page.evaluations {
            if !first {
                bytes.push(b',');
            }
            first = false;
            serde_json::to_writer(&mut bytes, evaluation)?;
        }
        let omitted = omitted + page.omitted;
        if let Some(after) = page.next_after {
            let next = Step::Page {
                after,
                omitted,
                first,
                screenings,
            };
            return Ok((bytes, next));
        }
        let _admission = self.admission().await?;
        let mut tx = self.locked_tx().await?;
        let caller = Caller {
            audience: &self.audience,
            actor: self.actor,
            trace_id: self.trace_id.clone(),
        };
        let mut closing = export::finish(&mut tx, &self.export, &caller, omitted, &context).await?;
        if let (Some(mut sessions), ExportAudience::Candidate(principal)) =
            (screenings.take(), &self.audience)
        {
            export::restrict_portal_audio(&mut tx, &self.export, &mut sessions).await?;
            let request = self.export.request_id();
            let expiry = export::portal_audio(
                &mut tx,
                principal.business_unit_id,
                principal.candidate_id,
                request,
                &self.state.digest_keys,
                false,
            )
            .await?;
            if let (Some(expiry), Some(config), Some(origin)) = (
                expiry,
                &self.state.screening,
                &self.state.auth.public_origin,
            ) {
                for entry in sessions.as_array_mut().into_iter().flatten() {
                    if let Some(messages) = entry.get_mut("messages").and_then(Value::as_array_mut)
                    {
                        for message in messages {
                            if message.get("audio").is_some() {
                                let id: Uuid = serde_json::from_value(message["id"].clone())?;
                                let token = config.page_key.export_audio(
                                    self.organization_id().as_uuid(),
                                    request,
                                    id,
                                );
                                message["audio"]["link"] = serde_json::json!({
                                    "url": format!("{origin}/v1/export-files/screening-audio/{}", token.expose()),
                                    "expires_at": expiry.to_string()
                                });
                            }
                        }
                    }
                }
            }
            closing.insert("screenings".into(), sessions);
        }
        tx.commit().await?;
        // The array ends, and the closing members replace the opening brace of their object.
        bytes.extend_from_slice(b"],");
        bytes.extend_from_slice(&serde_json::to_vec(&closing)?[1..]);
        Ok((bytes, Step::Done))
    }
}

/// The attachment: the sections of the first transaction, then the history page by page. A
/// check that fails on the way ends the body there, so the document stays unclosed.
pub(crate) fn attachment(
    mut stream: ExportStream,
    mut sections: Map<String, Value>,
) -> Result<Response, ApiError> {
    if let ExportSessionContext::Portal(ctx) = &mut stream.session {
        ctx.release_admission();
    }
    // Only the winning completion knows the exact expiry. Keep the original snapshot
    // until the last page, without buffering the unbounded audit history.
    let screenings = if matches!(stream.audience, ExportAudience::Candidate(_)) {
        sections.remove("screenings")
    } else {
        None
    };
    let mut opening = serde_json::to_vec(&sections).map_err(ApiError::internal)?;
    // The sections are never empty, so the history follows them after a comma.
    opening.pop();
    opening.extend_from_slice(b",\"ai_evaluations\":[");
    let first = Step::Page {
        after: 0,
        omitted: 0,
        first: true,
        screenings,
    };
    let rest = stream::try_unfold((stream, first), async |(stream, step)| {
        if matches!(step, Step::Done) {
            return Ok(None);
        }
        match stream.part(step).await {
            Ok((bytes, next)) => Ok(Some((Bytes::from(bytes), (stream, next)))),
            Err(error) => {
                // The error names no candidate data: a database or a refused check.
                tracing::warn!(
                    event = "privacy.export.interrupted",
                    organization_id = %stream.organization_id(),
                    %error,
                    "a candidate export stopped before its end"
                );
                Err(std::io::Error::other("the export was interrupted"))
            }
        }
    });
    let body = Body::from_stream(
        stream::once(std::future::ready(Ok::<_, std::io::Error>(Bytes::from(
            opening,
        ))))
        .chain(rest),
    );
    Ok((
        [
            (CONTENT_TYPE, "application/json"),
            (CACHE_CONTROL, "private, no-store"),
            (
                CONTENT_DISPOSITION,
                "attachment; filename=\"veytor-candidate-export.json\"",
            ),
        ],
        body,
    )
        .into_response())
}

pub(crate) fn export_context<'a>(
    state: &'a AppState,
    store: Option<&'a dyn ObjectStore>,
    organization: OrganizationId,
) -> ExportContext<'a> {
    ExportContext {
        keys: &state.digest_keys,
        store,
        clock: state.clock.as_ref(),
        // Decides what a staff membership still gives.
        white_label_rpo: state
            .license_status(organization)
            .allows(EnterpriseFeature::Module(EnterpriseModule::WhiteLabelRpo)),
        // Only the staff export's first transaction names a share.
        share_grant: None,
    }
}

/// The header that names the portal session the candidate saw when asking for the export.
pub(crate) const SESSION_REFERENCE_HEADER: &str = "veytor-portal-session-reference";
/// The name of [`SESSION_REFERENCE_HEADER`] in 1.0.0, accepted until 2.0.
pub(crate) const OLD_SESSION_REFERENCE_HEADER: &str = "talvoro-portal-session-reference";

/// Download the signed-in candidate's own data as JSON.
///
/// The document is streamed: when the session ends or the candidate is erased on the way, the
/// body stops unclosed and is not valid JSON. A repeat in the same session is the same request.
#[utoipa::path(
    get,
    path = "/v1/portal/export",
    tag = "portal",
    operation_id = "downloadPortalExport",
    params(("Veytor-Portal-Session-Reference" = String, Header, description = "Reference from the displayed portal overview.")),
    responses(
        (status = 200, description = "The JSON candidate export.", body = CandidateExport,
            headers(("Content-Disposition" = String, description = "An attachment."), ("Cache-Control" = String, description = "private, no-store"))),
        (status = 401, description = "A valid portal session is required.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "The request comes from another site (`Sec-Fetch-Site` or `Origin`); or Identity Check Required: the session was opened by a phone code, which never exports directly.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Portal Session Changed: the reference belongs to a different session.", body = ProblemDetails, content_type = "application/problem+json", headers(("Cache-Control" = String, description = "private, no-store"))),
        (status = 422, description = "Validation Failed: the session reference header is missing or empty.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable. For `service-unavailable` the candidate's record stayed locked by another change, or too many portal requests are in progress: nothing was done; retry the request. For `outcome-unknown` the connection was lost while saving: the export may be recorded. Do not repeat the request blindly; read the requests (`GET /v1/portal/me`) first.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn portal_export(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    headers: HeaderMap,
    session: PortalSession,
) -> Result<Response, ApiError> {
    let ctx = session.admit(&state).await?;
    // The export writes a register row and an audit row, and the portal cookie reaches a
    // top-level cross-site `GET` (`SameSite=Lax`), so refuse one before anything is written.
    if cross_site_read(&headers, state.auth.public_origin.as_deref()) {
        return Err(ApiError::CsrfRejected);
    }
    ctx.require_link_session()?;
    let mut tx = ctx.tenant_tx(PortalAccess::Write).await?;
    ctx.check_session_reference(
        renamed::header(
            &headers,
            SESSION_REFERENCE_HEADER,
            OLD_SESSION_REFERENCE_HEADER,
        )
        .and_then(|value| std::str::from_utf8(value).ok()),
    )?;
    let actor = Actor::Candidate(ctx.principal.candidate_id);
    let audience = ExportAudience::Candidate(ctx.principal.clone());
    let trace_id = TraceId::parse(trace_id(&request_id));
    let storage = state.storage.as_ref().map(ConfiguredStore::store);
    let (export, sections) = export::begin(
        &mut tx,
        &CandidateRef {
            business_unit_id: ctx.principal.business_unit_id,
            candidate_id: ctx.principal.candidate_id,
            at: state.clock.now(),
        },
        &Caller {
            audience: &audience,
            actor,
            trace_id: trace_id.clone(),
        },
        ExportFor::NewRequest,
        &export_context(&state, storage.as_deref(), ctx.principal.organization_id()),
    )
    .await
    .map_err(portal_export_error)?;
    // A retry would record a second export, so a lost acknowledgment is not "try again".
    tx.commit().await.map_err(ApiError::commit_failed)?;
    attachment(
        ExportStream {
            state,
            session: ExportSessionContext::Portal(Box::new(ctx)),
            audience,
            actor,
            trace_id,
            export,
        },
        sections,
    )
}

pub(crate) fn portal_export_error(error: ExportError) -> ApiError {
    match error {
        ExportError::Privacy(PrivacyError::NotFound | PrivacyError::Anonymized)
        | ExportError::SessionEnded
        | ExportError::Forbidden => ApiError::Unauthenticated,
        ExportError::Privacy(PrivacyError::IdentityCheckPending) => ApiError::Conflict {
            detail: "The request waits for an identity check.",
        },
        ExportError::NotOpen => ApiError::Conflict {
            detail: "The request is not an open export.",
        },
        ExportError::Privacy(PrivacyError::Database(error)) => error.into(),
    }
}

/// Names the open export request this export completes, and the share whose holder staff
/// identified.
#[derive(serde::Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct StaffExportRequest {
    /// A request of this candidate that is `open`: staff recorded it, or an identity check
    /// released it. Without it, the export is stored as a new completed request.
    #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
    privacy_request_id: Option<uuid::Uuid>,
    /// A share grant of this candidate, issued under the contact they have now. The export then
    /// lists the answers and signature evidence given through that share; without it, none that
    /// was given through any share.
    #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
    share_grant_id: Option<uuid::Uuid>,
}

/// Generate the same candidate data export for authorized staff.
#[utoipa::path(
    post,
    path = "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/export",
    tag = "privacy",
    operation_id = "exportCandidate",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("candidate_id" = String, Path, format = "uuid", description = "The candidate's ID."),
    ),
    request_body(content = Option<StaffExportRequest>, description = "Optional: the open request this export completes, and a share grant."),
    responses(
        (status = 200, description = "The JSON candidate export.", body = CandidateExport,
            headers(("Content-Disposition" = String, description = "An attachment."))),
        (status = 409, description = "Conflict: the named request waits for an identity check or is not an open export of this candidate.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "A staff session is required.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Requires privacy.manage and the public Origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The unit or candidate was not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "The candidate's personal data has been erased.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed: `share_grant_id` is not a share of this candidate under their current contact. Nothing was written.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable. For `service-unavailable` the candidate's record stayed locked by another change: nothing was done; retry the request. For `outcome-unknown` the connection was lost while saving: the export may be recorded. Do not repeat the request blindly; read the privacy request register first.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn staff_export(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_id)): Path<(String, String)>,
    body: Option<crate::error::ApiJson<StaffExportRequest>>,
) -> Result<Response, ApiError> {
    let candidate_id = CandidateId::from_uuid(path_id(&raw_id)?);
    let unit = scope.business_unit.id;
    let (request, share_grant) = body.map_or((None, None), |body| {
        (body.0.privacy_request_id, body.0.share_grant_id)
    });
    let target = request.map_or(ExportFor::NewRequest, ExportFor::Request);
    let mut tx = scope.ctx.tenant_tx().await?;
    repo::candidates::get(&mut tx, unit, candidate_id)
        .await?
        .ok_or(ApiError::NotFound)?;
    tx.commit().await?;
    scope.ctx.require(OrgPermission::PrivacyManage)?;
    // `privacy.manage` is users-only, so a key never reaches this line.
    let user_id = scope.ctx.user_id().ok_or(ApiError::Forbidden)?;
    let audience = ExportAudience::Staff(
        scope
            .ctx
            .staff_principal()
            .ok_or(ApiError::Forbidden)?
            .clone(),
    );
    let actor = Actor::User(user_id);
    let trace_id = TraceId::parse(trace_id(&request_id));
    let organization = scope.ctx.organization_id;
    let storage = state.storage.as_ref().map(ConfiguredStore::store);
    // Read committed, so the checks see what committed while the locks were waited for.
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    if let Some(grant) = share_grant {
        // Under the export's candidate lock, so the contact cannot change in between.
        let candidate = repo::candidates::get_for_update(&mut tx, unit, candidate_id)
            .await?
            .ok_or(ApiError::NotFound)?;
        // An erased candidate answers `410` from the export below.
        if !candidate.is_anonymized()
            && !offers::is_current_share_grant(&mut tx, &state.digest_keys, &candidate, grant)
                .await?
        {
            return Err(ApiError::Validation(vec![FieldError::with_code(
                "/share_grant_id",
                "export.share_grant_not_current",
                "Name a share of this candidate made under their current contact.",
            )]));
        }
    }
    let (export, sections) = export::begin(
        &mut tx,
        &CandidateRef {
            business_unit_id: unit,
            candidate_id,
            at: state.clock.now(),
        },
        &Caller {
            audience: &audience,
            actor,
            trace_id: trace_id.clone(),
        },
        target,
        &ExportContext {
            share_grant,
            ..export_context(&state, storage.as_deref(), organization)
        },
    )
    .await
    .map_err(|error| match error {
        ExportError::Privacy(PrivacyError::NotFound) => ApiError::NotFound,
        ExportError::Privacy(PrivacyError::Anonymized) => ApiError::CandidateAnonymized,
        ExportError::Privacy(PrivacyError::IdentityCheckPending) => ApiError::Conflict {
            detail: "The request waits for an identity check.",
        },
        ExportError::NotOpen => ApiError::Conflict {
            detail: "The request is not an open export.",
        },
        ExportError::SessionEnded => ApiError::Unauthenticated,
        ExportError::Forbidden => ApiError::Forbidden,
        ExportError::Privacy(PrivacyError::Database(error)) => error.into(),
    })?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    attachment(
        ExportStream {
            state,
            session: ExportSessionContext::Staff(Box::new(scope.ctx)),
            audience,
            actor,
            trace_id,
            export,
        },
        sections,
    )
}
