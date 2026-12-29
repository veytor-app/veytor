//! [`LlmGateway`]: guardrails, delimiting, validation, retries, and usage records around one
//! [`LlmProvider`] call (spec §5.6).
//!
//! A structured call runs in this order, and stops at the first failure:
//!
//! 1. resolve the organization's credentials and the adapter (`NotConfigured`);
//! 2. sanitize and delimit the untrusted inputs, and check the input limit (`InputTooLarge`);
//! 3. take a rate slot in the current UTC minute (`RateLimited`);
//! 4. per attempt: reserve the estimated input tokens plus `max_output_tokens` in the current
//!    UTC month (`BudgetExhausted`), call the provider (transient failures retried at most twice
//!    with exponential backoff and jitter on the injectable clock, never waiting longer than
//!    [`GatewaySettings::MAX_RETRY_AFTER`]), and settle the reservation to the usage the
//!    provider reported, failed requests included (zero when it never answered). Reported usage
//!    is capped at [`GatewaySettings::MAX_REPORTED_TOKENS`] per request and field first;
//!    a reservation whose call is dropped before it settles is released (see [`Reservation`]);
//! 5. validate every answer as JSON, against the schema and as the expected Rust type; on
//!    failure, make one repair attempt with the violations added to the instructions.
//!
//! A candidate call records each dispatched attempt, including its validation outcome, before
//! proceeding. Other calls write one aggregate usage record. Records and logs contain IDs,
//! names, counts, and the duration only.

use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use crate::ai::audio::{AudioInput, MAX_TRANSCRIPTION_REQUEST, Transcript};
use crate::ai::candidate::{
    AttemptCheck, AttemptRefusal, CandidateCallError, CandidateCompletion, CandidateEmbeddings,
    CandidateRequest, CanonicalInputs, RefusalReason,
};
use crate::ai::clock::{self, Clock};
use crate::ai::credentials::{CredentialResolver, EmbeddingSupport, ProviderConfig};
use crate::ai::provider::ProviderTranscribeRequest;
use crate::ai::provider::{
    LlmProvider, ProviderEmbedRequest, ProviderError, ProviderRequest, estimate_tokens,
};
use crate::ai::sanitize::{self, Nonce};
use crate::ai::usage::{self, Operation, UsageOutcome, UsageRecord, UsageStore};
use crate::ai::{
    AiCallContext, EmbedRequest, Embeddings, IMAGE_TOKEN_ESTIMATE, ImagePayload, JsonSchema, Label,
    LlmError, ProviderKind, StructuredRequest, StructuredResponse, TokenUsage, UntrustedInput,
};
use crate::config::{ConfigError, env_lookup, parse_var};
use crate::country_packs::Purpose;
use crate::db::DbError;
use crate::privacy::ai_audit::canonical_inputs;
use crate::privacy::ai_inputs::CandidateAiInput;
use crate::privacy::guard::{ConsentError, ConsentTicket, require_active_consent_at};
use crate::talent::EmbeddingConfiguration;
use crate::tenancy::{TenantScope, TenantTx};

/// Gateway limits, read once at startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatewaySettings {
    /// Calls per organization per UTC minute. `LLM_RATE_PER_MINUTE`, default 60.
    pub rate_per_minute: u32,
    /// Tokens (input plus output) per organization per UTC month, unless the organization has
    /// an override. `LLM_MONTHLY_TOKEN_BUDGET`, default 2,000,000.
    pub monthly_token_budget: u64,
    /// The largest rendered prompt, in estimated tokens. `LLM_MAX_INPUT_TOKENS`, default 100,000.
    pub max_input_tokens: u64,
    /// Each untrusted input is cut to this many characters. `LLM_MAX_UNTRUSTED_INPUT_CHARS`,
    /// default 200,000.
    pub max_untrusted_input_chars: usize,
    /// How long one provider request may take. `LLM_REQUEST_TIMEOUT_SECS`, default 60 s.
    pub request_timeout: Duration,
    /// The first retry delay; each retry doubles it, plus up to the same again as jitter.
    pub backoff_base: Duration,
    /// How long the authorization of one outbound attempt of a candidate call waits for a lock
    /// (ADR 0004 §2). Default 5 s.
    pub authorization_lock_timeout: Duration,
    /// The model of a transcription, at an OpenAI-compatible provider.
    /// `LLM_TRANSCRIPTION_MODEL`, default `whisper-1`.
    pub transcription_model: String,
}

impl Default for GatewaySettings {
    fn default() -> Self {
        Self {
            rate_per_minute: 60,
            monthly_token_budget: 2_000_000,
            max_input_tokens: 100_000,
            max_untrusted_input_chars: 200_000,
            request_timeout: Duration::from_secs(60),
            backoff_base: Duration::from_millis(500),
            authorization_lock_timeout: Duration::from_secs(5),
            transcription_model: "whisper-1".to_owned(),
        }
    }
}

impl GatewaySettings {
    /// Transient failures are retried at most this many times per attempt.
    pub const MAX_TRANSIENT_RETRIES: u32 = 2;

    /// The longest `Retry-After` the gateway waits for. A provider that asks for more is not
    /// retried: its `ProviderRateLimited` goes back to the caller at once.
    pub const MAX_RETRY_AFTER: Duration = Duration::from_secs(60);

    /// The most input (and, separately, output) tokens one provider request may report. Any
    /// larger report is a provider bug; it is capped so it cannot overflow the counters.
    pub const MAX_REPORTED_TOKENS: u64 = 10_000_000;

    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(env_lookup)
    }

    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let defaults = Self::default();
        let positive = |name: &'static str, value: u64| {
            if value == 0 {
                Err(ConfigError::Invalid { name })
            } else {
                Ok(value)
            }
        };
        let rate: u32 = parse_var(&lookup, "LLM_RATE_PER_MINUTE", defaults.rate_per_minute)?;
        positive("LLM_RATE_PER_MINUTE", u64::from(rate))?;
        let budget = parse_var(
            &lookup,
            "LLM_MONTHLY_TOKEN_BUDGET",
            defaults.monthly_token_budget,
        )?;
        let max_input = parse_var(&lookup, "LLM_MAX_INPUT_TOKENS", defaults.max_input_tokens)?;
        let max_chars = parse_var(
            &lookup,
            "LLM_MAX_UNTRUSTED_INPUT_CHARS",
            defaults.max_untrusted_input_chars,
        )?;
        let timeout = parse_var(
            &lookup,
            "LLM_REQUEST_TIMEOUT_SECS",
            defaults.request_timeout.as_secs(),
        )?;
        Ok(Self {
            rate_per_minute: rate,
            monthly_token_budget: budget,
            max_input_tokens: positive("LLM_MAX_INPUT_TOKENS", max_input)?,
            max_untrusted_input_chars: usize::try_from(positive(
                "LLM_MAX_UNTRUSTED_INPUT_CHARS",
                max_chars as u64,
            )?)
            .map_err(|_| ConfigError::Invalid {
                name: "LLM_MAX_UNTRUSTED_INPUT_CHARS",
            })?,
            request_timeout: Duration::from_secs(positive("LLM_REQUEST_TIMEOUT_SECS", timeout)?),
            backoff_base: defaults.backoff_base,
            authorization_lock_timeout: defaults.authorization_lock_timeout,
            transcription_model: lookup("LLM_TRANSCRIPTION_MODEL")
                .map(|model| model.trim().to_owned())
                .filter(|model| !model.is_empty())
                .unwrap_or(defaults.transcription_model),
        })
    }
}

/// Local pre-admission bounds writes even when the shared gateway refuses every call.
/// The database still enforces the shared provider rate and budget across replicas.
#[derive(Default)]
struct AuthoringAdmission {
    window: Option<Timestamp>,
    organizations: std::collections::HashMap<Uuid, AuthoringCounts>,
}

#[derive(Default)]
struct AuthoringCounts {
    total: u32,
    principals: std::collections::HashMap<(&'static str, Option<Uuid>), u32>,
}

impl LlmGateway {
    /// Admits one authoring call (a job draft or a career site generation) of a person who may
    /// make it, before any usage or audit record is written.
    pub fn admit_authoring(
        &self,
        organization: Uuid,
        actor: crate::privacy::audit::Actor,
    ) -> Result<(), LlmError> {
        let mut admission = self
            .admission
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = self.clock.now();
        let (start, next) = usage::rate_window(now);
        if admission.window != Some(start) {
            admission.organizations.clear();
            admission.window = Some(start);
        }
        let counts = admission.organizations.entry(organization).or_default();
        let limit = self.settings.rate_per_minute;
        let key = (actor.kind(), actor.id());
        if counts.total >= limit
            || counts.principals.get(&key).copied().unwrap_or_default() >= limit.min(10)
        {
            return Err(LlmError::RateLimited {
                retry_after: clock::until(now, next),
            });
        }
        counts.total += 1;
        *counts.principals.entry(key).or_default() += 1;
        Ok(())
    }
}

/// The only way Veytor code calls an LLM. Cheap to clone.
#[derive(Clone)]
pub struct LlmGateway {
    admission: Arc<std::sync::Mutex<AuthoringAdmission>>,
    settings: GatewaySettings,
    credentials: Arc<dyn CredentialResolver>,
    store: Arc<dyn UsageStore>,
    clock: Arc<dyn Clock>,
    providers: Vec<Arc<dyn LlmProvider>>,
    /// The pool the authorization of every outbound attempt of a candidate call runs on.
    authorization: Option<PgPool>,
}

impl std::fmt::Debug for LlmGateway {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LlmGateway")
            .field("settings", &self.settings)
            .field(
                "providers",
                &self.providers.iter().map(|p| p.kind()).collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}

/// What one call did, for its usage record.
struct Tally {
    operation: Operation,
    started: Timestamp,
    config: Option<ProviderConfig>,
    usage: TokenUsage,
    attempts: u32,
    truncated_inputs: u32,
    record_id: Uuid,
    sent: Vec<Uuid>,
}

/// What a structured call recorded, success or failure: the usage record's ID and the provider
/// and model the call resolved, when it resolved any. A caller that must audit a failed call
/// (for example the AI Job Architect, ADR 0005 §3) reads these from
/// [`LlmGateway::complete_tracked`]; no prompt text, output text, or key is ever included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackedCall {
    pub usage_record_id: Uuid,
    pub provider: Option<crate::ai::provider::ProviderKind>,
    pub model: Option<String>,
}

/// The tokens one attempt holds in the budget, settled exactly once.
///
/// [`Reservation::settle`] replaces them with the reported usage. If the call is dropped first
/// (its caller was cancelled, or timed out around the gateway), `Drop` releases them in a
/// spawned task, so the budget is never left over-counted.
struct Reservation {
    store: Arc<dyn UsageStore>,
    organization_id: Uuid,
    window_start: Timestamp,
    tokens: u64,
    pending: bool,
}

impl Reservation {
    /// Settles in the window the reservation was made in, even if the month changed meanwhile.
    ///
    /// The update runs as its own task: a caller cancelled while it runs cannot leave it half
    /// done, and the reservation is never released twice.
    async fn settle(mut self, actual: u64) -> Result<(), LlmError> {
        self.pending = false;
        let task = tokio::spawn(settle_task(
            self.store.clone(),
            self.organization_id,
            self.window_start,
            self.tokens,
            actual,
        ));
        match task.await {
            Ok(result) => result.map_err(LlmError::Storage),
            Err(join) => Err(LlmError::Storage(DbError::Query(Box::new(join)))),
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if !self.pending {
            return;
        }
        let release = settle_task(
            self.store.clone(),
            self.organization_id,
            self.window_start,
            self.tokens,
            0,
        );
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn(async move {
                    // `settle_task` logs a failure itself.
                    let _ = release.await;
                });
            }
            Err(_) => tracing::error!(
                organization_id = %self.organization_id,
                tokens = self.tokens,
                "llm token reservation dropped outside a runtime; it stays held"
            ),
        }
    }
}

async fn settle_task(
    store: Arc<dyn UsageStore>,
    organization_id: Uuid,
    window_start: Timestamp,
    reserved: u64,
    actual: u64,
) -> Result<(), DbError> {
    let result = store
        .settle(organization_id, window_start, reserved, actual)
        .await;
    if let Err(err) = &result {
        tracing::error!(
            organization_id = %organization_id,
            reserved,
            error = %err,
            "llm token reservation could not be settled"
        );
    }
    result.map(|_| ())
}

/// `usage` with each field capped at [`GatewaySettings::MAX_REPORTED_TOKENS`].
fn clamp(usage: TokenUsage) -> TokenUsage {
    TokenUsage {
        input: usage.input.min(GatewaySettings::MAX_REPORTED_TOKENS),
        output: usage.output.min(GatewaySettings::MAX_REPORTED_TOKENS),
    }
}

/// The error a type gives when it refuses a text for a control character, so that the repair
/// attempt can name the rule.
pub(crate) const CONTROL_CHARACTER: &str = "a control character";

fn decode_answer<T: DeserializeOwned>(output: &str, schema: &JsonSchema) -> Result<T, Vec<String>> {
    let value = serde_json::from_str(output)
        .map_err(|_| vec!["- the answer is not valid JSON".to_owned()])?;
    let violations = schema.violations(&value);
    if !violations.is_empty() {
        return Err(violations);
    }
    serde_json::from_value(value).map_err(|error| {
        // The error can quote the answer, so only this fixed text is matched, never sent on.
        let problem = if error.to_string() == CONTROL_CHARACTER {
            "- a text holds a control character: remove every control character (only a \
             transcript may keep tabs and line breaks)"
        } else {
            "- the answer satisfies the schema but not the expected type"
        };
        vec![problem.to_owned()]
    })
}

/// What one provider request reserves, how long it may take, and how often a transient failure is retried.
#[derive(Clone, Copy)]
struct Limits {
    /// The tokens each request reserves.
    estimate: u64,
    timeout: Duration,
    retries: u32,
}

/// Why a run ended before it had an answer.
enum Stop {
    Llm(LlmError),
    /// The authorization of an outbound attempt refused it.
    Refused(RefusalReason),
    /// The authorization of an outbound attempt could not be decided.
    Unavailable(DbError),
    AccountingUnavailable,
}

impl From<LlmError> for Stop {
    fn from(err: LlmError) -> Self {
        Self::Llm(err)
    }
}

impl Stop {
    /// The error of a run that has no authorization gate. Such a run never stops for an
    /// authorization; the mapping fails closed all the same.
    fn without_gate(self) -> LlmError {
        match self {
            Self::Llm(err) => err,
            Self::Refused(_) | Self::AccountingUnavailable => LlmError::NotConfigured,
            Self::Unavailable(err) => LlmError::Storage(err),
        }
    }
}

/// The label of the image input (spec §7.2).
const IMAGE_LABEL: &str = "untrusted_candidate_data";

impl Stop {
    /// The error of a candidate call that sent `sent` before it stopped.
    fn for_candidate(self, sent: Vec<Uuid>) -> CandidateCallError {
        match self {
            Self::Llm(err) if sent.is_empty() => err.into(),
            Self::Llm(cause) => CandidateCallError::AfterDispatch { cause, sent },
            Self::Refused(reason) => CandidateCallError::AttemptRefused { reason, sent },
            Self::Unavailable(err) if sent.is_empty() => LlmError::Storage(err).into(),
            Self::Unavailable(_) => CandidateCallError::AuthorizationUnavailable { sent },
            Self::AccountingUnavailable => CandidateCallError::AccountingUnavailable { sent },
        }
    }
}

fn canonical(inputs: &[CandidateAiInput]) -> CanonicalInputs {
    CanonicalInputs(canonical_inputs(
        inputs
            .iter()
            .map(|input| (input.label().as_str(), input.text())),
    ))
}

/// The most texts one candidate embedding call takes: the profile's skill limit (ADR 0016 A3).
pub const MAX_CANDIDATE_EMBED_INPUTS: usize = 100;

/// What authorizes every outbound attempt of one candidate call.
struct Gate<'a> {
    pool: &'a PgPool,
    ticket: &'a ConsentTicket,
    check: &'a dyn AttemptCheck,
}

impl LlmGateway {
    pub fn new(
        settings: GatewaySettings,
        credentials: Arc<dyn CredentialResolver>,
        store: Arc<dyn UsageStore>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            admission: Default::default(),
            settings,
            credentials,
            store,
            clock,
            providers: Vec::new(),
            authorization: None,
        }
    }

    /// Gives the gateway the database it authorizes every outbound attempt of a candidate call
    /// on (ADR 0004 §2). Without it, [`Self::complete_for_candidate`] sends nothing.
    pub fn with_authorization_pool(mut self, pool: PgPool) -> Self {
        self.authorization = Some(pool);
        self
    }

    /// Installs an adapter. It serves every organization whose configuration names its kind.
    pub fn with_provider(mut self, provider: Arc<dyn LlmProvider>) -> Self {
        self.providers.retain(|p| p.kind() != provider.kind());
        self.providers.push(provider);
        self
    }

    pub fn settings(&self) -> &GatewaySettings {
        &self.settings
    }

    /// A structured completion. The answer is validated against `request.schema` and then
    /// deserialized into `T`.
    pub async fn complete<T: DeserializeOwned>(
        &self,
        ctx: &AiCallContext,
        request: StructuredRequest,
    ) -> Result<StructuredResponse<T>, LlmError> {
        self.complete_tracked(ctx, request).await.0
    }

    /// A structured completion that also reports what the call recorded (see [`TrackedCall`]),
    /// on failure as well as on success. The usage record is written exactly as for
    /// [`Self::complete`].
    pub async fn complete_tracked<T: DeserializeOwned>(
        &self,
        ctx: &AiCallContext,
        request: StructuredRequest,
    ) -> (Result<StructuredResponse<T>, LlmError>, TrackedCall) {
        let (result, tracked, record) = self.meter_completion(ctx, request, Uuid::new_v4()).await;
        let _ = self.write_usage(&record).await;
        (result, tracked)
    }

    /// For reserved calls the tenant transaction persists this tally with its audit.
    pub(crate) async fn meter_completion<T: DeserializeOwned>(
        &self,
        ctx: &AiCallContext,
        request: StructuredRequest,
        id: Uuid,
    ) -> (
        Result<StructuredResponse<T>, LlmError>,
        TrackedCall,
        UsageRecord,
    ) {
        let mut tally = self.tally(Operation::Structured);
        tally.record_id = id;
        let result = self
            .run_complete(ctx, &request, None, &mut tally, None)
            .await
            .map_err(Stop::without_gate);
        let tracked = TrackedCall {
            usage_record_id: tally.record_id,
            provider: tally.config.as_ref().map(|config| config.provider),
            model: tally.config.as_ref().map(|config| config.model.clone()),
        };
        let outcome = result
            .as_ref()
            .err()
            .map_or(UsageOutcome::Success, LlmError::outcome);
        (result, tracked, self.usage_record(ctx, tally, outcome))
    }

    /// A structured completion over candidate data: the only way candidate data reaches a
    /// provider (consent and privacy spec §7.2). `ticket` is the consent that covered the read of
    /// every input. A ticket of another organization than `ctx`, or an input read for another
    /// candidate or organization than the ticket's, is refused before anything is sent
    /// ([`CandidateCallError::TicketMismatch`]). A successful answer carries the ticket, the
    /// final attempt's usage ID, and the canonical inputs the commit needs. Success and
    /// post-dispatch failures both carry the committed usage IDs in dispatch order.
    ///
    /// Before every outbound attempt (the first request, each transport retry, the schema repair
    /// attempt and each of its retries) the gateway authorizes the attempt again, from its own
    /// ticket, in one short transaction that commits before the request is handed to the adapter
    /// (ADR 0004 §2): the consent must still be the ticket's, and `check` must let the attempt
    /// continue. A refusal sends nothing ([`CandidateCallError::AttemptRefused`]). No lock and
    /// no connection is held while the provider works.
    pub async fn complete_for_candidate<T: DeserializeOwned>(
        &self,
        ctx: &AiCallContext,
        ticket: &ConsentTicket,
        request: CandidateRequest,
        check: &dyn AttemptCheck,
    ) -> Result<CandidateCompletion<T>, CandidateCallError> {
        let organization = ticket.organization_id();
        let image_covered = request.image.as_ref().is_none_or(|candidate| {
            let image = &candidate.image;
            image.organization_id() == organization
                && image.candidate_id() == ticket.candidate_id()
                && image.consent_id() == ticket.consent_id()
                && image.document_id() == candidate.source_document
        });
        if !image_covered {
            return Err(CandidateCallError::TicketMismatch);
        }
        let gate = self.gate(ctx, ticket, &request.inputs, check)?;
        let image = request.image.as_ref().map(|c| c.image.payload());
        let image_digest = request.image.as_ref().map(|c| c.image.digest_text());
        let inputs = CanonicalInputs(canonical_inputs(
            request
                .inputs
                .iter()
                .map(|input| (input.label().as_str(), input.text()))
                .chain(image_digest.as_deref().map(|digest| (IMAGE_LABEL, digest))),
        ));
        let mut untrusted: Vec<UntrustedInput> = request
            .inputs
            .iter()
            .map(|input| UntrustedInput::new(input.label(), input.text()))
            .collect();
        if image.is_some() {
            // The image is untrusted input too: the prompt names it inside the delimiter.
            untrusted.push(UntrustedInput::new(
                Label::new(IMAGE_LABEL).expect("a valid label"),
                "The attached image is the document.",
            ));
        }
        let structured = StructuredRequest {
            instructions: request.instructions,
            untrusted,
            schema: request.schema,
            max_output_tokens: request.max_output_tokens,
        };
        let mut tally = self.tally(Operation::Structured);
        let result = self
            .run_complete(ctx, &structured, image.as_ref(), &mut tally, Some(&gate))
            .await;
        let sent = tally.sent;
        let response: StructuredResponse<T> = match result {
            Ok(response) => response,
            Err(stop) => return Err(stop.for_candidate(sent)),
        };
        Ok(CandidateCompletion {
            value: response.value,
            usage: response.usage,
            model: response.model,
            provider: response.provider,
            usage_record_id: response.usage_record_id,
            sent,
            ticket: ticket.clone(),
            llm_purpose: ctx.purpose,
            request_id: ctx.request_id.clone(),
            inputs,
        })
    }

    /// Embeddings of candidate data: the only way candidate data is embedded. One logical call,
    /// with every check of [`Self::complete_for_candidate`]: a ticket or an input of another
    /// candidate or organization is refused before anything is sent, every outbound attempt is
    /// authorized again (each request of a batch the provider's limit splits, and each retry),
    /// each dispatched request has its own committed usage record, and a failure after dispatch
    /// carries their IDs. More than [`MAX_CANDIDATE_EMBED_INPUTS`] inputs are refused.
    pub async fn embed_for_candidate(
        &self,
        ctx: &AiCallContext,
        ticket: &ConsentTicket,
        inputs: Vec<CandidateAiInput>,
        check: &dyn AttemptCheck,
    ) -> Result<CandidateEmbeddings, CandidateCallError> {
        let gate = self.gate(ctx, ticket, &inputs, check)?;
        if inputs.is_empty() {
            return Err(CandidateCallError::NoInputs);
        }
        if inputs.len() > MAX_CANDIDATE_EMBED_INPUTS {
            return Err(LlmError::InputTooLarge {
                limit: self.settings.max_input_tokens,
            }
            .into());
        }
        let request = EmbedRequest {
            inputs: inputs
                .iter()
                .map(|input| UntrustedInput::new(input.label(), input.text()))
                .collect(),
        };
        let mut tally = self.tally(Operation::Embed);
        let result = self.run_embed(ctx, &request, &mut tally, Some(&gate)).await;
        let sent = tally.sent;
        match result {
            Ok(embeddings) => Ok(CandidateEmbeddings {
                embeddings,
                usage_record_id: tally.record_id,
                sent,
                ticket: ticket.clone(),
                llm_purpose: ctx.purpose,
                request_id: ctx.request_id.clone(),
                inputs: canonical(&inputs),
            }),
            Err(stop) => Err(stop.for_candidate(sent)),
        }
    }

    /// Refuses a call `ticket` does not cover, and builds what authorizes its attempts.
    fn gate<'a>(
        &'a self,
        ctx: &AiCallContext,
        ticket: &'a ConsentTicket,
        inputs: &[CandidateAiInput],
        check: &'a dyn AttemptCheck,
    ) -> Result<Gate<'a>, CandidateCallError> {
        let organization = ticket.organization_id();
        let covered = ctx.organization_id == organization.as_uuid()
            && inputs.iter().all(|input| {
                input.organization_id() == organization
                    && input.candidate_id() == ticket.candidate_id()
            });
        if !covered {
            return Err(CandidateCallError::TicketMismatch);
        }
        let Some(pool) = self.authorization.as_ref() else {
            // No database to authorize on: nothing may be sent.
            return Err(LlmError::NotConfigured.into());
        };
        Ok(Gate {
            pool,
            ticket,
            check,
        })
    }

    /// [`CredentialResolver::embedding_support`] of the configuration this gateway calls.
    pub async fn embedding_support(
        &self,
        tx: &mut TenantTx,
        lock: bool,
    ) -> Result<EmbeddingSupport, LlmError> {
        self.credentials.embedding_support(tx, lock).await
    }

    /// The calls an organization may start in one UTC minute (`LLM_RATE_PER_MINUTE`), which
    /// background work paces itself by.
    pub fn rate_per_minute(&self) -> u32 {
        self.settings.rate_per_minute
    }

    /// Embeds each input. Sanitization, the rate limit, the budget, credentials, and usage
    /// records apply exactly as for [`Self::complete`].
    pub async fn embed(
        &self,
        ctx: &AiCallContext,
        request: EmbedRequest,
    ) -> Result<Embeddings, LlmError> {
        let mut tally = self.tally(Operation::Embed);
        let result = self
            .run_embed(ctx, &request, &mut tally, None)
            .await
            .map_err(Stop::without_gate);
        let outcome = result
            .as_ref()
            .err()
            .map_or(UsageOutcome::Success, LlmError::outcome);
        self.finish(ctx, tally, outcome).await;
        result
    }

    fn tally(&self, operation: Operation) -> Tally {
        Tally {
            operation,
            started: self.clock.now(),
            config: None,
            usage: TokenUsage::default(),
            attempts: 0,
            truncated_inputs: 0,
            record_id: Uuid::new_v4(),
            sent: Vec::new(),
        }
    }

    fn limits(&self, estimate: u64) -> Limits {
        Limits {
            estimate,
            timeout: self.settings.request_timeout,
            retries: GatewaySettings::MAX_TRANSIENT_RETRIES,
        }
    }

    /// The transcription of a candidate's audio: the only way an audio reaches a provider
    /// (spec §7.10; ADR 0018 A5). It takes a ticket of the `interview_recording` consent; a
    /// ticket of another purpose, organization, or candidate is refused before anything is
    /// sent. It makes **at most one** provider request, bounded by
    /// [`MAX_TRANSCRIPTION_REQUEST`], authorized like every attempt of
    /// [`Self::complete_for_candidate`]: `check` is where the caller verifies its own state
    /// (for screening, the session and the remaining time of the message's attempt). The
    /// answer commits through [`crate::privacy::ai_audit::append`] as any completion does;
    /// the transcript belongs in no audit payload.
    pub async fn transcribe_for_candidate(
        &self,
        ctx: &AiCallContext,
        ticket: &ConsentTicket,
        audio: AudioInput,
        check: &dyn AttemptCheck,
    ) -> Result<CandidateCompletion<Transcript>, CandidateCallError> {
        if ticket.purpose() != Purpose::InterviewRecording
            || audio.organization_id != ticket.organization_id()
            || audio.candidate_id != ticket.candidate_id()
        {
            return Err(CandidateCallError::TicketMismatch);
        }
        let gate = self.gate(ctx, ticket, &[], check)?;
        // The audio enters the entry's keyed input digest by its own digest, as an image does.
        let digest = format!("sha256:{}", hex::encode(Sha256::digest(&audio.bytes)));
        let inputs = CanonicalInputs(canonical_inputs(std::iter::once((
            IMAGE_LABEL,
            digest.as_str(),
        ))));
        let mut tally = self.tally(Operation::Transcribe);
        let result = self.run_transcribe(ctx, audio, &mut tally, &gate).await;
        let sent = tally.sent;
        let (value, model, provider) = match result {
            Ok(answer) => answer,
            Err(stop) => return Err(stop.for_candidate(sent)),
        };
        Ok(CandidateCompletion {
            value,
            usage: tally.usage,
            model,
            provider,
            usage_record_id: tally.record_id,
            sent,
            ticket: ticket.clone(),
            llm_purpose: ctx.purpose,
            request_id: ctx.request_id.clone(),
            inputs,
        })
    }

    async fn run_transcribe(
        &self,
        ctx: &AiCallContext,
        audio: AudioInput,
        tally: &mut Tally,
        gate: &Gate<'_>,
    ) -> Result<(Transcript, String, ProviderKind), Stop> {
        let (config, provider) = self.resolve(ctx, tally).await?;
        // Capability first: a refusal costs no rate slot and no reservation.
        if !provider.supports_transcription() {
            return Err(LlmError::Unsupported {
                capability: "transcription",
            }
            .into());
        }
        let estimate = audio.token_estimate();
        if estimate > self.settings.max_input_tokens {
            return Err(LlmError::InputTooLarge {
                limit: self.settings.max_input_tokens,
            }
            .into());
        }
        self.take_rate_slot(ctx).await?;
        let request = ProviderTranscribeRequest {
            purpose: ctx.purpose,
            model: self.settings.transcription_model.clone(),
            audio,
        };
        let limits = Limits {
            estimate,
            timeout: self.settings.request_timeout.min(MAX_TRANSCRIPTION_REQUEST),
            retries: 0,
        };
        let answer = self
            .with_retries(
                ctx,
                tally,
                Some(gate),
                limits,
                || provider.transcribe(&config, &request),
                |answer| {
                    let mut usage = answer.usage;
                    if usage.total() == 0 {
                        usage.input = estimate;
                    }
                    (answer, usage, UsageOutcome::Success)
                },
            )
            .await?;
        let language = answer.language.or_else(|| request.audio.language());
        Ok((
            Transcript::cleaned(&answer.text, language),
            answer.model,
            config.provider,
        ))
    }

    async fn run_complete<T: DeserializeOwned>(
        &self,
        ctx: &AiCallContext,
        request: &StructuredRequest,
        image: Option<&ImagePayload>,
        tally: &mut Tally,
        gate: Option<&Gate<'_>>,
    ) -> Result<StructuredResponse<T>, Stop> {
        let (config, provider) = self.resolve(ctx, tally).await?;
        // Capability first: a refusal costs no rate slot and no reservation.
        if image.is_some() && !provider.supports_images() {
            return Err(LlmError::Unsupported {
                capability: "vision",
            }
            .into());
        }
        let image_tokens = image.map_or(0, |_| IMAGE_TOKEN_ESTIMATE);
        let nonce = Nonce::random();
        let max_chars = self.settings.max_untrusted_input_chars;
        let mut prompt = sanitize::render(
            &request.instructions,
            None,
            &request.untrusted,
            &nonce,
            max_chars,
        );
        tally.truncated_inputs = prompt.truncated_inputs;
        self.check_input_size(&prompt.instructions, &prompt.content, image_tokens)?;
        self.take_rate_slot(ctx).await?;

        let mut repaired = false;
        loop {
            let provider_request = ProviderRequest {
                purpose: ctx.purpose,
                model: config.model.clone(),
                instructions: prompt.instructions.clone(),
                content: prompt.content.clone(),
                image: image.cloned(),
                schema: request.schema.value().clone(),
                max_output_tokens: request.max_output_tokens,
            };
            let estimate = estimate_tokens(
                provider_request.instructions.chars().count()
                    + provider_request.content.chars().count(),
            )
            .saturating_add(u64::from(request.max_output_tokens))
            .saturating_add(image_tokens);
            let (decoded, model) = self
                .with_retries(
                    ctx,
                    tally,
                    gate,
                    self.limits(estimate),
                    || provider.complete(&config, &provider_request),
                    |answer| {
                        let decoded = decode_answer::<T>(&answer.output, &request.schema);
                        let outcome = if decoded.is_ok() {
                            UsageOutcome::Success
                        } else {
                            UsageOutcome::SchemaViolation
                        };
                        ((decoded, answer.model), answer.usage, outcome)
                    },
                )
                .await?;

            let violations = match decoded {
                Ok(value) => {
                    return Ok(StructuredResponse {
                        value,
                        usage: tally.usage,
                        model,
                        provider: config.provider,
                        usage_record_id: tally.record_id,
                    });
                }
                Err(violations) => violations,
            };
            if repaired {
                return Err(LlmError::SchemaViolation.into());
            }
            repaired = true;
            let notes = format!(
                "Your previous answer did not satisfy the required JSON Schema. Answer again \
                 with JSON that satisfies it. Problems found:\n{}",
                violations.join("\n")
            );
            prompt = sanitize::render(
                &request.instructions,
                Some(&notes),
                &request.untrusted,
                &nonce,
                max_chars,
            );
            self.check_input_size(&prompt.instructions, &prompt.content, image_tokens)?;
        }
    }

    async fn run_embed(
        &self,
        ctx: &AiCallContext,
        request: &EmbedRequest,
        tally: &mut Tally,
        gate: Option<&Gate<'_>>,
    ) -> Result<Embeddings, Stop> {
        let (config, provider) = self.resolve(ctx, tally).await?;
        // Capability first: a provider without embeddings needs no embedding model, and its
        // `Unsupported` must not cost a rate slot or a reservation.
        if !provider.supports_embeddings() {
            return Err(LlmError::Unsupported {
                capability: "embeddings",
            }
            .into());
        }
        let Some(configuration) = EmbeddingConfiguration::of(&config) else {
            return Err(LlmError::NotConfigured.into());
        };
        let max_chars = self.settings.max_untrusted_input_chars;
        let inputs: Vec<String> = request
            .inputs
            .iter()
            .map(|input| {
                let clean = sanitize::sanitize(&input.text, max_chars);
                tally.truncated_inputs += u32::from(clean.truncated);
                clean.text
            })
            .collect();
        let estimate = estimate_tokens(inputs.iter().map(|t| t.chars().count()).sum());
        if estimate > self.settings.max_input_tokens {
            return Err(LlmError::InputTooLarge {
                limit: self.settings.max_input_tokens,
            }
            .into());
        }
        self.take_rate_slot(ctx).await?;

        let mut vectors = Vec::with_capacity(inputs.len());
        let mut space: Option<(String, usize)> = None;
        for batch in inputs.chunks(provider.max_embed_inputs().max(1)) {
            let estimate = estimate_tokens(batch.iter().map(|t| t.chars().count()).sum());
            let provider_request = ProviderEmbedRequest {
                purpose: ctx.purpose,
                model: configuration.model.clone(),
                inputs: batch.to_vec(),
            };
            let answer = self
                .with_retries(
                    ctx,
                    tally,
                    gate,
                    self.limits(estimate),
                    || provider.embed(&config, &provider_request),
                    |answer| {
                        let usage = answer.usage;
                        let well_formed = answer.dimensions > 0
                            && answer.vectors.len() == provider_request.inputs.len()
                            && answer.vectors.iter().all(|v| v.len() == answer.dimensions);
                        let outcome = if well_formed {
                            UsageOutcome::Success
                        } else {
                            UsageOutcome::SchemaViolation
                        };
                        (well_formed.then_some(answer), usage, outcome)
                    },
                )
                .await?
                .ok_or(LlmError::SchemaViolation)?;
            // Every request of one call answers in one vector space.
            let answered = (answer.model, answer.dimensions);
            if space.get_or_insert_with(|| answered.clone()) != &answered {
                return Err(LlmError::SchemaViolation.into());
            }
            vectors.extend(answer.vectors);
        }
        let (model, dimensions) = space.unwrap_or((configuration.model.clone(), 0));
        Ok(Embeddings {
            vectors,
            model,
            dimensions,
            usage: tally.usage,
            provider: config.provider,
            config_digest: configuration.digest(dimensions),
        })
    }

    async fn resolve(
        &self,
        ctx: &AiCallContext,
        tally: &mut Tally,
    ) -> Result<(ProviderConfig, Arc<dyn LlmProvider>), LlmError> {
        let config = self
            .credentials
            .resolve(ctx.organization_id)
            .await?
            .ok_or(LlmError::NotConfigured)?;
        tally.config = Some(config.clone());
        let provider = self
            .providers
            .iter()
            .find(|p| p.kind() == config.provider)
            .cloned()
            .ok_or(LlmError::NotConfigured)?;
        Ok((config, provider))
    }

    fn check_input_size(
        &self,
        instructions: &str,
        content: &str,
        image_tokens: u64,
    ) -> Result<(), LlmError> {
        let tokens = estimate_tokens(instructions.chars().count() + content.chars().count())
            .saturating_add(image_tokens);
        if tokens > self.settings.max_input_tokens {
            return Err(LlmError::InputTooLarge {
                limit: self.settings.max_input_tokens,
            });
        }
        Ok(())
    }

    async fn take_rate_slot(&self, ctx: &AiCallContext) -> Result<(), LlmError> {
        let now = self.clock.now();
        let (window_start, next) = usage::rate_window(now);
        let taken = self
            .store
            .take_rate_slot(
                ctx.organization_id,
                window_start,
                self.settings.rate_per_minute,
            )
            .await?;
        if taken {
            Ok(())
        } else {
            Err(LlmError::RateLimited {
                retry_after: clock::until(now, next),
            })
        }
    }

    async fn reserve(&self, ctx: &AiCallContext, tokens: u64) -> Result<Reservation, LlmError> {
        let now = self.clock.now();
        let (window_start, next) = usage::budget_window(now);
        let reserved = self
            .store
            .reserve(
                ctx.organization_id,
                window_start,
                tokens,
                self.settings.monthly_token_budget,
            )
            .await?;
        match reserved {
            Some(_) => Ok(Reservation {
                store: self.store.clone(),
                organization_id: ctx.organization_id,
                window_start,
                tokens,
                pending: true,
            }),
            None => Err(LlmError::BudgetExhausted {
                resets_at: next,
                retry_after: clock::until(now, next),
            }),
        }
    }

    /// One provider request, bounded by the request timeout, with transient failures retried at
    /// most [`GatewaySettings::MAX_TRANSIENT_RETRIES`] times.
    ///
    /// Every request, the first and each retry, goes through the same steps (ADR 0004 §2): it
    /// reserves its own tokens, is authorized by `gate` when there is one, and only then is
    /// handed to the adapter, with nothing awaited in between. Its reservation is settled to the
    /// usage it reported, failed requests included; a refused or failed authorization releases
    /// it. `inspect` processes each provider answer so its validation outcome can be recorded
    /// before returning it. `tally.usage` accumulates the capped reported usage.
    async fn with_retries<'a, R, A>(
        &'a self,
        ctx: &AiCallContext,
        tally: &mut Tally,
        gate: Option<&Gate<'_>>,
        limits: Limits,
        call: impl Fn() -> crate::ai::BoxFuture<'a, Result<R, ProviderError>>,
        inspect: impl Fn(R) -> (A, TokenUsage, UsageOutcome),
    ) -> Result<A, Stop> {
        let mut retry = 0;
        loop {
            let held = self.reserve(ctx, limits.estimate).await?;
            if let Some(gate) = gate
                && let Err(stop) = self.authorize(gate).await
            {
                // Settlement reports its own failure. Preserve the authorization decision.
                let _ = held.settle(0).await;
                return Err(stop);
            }
            let started = self.clock.now();
            tally.attempts += 1;
            let outcome = tokio::select! {
                biased;
                outcome = call() => outcome,
                () = self.clock.sleep(limits.timeout) => {
                    Err(ProviderError::from(LlmError::Timeout))
                }
            };
            let outcome = outcome.map(&inspect);
            let (billed, usage_outcome) = match &outcome {
                Ok((_, usage, outcome)) => (clamp(*usage), *outcome),
                Err(failure) => (clamp(failure.billed), failure.error.outcome()),
            };
            tally.usage.add(billed);
            let settled = held.settle(billed.total()).await;
            if gate.is_some() {
                let attempt = Tally {
                    operation: tally.operation,
                    started,
                    config: tally.config.clone(),
                    usage: billed,
                    attempts: 1,
                    truncated_inputs: tally.truncated_inputs,
                    record_id: Uuid::new_v4(),
                    sent: Vec::new(),
                };
                let id = self
                    .record_usage(ctx, attempt, usage_outcome)
                    .await
                    .map_err(|_| Stop::AccountingUnavailable)?;
                tally.sent.push(id);
                tally.record_id = id;
                settled.map_err(|_| Stop::AccountingUnavailable)?;
            } else {
                settled?;
            }
            let err = match outcome {
                Ok((answer, _, _)) => return Ok(answer),
                Err(failure) => failure.error,
            };
            let waits_too_long = matches!(
                err,
                LlmError::ProviderRateLimited { retry_after: Some(retry_after) }
                    if retry_after > GatewaySettings::MAX_RETRY_AFTER
            );
            if !err.is_transient() || waits_too_long || retry >= limits.retries {
                return Err(err.into());
            }
            self.clock.sleep(self.backoff(retry, &err)).await;
            retry += 1;
        }
    }

    /// Decides whether one outbound attempt may be sent, in one short transaction that commits
    /// before it returns (ADR 0004 §2): the candidate row is locked first, the consent must be
    /// active and still the ticket's, then the caller's `check` runs on the same transaction,
    /// and the expiry is judged once more after its locks, immediately before the commit.
    async fn authorize(&self, gate: &Gate<'_>) -> Result<(), Stop> {
        let ticket = gate.ticket;
        let scope = TenantScope::new(ticket.organization_id());
        let mut tx =
            TenantTx::begin_guarded(gate.pool, &scope, self.settings.authorization_lock_timeout)
                .await
                .map_err(Stop::Unavailable)?;
        let clock = || self.clock.now();
        let decide = |result| match result {
            Ok(proof) => Ok(proof),
            Err(
                ConsentError::NoActiveConsent { .. }
                | ConsentError::CandidateAnonymized
                | ConsentError::NotFound,
            ) => Err(Stop::Refused(RefusalReason::Consent)),
            Err(ConsentError::Database(err)) => Err(Stop::Unavailable(err)),
            Err(ConsentError::ProofFromAnotherTransaction) => {
                Err(Stop::Refused(RefusalReason::Consent))
            }
        };
        let proof = decide(
            require_active_consent_at(
                &mut tx,
                ticket.business_unit_id(),
                ticket.candidate_id(),
                ticket.purpose(),
                &clock,
            )
            .await,
        )?;
        if proof.consent_id() != ticket.consent_id() {
            return Err(Stop::Refused(RefusalReason::Consent));
        }
        match gate.check.check(&mut tx, &proof).await {
            Ok(()) => {}
            Err(AttemptRefusal::Refused(reason)) => {
                return Err(Stop::Refused(RefusalReason::Feature(reason)));
            }
            Err(AttemptRefusal::Unavailable(err)) => return Err(Stop::Unavailable(err)),
        }
        // Every lock of the authorization is held now: judge the grant at this moment.
        let last = decide(
            require_active_consent_at(
                &mut tx,
                ticket.business_unit_id(),
                ticket.candidate_id(),
                ticket.purpose(),
                &clock,
            )
            .await,
        )?;
        if last.consent_id() != ticket.consent_id() {
            return Err(Stop::Refused(RefusalReason::Consent));
        }
        tx.commit().await.map_err(Stop::Unavailable)
    }

    /// `base * 2^retry` plus a random jitter of up to the same amount, and never less than the
    /// provider's `Retry-After`.
    fn backoff(&self, retry: u32, err: &LlmError) -> Duration {
        let step = self
            .settings
            .backoff_base
            .saturating_mul(1 << retry.min(16));
        let fraction = f64::from(uuid::Uuid::new_v4().as_u128() as u32) / f64::from(u32::MAX);
        let delay = step.saturating_add(step.mul_f64(fraction));
        match err {
            LlmError::ProviderRateLimited {
                retry_after: Some(retry_after),
            } => delay.max(*retry_after),
            _ => delay,
        }
    }

    /// Writes the call's usage record and log line. Returns the record's ID.
    async fn finish(&self, ctx: &AiCallContext, tally: Tally, outcome: UsageOutcome) -> Uuid {
        let id = tally.record_id;
        // Other calls keep best-effort accounting even if the answer was already paid for.
        let _ = self.record_usage(ctx, tally, outcome).await;
        id
    }

    async fn record_usage(
        &self,
        ctx: &AiCallContext,
        tally: Tally,
        outcome: UsageOutcome,
    ) -> Result<Uuid, DbError> {
        self.write_usage(&self.usage_record(ctx, tally, outcome))
            .await
    }

    fn usage_record(
        &self,
        ctx: &AiCallContext,
        tally: Tally,
        outcome: UsageOutcome,
    ) -> UsageRecord {
        let now = self.clock.now();
        let transcription_model = &self.settings.transcription_model;
        let record = UsageRecord {
            id: tally.record_id,
            organization_id: ctx.organization_id,
            purpose: ctx.purpose,
            operation: tally.operation,
            provider: tally.config.as_ref().map(|c| c.provider),
            model: tally.config.map(|c| match tally.operation {
                Operation::Structured => c.model,
                Operation::Embed => c.embedding_model.unwrap_or(c.model),
                Operation::Transcribe => transcription_model.clone(),
            }),
            input_tokens: tally.usage.input,
            output_tokens: tally.usage.output,
            attempts: tally.attempts,
            truncated_inputs: tally.truncated_inputs,
            duration: clock::until(tally.started, now),
            outcome,
            request_id: ctx.request_id.clone(),
            occurred_at: now,
        };
        tracing::info!(
            organization_id = %record.organization_id,
            purpose = record.purpose,
            operation = record.operation.as_str(),
            provider = record.provider.map(|p| p.as_str()),
            model = record.model.as_deref(),
            input_tokens = record.input_tokens,
            output_tokens = record.output_tokens,
            attempts = record.attempts,
            truncated_inputs = record.truncated_inputs,
            duration_ms = u64::try_from(record.duration.as_millis()).unwrap_or(u64::MAX),
            outcome = record.outcome.as_str(),
            request_id = record.request_id.as_str(),
            "llm call finished"
        );
        record
    }

    async fn write_usage(&self, record: &UsageRecord) -> Result<Uuid, DbError> {
        if let Err(err) = self.store.record(record).await {
            tracing::error!(
                organization_id = %record.organization_id,
                request_id = record.request_id.as_str(),
                error = %err,
                "llm usage record could not be written"
            );
            return Err(err);
        }
        Ok(record.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_default_and_parse() {
        assert_eq!(
            GatewaySettings::from_lookup(|_| None).unwrap(),
            GatewaySettings::default()
        );
        let parsed = GatewaySettings::from_lookup(|name| match name {
            "LLM_RATE_PER_MINUTE" => Some("5".into()),
            "LLM_MONTHLY_TOKEN_BUDGET" => Some("1000".into()),
            "LLM_REQUEST_TIMEOUT_SECS" => Some("7".into()),
            _ => None,
        })
        .unwrap();
        assert_eq!(parsed.rate_per_minute, 5);
        assert_eq!(parsed.monthly_token_budget, 1000);
        assert_eq!(parsed.request_timeout, Duration::from_secs(7));
        assert_eq!(
            GatewaySettings::from_lookup(|name| (name == "LLM_RATE_PER_MINUTE").then(|| "0".into())),
            Err(ConfigError::Invalid {
                name: "LLM_RATE_PER_MINUTE"
            })
        );
    }
}
