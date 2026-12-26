//! Resume parse storage types (resume-parsing-matching-and-explainability spec §§5.1, 6.1–6.4).
//! Types only: extraction, the parse job and the routes that use them belong to their slices.
//!
//! The JSON columns reject unknown members, and every optional member has a default, so a row
//! written before a member existed still reads. Types that hold candidate PII have no `Debug`.
//! Offsets are UTF-16 code units into the parse's source text.

pub mod authenticity;
pub mod fixtures;
pub mod hooks;
pub mod inbound;
pub mod job;
pub mod location;
pub(crate) mod privacy;
pub mod profile;
mod recover;
pub mod staff;

use serde::{Deserialize, Serialize};

use crate::ai::gateway::CONTROL_CHARACTER;
use crate::fast_apply::stored_names;

/// The gateway purpose of the call that reads a profile from a resume's text.
pub const PURPOSE_EXTRACT: &str = "resume.extract";
/// The gateway purpose of the call that transcribes a photo of a resume.
pub const PURPOSE_OCR: &str = "resume.ocr";

stored_names! {
    /// `resume_parses.status` (§5.1).
    ParseStatus {
        Pending = "pending",
        AwaitingConsent = "awaiting_consent",
        Succeeded = "succeeded",
        Failed = "failed",
    }
    /// `resume_parses.extractor`, from the document's content kind (§5.1).
    Extractor { PdfText = "pdf_text", DocxText = "docx_text", VisionOcr = "vision_ocr", }
    /// `resume_parses.failure_code` (§6.1 step 6).
    ParseFailureCode {
        NoTextLayer = "no_text_layer",
        Unreadable = "unreadable",
        TooLarge = "too_large",
        NoText = "no_text",
        InvalidProfile = "invalid_profile",
        AiNotConfigured = "ai_not_configured",
        CapabilityUnsupported = "capability_unsupported",
        ProviderError = "provider_error",
    }
    /// The closed list of authenticity warnings (§6.3).
    WarningCode {
        HiddenText = "hidden_text",
        PromptInjection = "prompt_injection",
        HiddenTextUnchecked = "hidden_text_unchecked",
        DelimiterSpoofing = "delimiter_spoofing",
    }
    /// The closed list of constructs the hidden text rules do not judge (§6.2). A new one is a
    /// spec change.
    HiddenTextLimit {
        MultiShapeCover = "multi_shape_cover",
        CompositeClip = "composite_clip",
        NonUniformBackground = "non_uniform_background",
        SoftMask = "soft_mask",
        GroupAlpha = "group_alpha",
        BlendMode = "blend_mode",
        AnnotationOverText = "annotation_over_text",
        EmptyGlyph = "empty_glyph",
        Type3NoPaint = "type3_no_paint",
        UnverifiedEncoding = "unverified_encoding",
        PictureBackground = "picture_background",
        VmlShape = "vml_shape",
        EmbeddedFont = "embedded_font",
        UnplacedLine = "unplaced_line",
        Photo = "photo",
        UnreadConstruct = "unread_construct",
    }
    /// `candidate_documents.channel` (§5.1a).
    DocumentChannel {
        StaffUpload = "staff_upload",
        ApiUpload = "api_upload",
        FastApply = "fast_apply",
        InboundEmail = "inbound_email",
    }
    /// `candidate_documents.review_status` (§5.1a).
    ReviewStatus { Accepted = "accepted", PendingReview = "pending_review", }
}

/// The thresholds of the hidden text rules (§6.2), shared by PDF and DOCX. Below
/// `MIN_CONTRAST_RATIO`, `MIN_EFFECTIVE_SIZE_PT` or `MIN_HORIZONTAL_SCALE`, a glyph is hidden.
pub const MIN_CONTRAST_RATIO: f64 = 1.5;
pub const MIN_EFFECTIVE_SIZE_PT: f64 = 4.0;
pub const MIN_HORIZONTAL_SCALE: f64 = 0.20;
/// Text painted with less than this alpha is hidden (§6.2).
pub const MIN_OPACITY: f64 = 0.10;
/// A later shape with at least this alpha over a glyph hides it (§6.2).
pub const MIN_COVERED_OPACITY: f64 = 0.90;

/// One entry of `resume_parses.page_map`: a page's span in the source text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageSpan {
    pub page: u32,
    pub start: u32,
    pub end: u32,
}

/// One entry of `resume_parses.authenticity_warnings` (§6.3). The excerpt is candidate PII.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthenticityWarning {
    pub code: WarningCode,
    pub page: u32,
    /// Absent for hidden text, which is not in the source text.
    #[serde(default)]
    pub start: Option<u32>,
    #[serde(default)]
    pub end: Option<u32>,
    #[serde(default)]
    pub excerpt: Option<String>,
    /// Set for `hidden_text_unchecked` only.
    #[serde(default)]
    pub limits: Vec<HiddenTextLimit>,
}

/// A text of a profile holds no control character: PostgreSQL refuses a NUL in `jsonb`, and no
/// member needs the rest. An answer with one does not decode, so the repair attempt applies.
fn printable<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let text = String::deserialize(deserializer)?;
    if text.chars().any(char::is_control) {
        return Err(serde::de::Error::custom(CONTROL_CHARACTER));
    }
    Ok(text)
}

fn printable_or_none<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    #[derive(Deserialize)]
    struct Printable(#[serde(deserialize_with = "printable")] String);
    Ok(Option::<Printable>::deserialize(deserializer)?.map(|text| text.0))
}

/// `resume_parses.parsed_profile_json` (§6.4). Candidate PII.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParsedProfile {
    pub version: u32,
    #[serde(default)]
    pub location: ProfileLocation,
    #[serde(default)]
    pub positions: Vec<ProfilePosition>,
    #[serde(default)]
    pub skills: Vec<ProfileSkill>,
    #[serde(default)]
    pub languages: Vec<ProfileLanguage>,
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileLocation {
    #[serde(default, deserialize_with = "printable_or_none")]
    pub country_code: Option<String>,
    #[serde(default, deserialize_with = "printable_or_none")]
    pub postal_code: Option<String>,
    #[serde(default, deserialize_with = "printable_or_none")]
    pub city: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfilePosition {
    #[serde(deserialize_with = "printable")]
    pub title: String,
    #[serde(default, deserialize_with = "printable_or_none")]
    pub employer: Option<String>,
    /// A month, `YYYY-MM`.
    pub start: String,
    /// A month, `YYYY-MM`; absent while current.
    #[serde(default)]
    pub end: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileSkill {
    #[serde(deserialize_with = "printable")]
    pub name: String,
    #[serde(default)]
    pub windows: Vec<SkillWindow>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillWindow {
    pub start: String,
    #[serde(default)]
    pub end: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileLanguage {
    #[serde(deserialize_with = "printable")]
    pub language: String,
    #[serde(default, deserialize_with = "printable_or_none")]
    pub level: Option<String>,
}
