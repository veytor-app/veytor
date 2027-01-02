//! A candidate's voice for transcription (spec §7.10; ADR 0018 A5).

use std::fmt;
use std::sync::Arc;

use crate::ids::{CandidateId, OrganizationId};

/// The longest a single provider request for a transcription may take (ADR 0018 A5).
pub const MAX_TRANSCRIPTION_REQUEST: std::time::Duration = std::time::Duration::from_secs(60);

/// The budget of one second of audio, in equivalent input tokens (ADR 0018 A5).
pub const AUDIO_TOKENS_PER_SECOND: u64 = 50;

/// The audio containers a provider is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioMediaType {
    /// Ogg with Opus, what a WhatsApp voice note is.
    Ogg,
    /// WebM with Opus, what a browser records in the interview room.
    Webm,
}

impl AudioMediaType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ogg => "audio/ogg",
            Self::Webm => "audio/webm",
        }
    }

    /// The name a provider is given the file under; it says the container and nothing else.
    pub fn file_name(self) -> &'static str {
        match self {
            Self::Ogg => "audio.ogg",
            Self::Webm => "audio.webm",
        }
    }
}

/// What an audio is (ADR 0026 A7). Only the fake reads it: no real adapter sends, logs or
/// records anything of it.
///
/// `Debug` never shows the job title.
#[derive(Clone, PartialEq, Eq)]
pub enum AudioSubject {
    ScreeningMessage,
    InterviewTurn {
        job_title: String,
        /// The official or practice attempt, from 1.
        attempt: u16,
        /// The number of the answer in its attempt, from 1. A retry of a turn repeats it.
        answer: u16,
    },
}

impl fmt::Debug for AudioSubject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ScreeningMessage => f.write_str("ScreeningMessage"),
            Self::InterviewTurn {
                attempt, answer, ..
            } => f
                .debug_struct("InterviewTurn")
                .field("attempt", attempt)
                .field("answer", answer)
                .finish_non_exhaustive(),
        }
    }
}

/// One audio of one candidate. The gateway refuses it under a consent ticket of another
/// candidate or organization.
///
/// `Debug` shows sizes and the kind of subject, never the audio or a job title.
#[derive(Clone, PartialEq, Eq)]
pub struct AudioInput {
    pub organization_id: OrganizationId,
    pub candidate_id: CandidateId,
    pub bytes: Arc<[u8]>,
    pub media_type: AudioMediaType,
    /// The duration, rounded up. The budget is reserved from it.
    pub seconds: u32,
    /// A locale or language tag, such as `pt-BR`.
    pub language_hint: Option<String>,
    pub subject: AudioSubject,
}

impl AudioInput {
    /// The equivalent input tokens of this audio: what is reserved, and what is counted when
    /// the provider reports no usage.
    pub fn token_estimate(&self) -> u64 {
        (u64::from(self.seconds) * AUDIO_TOKENS_PER_SECOND).max(1)
    }

    /// The primary language subtag of the hint, when it is one.
    pub fn language(&self) -> Option<String> {
        let primary = self.language_hint.as_deref()?.split(['-', '_']).next()?;
        ((2..=3).contains(&primary.len()) && primary.bytes().all(|b| b.is_ascii_alphabetic()))
            .then(|| primary.to_ascii_lowercase())
    }
}

impl fmt::Debug for AudioInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AudioInput")
            .field("bytes", &self.bytes.len())
            .field("media_type", &self.media_type.as_str())
            .field("seconds", &self.seconds)
            .field("language_hint", &self.language_hint)
            .field("subject", &self.subject)
            .finish_non_exhaustive()
    }
}

/// What a provider heard. The text is untrusted candidate data.
///
/// `Debug` never shows the text.
#[derive(Clone, PartialEq, Eq)]
pub struct Transcript {
    pub text: String,
    /// The primary language subtag of the validated hint.
    pub language: Option<String>,
}

impl fmt::Debug for Transcript {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Transcript")
            .field("chars", &self.text.chars().count())
            .field("language", &self.language)
            .finish()
    }
}

/// Whether a stored transcript keeps `c`.
pub(crate) fn is_transcript_char(c: char) -> bool {
    !c.is_control() || matches!(c, '\n' | '\t')
}

impl Transcript {
    /// A provider's answer made safe to store: no control character but tabs and line breaks,
    /// and a language that cannot carry text of the answer into an audit payload.
    pub(crate) fn cleaned(text: &str, language: Option<String>) -> Self {
        Self {
            text: text
                .chars()
                .filter(|c| is_transcript_char(*c))
                .collect::<String>()
                .trim()
                .to_owned(),
            language,
        }
    }
}
