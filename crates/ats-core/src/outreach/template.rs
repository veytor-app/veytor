//! The comparison of a WhatsApp step with its template (outreach spec §6.2, §7.6).

use ring::digest;

use crate::country_packs::{CountryPackRegistry, NoticeLocale};
use crate::messaging::session::{Reply, classify_reply};
use crate::messaging::templates::TemplateDefinition;

/// Why a template does not serve a step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mismatch {
    Missing,
    Language,
    NotApproved,
    ParameterCount,
    NoStopButton,
}

impl Mismatch {
    pub fn code(self) -> &'static str {
        match self {
            Self::Missing => "template.missing",
            Self::Language => "template.language",
            Self::NotApproved => "template.not_approved",
            Self::ParameterCount => "template.parameter_count",
            Self::NoStopButton => "template.stop_button",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::Missing => "The WhatsApp business account has no template with this name.",
            Self::Language => "The template is not registered in this language.",
            Self::NotApproved => "WhatsApp has not approved this template.",
            Self::ParameterCount => "The template takes another number of body parameters.",
            Self::NoStopButton => "The template needs a quick-reply button that stops messages.",
        }
    }
}

/// The definition of a step's `language` among every language of its template, if it serves a
/// step of `parameters` body parameters.
pub fn compare<'a>(
    definitions: &'a [TemplateDefinition],
    language: &str,
    parameters: usize,
) -> Result<&'a TemplateDefinition, Mismatch> {
    let Some(definition) = definitions.iter().find(|d| d.language == language) else {
        return Err(if definitions.is_empty() {
            Mismatch::Missing
        } else {
            Mismatch::Language
        });
    };
    if definition.status != "APPROVED" {
        return Err(Mismatch::NotApproved);
    }
    if usize::from(definition.body_parameters) != parameters {
        return Err(Mismatch::ParameterCount);
    }
    if !has_stop_button(definition) {
        return Err(Mismatch::NoStopButton);
    }
    Ok(definition)
}

/// Whether a quick-reply button is a stop keyword of the template's language, in any pack. A
/// language without packs' keywords accepts those of every locale.
fn has_stop_button(definition: &TemplateDefinition) -> bool {
    let language = definition.language.split(['_', '-']).next();
    let locales: &[NoticeLocale] = match language {
        Some("en") => &[NoticeLocale::EnUs],
        Some("pt") => &[NoticeLocale::PtBr],
        _ => &[NoticeLocale::EnUs, NoticeLocale::PtBr],
    };
    definition
        .text
        .buttons
        .iter()
        .filter(|button| button.quick_reply)
        .any(|button| {
            let keywords = CountryPackRegistry::packs().iter().flat_map(|pack| {
                locales
                    .iter()
                    .flat_map(|locale| pack.messaging_files().stop_keywords(*locale))
            });
            classify_reply(&button.text, keywords) == Reply::Stop
        })
}

/// SHA-256 of the definition a check read; of nothing for a template that is not there.
pub fn sha256(definition: Option<&TemplateDefinition>) -> [u8; 32] {
    let bytes = definition
        .and_then(|definition| serde_json::to_vec(definition).ok())
        .unwrap_or_default();
    let mut out = [0; 32];
    out.copy_from_slice(digest::digest(&digest::SHA256, &bytes).as_ref());
    out
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::messaging::templates::{TemplateButton, TemplateText};

    fn definition(status: &str, language: &str, parameters: u16, stop: &str) -> TemplateDefinition {
        TemplateDefinition {
            status: status.to_owned(),
            language: language.to_owned(),
            body_parameters: parameters,
            text: TemplateText {
                body: "Hello".to_owned(),
                buttons: vec![TemplateButton {
                    quick_reply: true,
                    text: stop.to_owned(),
                }],
                ..TemplateText::default()
            },
        }
    }

    #[test]
    fn each_difference_has_its_own_answer() {
        let ok = definition("APPROVED", "en_US", 1, "STOP");
        assert_eq!(compare(std::slice::from_ref(&ok), "en_US", 1), Ok(&ok));
        assert_eq!(compare(&[], "en_US", 1), Err(Mismatch::Missing));
        for (found, expected) in [
            (
                definition("APPROVED", "pt_BR", 1, "SAIR"),
                Mismatch::Language,
            ),
            (
                definition("PENDING", "en_US", 1, "STOP"),
                Mismatch::NotApproved,
            ),
            (
                definition("APPROVED", "en_US", 2, "STOP"),
                Mismatch::ParameterCount,
            ),
            (
                definition("APPROVED", "en_US", 1, "Yes"),
                Mismatch::NoStopButton,
            ),
        ] {
            assert_eq!(compare(&[found], "en_US", 1), Err(expected));
        }
        let mut link = ok.clone();
        link.text.buttons[0].quick_reply = false;
        assert_eq!(compare(&[link], "en_US", 1), Err(Mismatch::NoStopButton));
    }

    proptest! {
        #[test]
        fn only_an_approved_definition_of_the_same_shape_passes(
            status in "(APPROVED|PENDING|REJECTED)",
            found in 0u16..5,
            wanted in 0usize..5,
        ) {
            let definitions = [definition(&status, "en_US", found, "STOP")];
            prop_assert_eq!(
                compare(&definitions, "en_US", wanted).is_ok(),
                status == "APPROVED" && usize::from(found) == wanted
            );
        }
    }
}
