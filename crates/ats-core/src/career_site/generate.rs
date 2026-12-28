//! Generation and refinement of a career site through the LLM gateway (spec §7.4). One call
//! writes a whole document; [`draft`] stores nothing, and the caller stores the result with
//! [`super::revisions::insert`]. No candidate data is in any input (ADR 0005 §3).

use serde_json::Value;

use super::document::{CareerSiteDocument, generation_schema};
use super::revisions::assign_block_ids;
use super::validate::validate;
use crate::ai::{
    AiCallContext, FakeProvider, Label, LlmError, LlmGateway, StructuredRequest, TrackedCall,
    UntrustedInput,
};
use crate::jobs::JobLanguage;

pub const PURPOSE: &str = "career_site.generate";
pub const PROMPT_VERSION: &str = "2026-12-28";
/// The longest prompt, in characters.
pub const MAX_PROMPT_CHARS: usize = 2000;
const MAX_OUTPUT_TOKENS: u32 = 8192;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Generate,
    Refine,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Generate => "generate",
            Self::Refine => "refine",
        }
    }
}

/// What the model writes from.
// No `Debug`: the prompt and the site texts are staff free text (spec §4).
pub struct Brief<'a> {
    pub prompt: &'a str,
    pub language: JobLanguage,
    pub unit_display_name: &'a str,
    /// The document to refine; `None` to write a new site.
    pub parent: Option<&'a CareerSiteDocument>,
}

impl Brief<'_> {
    pub fn mode(&self) -> Mode {
        match self.parent {
            Some(_) => Mode::Refine,
            None => Mode::Generate,
        }
    }
}

/// The `Mode:` and `Output language:` lines, which also select the fake provider's fixture.
fn marker(mode: Mode, language: JobLanguage) -> String {
    format!(
        "Mode: {}\nOutput language: {}",
        mode.as_str(),
        language.as_str()
    )
}

fn instructions(mode: Mode, language: JobLanguage) -> String {
    format!(
        "You write the public career site of a company's business unit as a JSON block document. \
         It has 2 to 12 blocks, each type at most once, with exactly one hero and exactly one \
         open_roles_board. All texts are plain text in the output language. Do not invent \
         numbers, names, or quotes you were not given. When a current document is given, keep \
         every block and text of it that the request does not ask to change, and write the whole \
         next document.\n{}",
        marker(mode, language)
    )
}

fn request(brief: &Brief<'_>) -> Result<StructuredRequest, LlmError> {
    let input = |name, content: String| {
        UntrustedInput::new(
            Label::new(name).expect("the career site input labels are label-shaped"),
            content,
        )
    };
    let mut untrusted = vec![
        input("request", brief.prompt.to_owned()),
        input("business_unit_name", brief.unit_display_name.to_owned()),
    ];
    if let Some(parent) = brief.parent {
        let mut parent = serde_json::to_value(parent).expect("a document always serializes");
        if let Some(theme) = parent["theme"].as_object_mut() {
            theme.remove("logo_url");
        }
        untrusted.push(input("current_document", parent.to_string()));
    }
    Ok(StructuredRequest {
        instructions: instructions(brief.mode(), brief.language),
        untrusted,
        schema: generation_schema().map_err(|_| LlmError::SchemaViolation)?,
        max_output_tokens: MAX_OUTPUT_TOKENS,
    })
}

/// The server's part of a model answer: the logo URL comes from the parent only, blocks the
/// parent had keep their ID, and the result passes spec §6.3.
fn finish(mut answer: Value, parent: Option<&CareerSiteDocument>) -> Option<CareerSiteDocument> {
    let logo_url = parent.and_then(|parent| parent.theme.logo_url.clone());
    answer
        .get_mut("theme")?
        .as_object_mut()?
        .insert("logo_url".to_owned(), serde_json::json!(logo_url));
    let mut document: CareerSiteDocument = serde_json::from_value(answer).ok()?;
    for block in &mut document.blocks {
        let kind = std::mem::discriminant(block);
        let kept = parent.and_then(|parent| {
            parent
                .blocks
                .iter()
                .find(|old| std::mem::discriminant(*old) == kind)
        });
        *block.id_mut() = kept.and_then(|old| old.clone().id_mut().take());
    }
    assign_block_ids(&mut document);
    // The logo was checked when a person saved it.
    validate(&document).ok()?;
    Some(document)
}

/// One gateway call. A document that breaks spec §6.3 is a schema violation.
pub async fn draft(
    gateway: &LlmGateway,
    ctx: &AiCallContext,
    brief: &Brief<'_>,
) -> (Result<CareerSiteDocument, LlmError>, Option<TrackedCall>) {
    let request = match request(brief) {
        Ok(request) => request,
        Err(error) => return (Err(error), None),
    };
    let (result, tracked) = gateway.complete_tracked::<Value>(ctx, request).await;
    let result = result
        .and_then(|response| finish(response.value, brief.parent).ok_or(LlmError::SchemaViolation));
    (result, Some(tracked))
}

/// Registers the fixtures of each mode and language on a fake provider (ADR 0005 §5). Only an
/// API that installs the fake provider calls this.
pub fn register_fixtures(fake: &FakeProvider) {
    macro_rules! fixture {
        ($mode:ident, $language:literal, $file:literal) => {
            fake.respond_for_marker(
                PURPOSE,
                &marker(
                    Mode::$mode,
                    JobLanguage::parse($language).expect("a known language"),
                ),
                serde_json::from_str(include_str!($file)).expect("the fixture is JSON"),
            );
        };
    }
    fixture!(Generate, "en-US", "fixtures/generate.en-US.json");
    fixture!(Generate, "pt-BR", "fixtures/generate.pt-BR.json");
    fixture!(Refine, "en-US", "fixtures/refine.en-US.json");
    fixture!(Refine, "pt-BR", "fixtures/refine.pt-BR.json");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(text: &str) -> Value {
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn the_server_keeps_the_logo_and_the_block_ids_of_the_parent() {
        let mut parent = finish(fixture(include_str!("fixtures/generate.en-US.json")), None)
            .expect("the generate fixture is valid");
        assert!(parent.theme.logo_url.is_none());
        parent.theme.logo_url = Some("https://cdn.example.com/logo.png".to_owned());

        let mut answer = fixture(include_str!("fixtures/refine.en-US.json"));
        answer["theme"]["logo_url"] = "https://model.example.com/other.png".into();
        let refined = finish(answer, Some(&parent)).expect("the refine fixture is valid");

        assert!(refined.theme.logo_url == parent.theme.logo_url);
        let ids = |document: &CareerSiteDocument| {
            let mut ids: Vec<_> = document
                .blocks
                .iter()
                .map(|block| block.clone().id_mut().expect("every block has an ID"))
                .collect();
            ids.sort();
            ids
        };
        assert_eq!(ids(&refined), ids(&parent));
    }

    #[test]
    fn every_fixture_is_a_valid_document_in_its_block_order() {
        for (text, board_at) in [
            (include_str!("fixtures/generate.en-US.json"), 4),
            (include_str!("fixtures/generate.pt-BR.json"), 4),
            (include_str!("fixtures/refine.en-US.json"), 1),
            (include_str!("fixtures/refine.pt-BR.json"), 1),
        ] {
            let document = finish(fixture(text), None).expect("a valid fixture");
            assert!(matches!(
                document.blocks[board_at],
                super::super::document::CareerSiteBlock::OpenRolesBoard { .. }
            ));
        }
    }

    #[test]
    fn an_answer_with_markup_is_not_a_document() {
        let mut answer = fixture(include_str!("fixtures/generate.en-US.json"));
        answer["blocks"][0]["headline"] = "<script>".into();
        assert!(finish(answer, None).is_none());
    }
}
