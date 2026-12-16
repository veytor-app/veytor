//! Completions over candidate data (consent and privacy spec §7.2; ADR 0004 §2).
//!
//! [`crate::ai::LlmGateway::complete_for_candidate`] is the only way a
//! [`CandidateAiInput`] reaches a provider. It takes the [`ConsentTicket`] of the consent that
//! covered the read, and refuses a ticket of another organization or candidate. Its answer, a
//! [`CandidateCompletion`], keeps that ticket and the canonical form of the inputs, so the commit
//! ([`crate::privacy::ai_audit::commit`]) can check the consent again and compute the input
//! digest without the inputs ever being stored.

use std::fmt;

use uuid::Uuid;

use crate::ai::{JsonSchema, LlmError, ProviderKind, TokenUsage};
use crate::privacy::ai_inputs::CandidateAiInput;
use crate::privacy::guard::ConsentTicket;

/// A structured completion over candidate data.
#[derive(Clone)]
pub struct CandidateRequest {
    /// Trusted text written by Veytor developers (the system prompt).
    pub instructions: String,
    /// The candidate data, each read with a proof of the ticket's consent.
    pub inputs: Vec<CandidateAiInput>,
    /// The JSON Schema the answer must satisfy.
    pub schema: JsonSchema,
    pub max_output_tokens: u32,
}

impl fmt::Debug for CandidateRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CandidateRequest")
            .field("instructions_chars", &self.instructions.chars().count())
            .field("inputs", &self.inputs)
            .field("max_output_tokens", &self.max_output_tokens)
            .finish_non_exhaustive()
    }
}

/// Why a completion over candidate data failed.
#[derive(Debug, thiserror::Error)]
pub enum CandidateCallError {
    /// The ticket is of another organization than the call, or an input was read for another
    /// candidate or organization than the ticket's. Nothing was sent and no usage was recorded.
    #[error("the consent ticket does not cover this call")]
    TicketMismatch,
    #[error(transparent)]
    Llm(#[from] LlmError),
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
    /// The gateway usage record of the call.
    pub usage_record_id: Uuid,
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
