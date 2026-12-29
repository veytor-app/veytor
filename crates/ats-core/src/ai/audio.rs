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
}

impl AudioMediaType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ogg => "audio/ogg",
        }
    }

    /// The name a provider is given the file under; it says the container and nothing else.
    pub fn file_name(self) -> &'static str {
        match self {
            Self::Ogg => "audio.ogg",
        }
    }
}

/// One audio of one candidate. The gateway refuses it under a consent ticket of another
/// candidate or organization.
///
/// `Debug` shows sizes only, never the audio.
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
            .finish_non_exhaustive()
    }
}

/// What a provider heard. The text is untrusted candidate data.
///
/// `Debug` never shows the text.
#[derive(Clone, PartialEq, Eq)]
pub struct Transcript {
    pub text: String,
    /// A language tag or name of letters only, from the provider or else the hint.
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

impl Transcript {
    /// A provider's answer made safe to store: no control character but tabs and line breaks,
    /// and a language that cannot carry text of the answer into an audit payload.
    pub(crate) fn cleaned(text: &str, language: Option<String>) -> Self {
        Self {
            text: text
                .chars()
                .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
                .collect::<String>()
                .trim()
                .to_owned(),
            language: language.filter(|l| {
                (2..=16).contains(&l.len())
                    && l.bytes().all(|b| b.is_ascii_alphabetic() || b == b'-')
            }),
        }
    }
}
