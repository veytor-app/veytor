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
//! 5. validate the answer against the schema; on failure, make one repair attempt with the
//!    violations added to the instructions (`SchemaViolation` when that fails too).
//!
//! Every call, successful or not, writes one usage record and one log line, with IDs, names,
//! counts, and the duration only.

use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use serde::de::DeserializeOwned;
use serde_json::Value;
use uuid::Uuid;

use crate::ai::candidate::{
    CandidateCallError, CandidateCompletion, CandidateRequest, CanonicalInputs,
};
use crate::ai::clock::{self, Clock};
use crate::ai::credentials::{CredentialResolver, ProviderConfig};
use crate::ai::provider::{
    LlmProvider, ProviderEmbedRequest, ProviderError, ProviderRequest, estimate_tokens,
};
use crate::ai::sanitize::{self, Nonce};
use crate::ai::usage::{self, Operation, UsageOutcome, UsageRecord, UsageStore};
use crate::ai::{
    AiCallContext, EmbedRequest, Embeddings, LlmError, StructuredRequest, StructuredResponse,
    TokenUsage, UntrustedInput,
};
use crate::config::{ConfigError, env_lookup, parse_var};
use crate::db::DbError;
use crate::privacy::ai_audit::canonical_inputs;
use crate::privacy::guard::ConsentTicket;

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
        })
    }
}

/// The only way Talvoro code calls an LLM. Cheap to clone.
#[derive(Clone)]
pub struct LlmGateway {
    settings: GatewaySettings,
    credentials: Arc<dyn CredentialResolver>,
    store: Arc<dyn UsageStore>,
    clock: Arc<dyn Clock>,
    providers: Vec<Arc<dyn LlmProvider>>,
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
    /// What the provider has billed so far; a dropped call settles this, not zero.
    billed: u64,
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
            self.billed,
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

/// The outcome of one attempt with its retries, and the usage every request of it reported.
struct Attempt<R> {
    result: Result<R, LlmError>,
    billed: TokenUsage,
}

impl LlmGateway {
    pub fn new(
        settings: GatewaySettings,
        credentials: Arc<dyn CredentialResolver>,
        store: Arc<dyn UsageStore>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            settings,
            credentials,
            store,
            clock,
            providers: Vec::new(),
        }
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
        let mut tally = self.tally(Operation::Structured);
        let result = self.run_complete(ctx, &request, &mut tally).await;
        let tracked = TrackedCall {
            usage_record_id: tally.record_id,
            provider: tally.config.as_ref().map(|config| config.provider),
            model: tally.config.as_ref().map(|config| config.model.clone()),
        };
        let recorded = self.finish(ctx, tally, result.as_ref().err()).await;
        debug_assert_eq!(recorded, tracked.usage_record_id);
        (result, tracked)
    }

    /// A structured completion over candidate data: the only way candidate data reaches a
    /// provider (consent and privacy spec §7.2). `ticket` is the consent that covered the read of
    /// every input. A ticket of another organization than `ctx`, or an input read for another
    /// candidate or organization than the ticket's, is refused before anything is sent
    /// ([`CandidateCallError::TicketMismatch`]). Otherwise the call runs exactly as
    /// [`Self::complete`], and the answer carries the ticket, the usage record's ID, and the
    /// canonical inputs the commit needs.
    pub async fn complete_for_candidate<T: DeserializeOwned>(
        &self,
        ctx: &AiCallContext,
        ticket: &ConsentTicket,
        request: CandidateRequest,
    ) -> Result<CandidateCompletion<T>, CandidateCallError> {
        let organization = ticket.organization_id();
        let covered = ctx.organization_id == organization.as_uuid()
            && request.inputs.iter().all(|input| {
                input.organization_id() == organization
                    && input.candidate_id() == ticket.candidate_id()
            });
        if !covered {
            return Err(CandidateCallError::TicketMismatch);
        }
        let inputs = CanonicalInputs(canonical_inputs(
            request
                .inputs
                .iter()
                .map(|input| (input.label().as_str(), input.text())),
        ));
        let structured = StructuredRequest {
            instructions: request.instructions,
            untrusted: request
                .inputs
                .iter()
                .map(|input| UntrustedInput::new(input.label(), input.text()))
                .collect(),
            schema: request.schema,
            max_output_tokens: request.max_output_tokens,
        };
        let mut tally = self.tally(Operation::Structured);
        let result = self.run_complete(ctx, &structured, &mut tally).await;
        let usage_record_id = self.finish(ctx, tally, result.as_ref().err()).await;
        let response: StructuredResponse<T> = result?;
        Ok(CandidateCompletion {
            value: response.value,
            usage: response.usage,
            model: response.model,
            provider: response.provider,
            usage_record_id,
            ticket: ticket.clone(),
            llm_purpose: ctx.purpose,
            request_id: ctx.request_id.clone(),
            inputs,
        })
    }

    /// Embeds each input. Sanitization, the rate limit, the budget, credentials, and usage
    /// records apply exactly as for [`Self::complete`].
    pub async fn embed(
        &self,
        ctx: &AiCallContext,
        request: EmbedRequest,
    ) -> Result<Embeddings, LlmError> {
        let mut tally = self.tally(Operation::Embed);
        let result = self.run_embed(ctx, &request, &mut tally).await;
        self.finish(ctx, tally, result.as_ref().err()).await;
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
        }
    }

    async fn run_complete<T: DeserializeOwned>(
        &self,
        ctx: &AiCallContext,
        request: &StructuredRequest,
        tally: &mut Tally,
    ) -> Result<StructuredResponse<T>, LlmError> {
        let (config, provider) = self.resolve(ctx, tally).await?;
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
        self.check_input_size(&prompt.instructions, &prompt.content)?;
        self.take_rate_slot(ctx).await?;

        let mut repaired = false;
        loop {
            let provider_request = ProviderRequest {
                purpose: ctx.purpose,
                model: config.model.clone(),
                instructions: prompt.instructions.clone(),
                content: prompt.content.clone(),
                schema: request.schema.value().clone(),
                max_output_tokens: request.max_output_tokens,
            };
            let estimate = estimate_tokens(
                provider_request.instructions.chars().count()
                    + provider_request.content.chars().count(),
            )
            .saturating_add(u64::from(request.max_output_tokens));
            let mut held = self.reserve(ctx, estimate).await?;
            let attempt = self
                .with_retries(
                    tally,
                    &mut held,
                    || provider.complete(&config, &provider_request),
                    |answer| answer.usage,
                )
                .await;
            tally.usage.add(attempt.billed);
            held.settle(attempt.billed.total()).await?;
            let answer = attempt.result?;

            let violations = match serde_json::from_str::<Value>(&answer.output) {
                Err(_) => vec!["- the answer is not valid JSON".to_owned()],
                Ok(value) => {
                    let violations = request.schema.violations(&value);
                    if violations.is_empty() {
                        match serde_json::from_value::<T>(value) {
                            Ok(value) => {
                                return Ok(StructuredResponse {
                                    value,
                                    usage: tally.usage,
                                    model: answer.model,
                                    provider: config.provider,
                                    usage_record_id: tally.record_id,
                                });
                            }
                            Err(_) => vec![
                                "- the answer satisfies the schema but not the expected type"
                                    .to_owned(),
                            ],
                        }
                    } else {
                        violations
                    }
                }
            };
            if repaired {
                return Err(LlmError::SchemaViolation);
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
            self.check_input_size(&prompt.instructions, &prompt.content)?;
        }
    }

    async fn run_embed(
        &self,
        ctx: &AiCallContext,
        request: &EmbedRequest,
        tally: &mut Tally,
    ) -> Result<Embeddings, LlmError> {
        let (config, provider) = self.resolve(ctx, tally).await?;
        // Capability first: a provider without embeddings needs no embedding model, and its
        // `Unsupported` must not cost a rate slot or a reservation.
        if !provider.supports_embeddings() {
            return Err(LlmError::Unsupported {
                capability: "embeddings",
            });
        }
        let Some(model) = config.embedding_model.clone() else {
            return Err(LlmError::NotConfigured);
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
            });
        }
        self.take_rate_slot(ctx).await?;

        let provider_request = ProviderEmbedRequest {
            purpose: ctx.purpose,
            model,
            inputs,
        };
        let mut held = self.reserve(ctx, estimate).await?;
        let attempt = self
            .with_retries(
                tally,
                &mut held,
                || provider.embed(&config, &provider_request),
                |answer| answer.usage,
            )
            .await;
        tally.usage.add(attempt.billed);
        held.settle(attempt.billed.total()).await?;
        let answer = attempt.result?;

        let well_formed = answer.vectors.len() == provider_request.inputs.len()
            && answer.vectors.iter().all(|v| v.len() == answer.dimensions);
        if !well_formed {
            return Err(LlmError::SchemaViolation);
        }
        Ok(Embeddings {
            vectors: answer.vectors,
            model: answer.model,
            dimensions: answer.dimensions,
            usage: tally.usage,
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

    fn check_input_size(&self, instructions: &str, content: &str) -> Result<(), LlmError> {
        let tokens = estimate_tokens(instructions.chars().count() + content.chars().count());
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
                billed: 0,
                pending: true,
            }),
            None => Err(LlmError::BudgetExhausted {
                resets_at: next,
                retry_after: clock::until(now, next),
            }),
        }
    }

    /// One provider request, bounded by the request timeout, with transient failures retried at
    /// most [`GatewaySettings::MAX_TRANSIENT_RETRIES`] times. `billed` sums the (capped) usage
    /// reported by every request, failed ones included.
    /// Runs `call` with bounded retries. After each attempt, `held` learns what has been billed
    /// so far, so a call dropped mid-retry settles that usage.
    async fn with_retries<'a, R, F, U>(
        &'a self,
        tally: &mut Tally,
        held: &mut Reservation,
        call: F,
        usage: U,
    ) -> Attempt<R>
    where
        F: Fn() -> crate::ai::BoxFuture<'a, Result<R, ProviderError>>,
        U: Fn(&R) -> TokenUsage,
    {
        let mut billed = TokenUsage::default();
        let mut retry = 0;
        loop {
            tally.attempts += 1;
            let outcome = tokio::select! {
                biased;
                outcome = call() => outcome,
                () = self.clock.sleep(self.settings.request_timeout) => {
                    Err(ProviderError::from(LlmError::Timeout))
                }
            };
            let err = match outcome {
                Ok(answer) => {
                    billed.add(clamp(usage(&answer)));
                    return Attempt {
                        result: Ok(answer),
                        billed,
                    };
                }
                Err(failure) => {
                    billed.add(clamp(failure.billed));
                    held.billed = billed.total();
                    failure.error
                }
            };
            let waits_too_long = matches!(
                err,
                LlmError::ProviderRateLimited { retry_after: Some(retry_after) }
                    if retry_after > GatewaySettings::MAX_RETRY_AFTER
            );
            if !err.is_transient()
                || waits_too_long
                || retry >= GatewaySettings::MAX_TRANSIENT_RETRIES
            {
                return Attempt {
                    result: Err(err),
                    billed,
                };
            }
            self.clock.sleep(self.backoff(retry, &err)).await;
            retry += 1;
        }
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
    async fn finish(&self, ctx: &AiCallContext, tally: Tally, error: Option<&LlmError>) -> Uuid {
        let now = self.clock.now();
        let outcome = error.map_or(UsageOutcome::Success, LlmError::outcome);
        let record = UsageRecord {
            id: tally.record_id,
            organization_id: ctx.organization_id,
            purpose: ctx.purpose,
            operation: tally.operation,
            provider: tally.config.as_ref().map(|c| c.provider),
            model: tally.config.map(|c| match tally.operation {
                Operation::Structured => c.model,
                Operation::Embed => c.embedding_model.unwrap_or(c.model),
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
        if let Err(err) = self.store.record(&record).await {
            // The answer is already paid for; a lost record must not turn it into a failure.
            tracing::error!(
                organization_id = %record.organization_id,
                request_id = record.request_id.as_str(),
                error = %err,
                "llm usage record could not be written"
            );
        }
        record.id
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
