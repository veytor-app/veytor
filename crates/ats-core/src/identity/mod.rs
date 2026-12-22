//! Proof of control of a phone number (ADR 0010 section 5): the code channel seam, the derived
//! one-time code and the leaky buckets that bound requests and guesses.
//!
//! - [`challenge`]: issuing a challenge inside the issue bucket and the number lock.
//! - [`delivery`]: the claim, the quota reservation, the dispatch authorization and the outcome.
//! - [`channel`]: [`CodeChannel`], the typed [`CodeMessage`], the unavailable Community default and
//!   the recording channel that serves every test.
//!
//! The code and the recovery handle are derived by [`crate::candidates::identity::DigestKeys`].

pub mod challenge;
pub mod channel;
pub mod cleanup;
pub mod delivery;
pub mod enroll;
pub mod notice;
pub mod recovery;
pub mod send;
pub mod verify;

pub use channel::{
    CodeChannel, CodeMessage, CodeSendError, RecordedCode, RecordingCodeChannel, Sent,
    UnavailableCodeChannel,
};
