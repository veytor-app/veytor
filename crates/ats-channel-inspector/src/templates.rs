//! The message templates the inspector's business accounts hold: the documented opening and
//! resume templates, built from the Country Pack texts.

use ats_core::country_packs::messaging::MessageKind;
use ats_core::country_packs::{CountryPackRegistry, NoticeLocale};
use ats_core::messaging::adapters::whatsapp_cloud::template_body;
use serde_json::{Value, json};

pub const OPENING: &str = "screening_opening";
pub const RESUME: &str = "screening_resume";

/// The approved templates of both purposes in `en_US` and `pt_BR`, as the Graph API lists them.
#[must_use]
pub fn documented() -> Vec<Value> {
    let Some(pack) = CountryPackRegistry::packs().first() else {
        return Vec::new();
    };
    let mut templates = Vec::new();
    for (name, kind) in [
        (OPENING, MessageKind::Opening),
        (RESUME, MessageKind::Resume),
    ] {
        for (locale, language) in [(NoticeLocale::EnUs, "en_US"), (NoticeLocale::PtBr, "pt_BR")] {
            let Some(body) = pack
                .messaging_files()
                .text(kind, locale)
                .and_then(template_body)
            else {
                continue;
            };
            let mut components = vec![json!({ "type": "BODY", "text": body })];
            if kind == MessageKind::Opening {
                components.push(json!({ "type": "BUTTONS", "buttons": [
                    { "type": "QUICK_REPLY", "text": "1" },
                    { "type": "QUICK_REPLY", "text": "2" },
                ]}));
            }
            templates.push(json!({
                "name": name,
                "language": language,
                "status": "APPROVED",
                "components": components,
            }));
        }
    }
    templates
}
