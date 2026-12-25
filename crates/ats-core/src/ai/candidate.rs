//! Completions and embeddings over candidate data (consent and privacy spec §7.2; ADR 0004 §2).
//!
//! [`crate::ai::LlmGateway::complete_for_candidate`] is the only way a
//! [`CandidateAiInput`] reaches a provider. It takes the [`ConsentTicket`] of the consent that
//! covered the read, and refuses a ticket of another organization or candidate. Its answer, a
//! [`CandidateCompletion`], keeps that ticket and the canonical form of the inputs, so the commit
//! ([`crate::privacy::ai_audit::commit`]) can check the consent again and compute the input
//! digest without the inputs ever being stored.

use std::fmt;

use uuid::Uuid;

use crate::ai::{
    BoxFuture, Embeddings, JsonSchema, LlmError, ProviderKind, TokenUsage, UntrustedImage,
};
use crate::db::DbError;
use crate::privacy::ai_inputs::CandidateAiInput;
use crate::privacy::guard::{ConsentProof, ConsentTicket};
use crate::tenancy::TenantTx;

/// A structured completion over candidate data.
#[derive(Clone)]
pub struct CandidateRequest {
    /// Trusted text written by Veytor developers (the system prompt).
    pub instructions: String,
    /// The candidate data, each read with a proof of the ticket's consent.
    pub inputs: Vec<CandidateAiInput>,
    /// At most one image of the candidate, with the document the call reads it from.
    pub image: Option<CandidateImage>,
    /// The JSON Schema the answer must satisfy.
    pub schema: JsonSchema,
    pub max_output_tokens: u32,
}

impl fmt::Debug for CandidateRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CandidateRequest")
            .field("instructions_chars", &self.instructions.chars().count())
            .field("inputs", &self.inputs)
            .field("image", &self.image)
            .field("max_output_tokens", &self.max_output_tokens)
            .finish_non_exhaustive()
    }
}

/// The image input of a call, and the document the caller means to read. The gateway refuses an
/// image of another document, candidate, organization, or consent than the call's.
#[derive(Debug, Clone)]
pub struct CandidateImage {
    pub image: UntrustedImage,
    pub source_document: Uuid,
}

/// Why a completion over candidate data failed.
#[derive(Debug, thiserror::Error)]
pub enum CandidateCallError {
    /// The ticket is of another organization than the call, or an input was read for another
    /// candidate or organization than the ticket's. Nothing was sent and no usage was recorded.
    #[error("the consent ticket does not cover this call")]
    TicketMismatch,
    /// An embedding call with nothing to embed. Nothing was sent.
    #[error("there is nothing to embed")]
    NoInputs,
    /// An outbound attempt was refused by its authorization (ADR 0004 §2, every outbound
    /// attempt is authorized again). Nothing was sent by the refused attempt. `sent` lists the
    /// usage IDs of the attempts already sent, in dispatch order: empty when the call refused
    /// before sending anything.
    #[error("an outbound attempt was refused: {reason}")]
    AttemptRefused {
        reason: RefusalReason,
        sent: Vec<Uuid>,
    },
    /// The authorization of an attempt could not be decided (database unavailable, lock
    /// timeout) after an attempt was already sent. The call makes no further attempt; `sent`
    /// lists the usage IDs of the attempts already sent. Before any attempt was sent the same
    /// failure is a retryable [`LlmError::Storage`].
    #[error("the authorization of an outbound attempt could not be decided")]
    AuthorizationUnavailable { sent: Vec<Uuid> },
    /// Accounting failed after dispatch. The call makes no further attempt and reports only
    /// usage IDs whose records committed.
    #[error("the usage of a dispatched candidate attempt could not be accounted for")]
    AccountingUnavailable { sent: Vec<Uuid> },
    /// A gateway error after dispatch, with committed usage IDs in dispatch order. The caller
    /// must finalize the original call using these IDs before considering another call.
    #[error("{cause}")]
    AfterDispatch {
        #[source]
        cause: LlmError,
        sent: Vec<Uuid>,
    },
    #[error(transparent)]
    Llm(#[from] LlmError),
}

/// Vectors over candidate data, one per input in order, with what their audit row records.
#[derive(Clone)]
pub struct CandidateEmbeddings {
    pub embeddings: Embeddings,
    /// The usage record of the last request of the call.
    pub usage_record_id: Uuid,
    /// The committed usage record IDs of all dispatched requests, in dispatch order.
    pub sent: Vec<Uuid>,
    pub(crate) ticket: ConsentTicket,
    pub(crate) llm_purpose: &'static str,
    pub(crate) request_id: String,
    pub(crate) inputs: CanonicalInputs,
}

impl CandidateEmbeddings {
    /// The consent the call began under.
    pub fn ticket(&self) -> &ConsentTicket {
        &self.ticket
    }
}

/// `Debug` never shows the vectors, which are derived from candidate data.
impl fmt::Debug for CandidateEmbeddings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CandidateEmbeddings")
            .field("vectors", &self.embeddings.vectors.len())
            .field("model", &self.embeddings.model)
            .field("dimensions", &self.embeddings.dimensions)
            .field("usage_record_id", &self.usage_record_id)
            .field("ticket", &self.ticket)
            .finish_non_exhaustive()
    }
}

/// Why an attempt was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RefusalReason {
    /// The consent was withdrawn, expired, or replaced by a new grant.
    #[error("consent")]
    Consent,
    /// The binding of the call's inputs to their source no longer holds (ADR 0016 A3).
    #[error("superseded")]
    Superseded,
    /// The caller's own check refused, with its own stable reason.
    #[error("{0}")]
    Feature(&'static str),
}

/// What a caller's [`AttemptCheck`] answers when it does not let the attempt continue.
#[derive(Debug)]
pub enum AttemptRefusal {
    /// The feature's state no longer allows the attempt.
    Refused(&'static str),
    /// The check could not read the state it needs: the attempt is not authorized, and the
    /// failure is not a refusal.
    Unavailable(DbError),
}

/// One more check a feature adds to the consent check of every outbound attempt. It can only
/// narrow: it runs after the consent check passed, in the same transaction, with the candidate
/// row already locked (ADR 0004 §2). It never opens a transaction or acquires a connection.
pub trait AttemptCheck: Send + Sync {
    fn check<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        proof: &'a ConsentProof,
    ) -> BoxFuture<'a, Result<(), AttemptRefusal>>;
}

/// The check of a feature with nothing to add to the consent check.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoFurtherCheck;

impl AttemptCheck for NoFurtherCheck {
    fn check<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _proof: &'a ConsentProof,
    ) -> BoxFuture<'a, Result<(), AttemptRefusal>> {
        Box::pin(async { Ok(()) })
    }
}

/// The canonical form of a call's inputs (see [`crate::privacy::ai_audit::canonical_inputs`]).
/// Held in memory between the call and the commit, for the input digest; never stored.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct CanonicalInputs(pub(crate) Vec<u8>);

impl fmt::Debug for CanonicalInputs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CanonicalInputs({} bytes)", self.0.len())
    }
}

/// A validated answer over candidate data, with what its audit row records.
///
/// `Debug` never shows `value`: it is model output and may quote the candidate.
#[derive(Clone)]
pub struct CandidateCompletion<T> {
    pub value: T,
    pub usage: TokenUsage,
    pub model: String,
    pub provider: ProviderKind,
    /// The usage record for the attempt that returned this answer.
    pub usage_record_id: Uuid,
    /// The committed usage record IDs of all dispatched attempts, in dispatch order.
    pub sent: Vec<Uuid>,
    pub(crate) ticket: ConsentTicket,
    pub(crate) llm_purpose: &'static str,
    pub(crate) request_id: String,
    pub(crate) inputs: CanonicalInputs,
}

impl<T> CandidateCompletion<T> {
    /// The consent the call began under.
    pub fn ticket(&self) -> &ConsentTicket {
        &self.ticket
    }

    /// The gateway purpose of the call.
    pub fn llm_purpose(&self) -> &'static str {
        self.llm_purpose
    }
}

impl<T> fmt::Debug for CandidateCompletion<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CandidateCompletion")
            .field("value", &format_args!("[REDACTED]"))
            .field("usage", &self.usage)
            .field("model", &self.model)
            .field("provider", &self.provider)
            .field("usage_record_id", &self.usage_record_id)
            .field("ticket", &self.ticket)
            .field("llm_purpose", &self.llm_purpose)
            .field("inputs", &self.inputs)
            .finish()
    }
}
