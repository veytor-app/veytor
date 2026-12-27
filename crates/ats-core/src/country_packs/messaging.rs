//! The messages of a pack's screening conversations (async screening spec §6.3).
//!
//! Every system message is a template in the pack's own directory,
//! `<pack>/messaging/<message>.<locale>.txt`, in `en-US` and `pt-BR`, with the placeholders
//! `{organization_name}`, `{job_title}`, `{question_count}`, and `{link}` only. The stop keywords
//! of each locale are listed in `<pack>/messaging/stop_keywords.<locale>.txt`, one per line. The
//! texts are product defaults that counsel should review per pack, like the notices.
//!
//! This module holds what every pack shares: the closed set of messages and the reader of a
//! pack's files. The texts themselves live in the packs (REL-06).

use super::NoticeLocale;

/// The placeholders a message may use, and nothing else.
pub const PLACEHOLDERS: [&str; 4] = ["organization_name", "job_title", "question_count", "link"];

/// A system message of a screening conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MessageKind {
    /// The first message on WhatsApp and email, which asks for the choice (spec §6.2).
    Opening,
    /// The first message on SMS, which says the AI choice is made on the page.
    OpeningSms,
    /// Introduces each question; the question's text follows it.
    Prompt,
    /// Confirms the choice.
    ConsentAck,
    /// Confirms the choice when the grant gate refused a `1` (spec §6.2).
    ConsentAckUnverifiedNumber,
    /// The default probe when staff wrote none.
    FollowUp,
    Closing,
    /// Answers a voice note during the questions: it asks for a typed answer.
    TextOnly,
    /// Answers a voice note before the choice: it asks for a tap on a button of the opening, and
    /// reads as no way to consent.
    TextOnlyChoice,
    /// Confirms a stop request, on the channels where the provider sends none.
    OptOutAck,
    /// Sent after a window closed, to continue.
    Resume,
    /// The staff member's attestation that the candidate agreed to be contacted on this number
    /// (decision P9).
    ContactAttestation,
}

impl MessageKind {
    pub const ALL: [Self; 12] = [
        Self::Opening,
        Self::OpeningSms,
        Self::Prompt,
        Self::ConsentAck,
        Self::ConsentAckUnverifiedNumber,
        Self::FollowUp,
        Self::Closing,
        Self::TextOnly,
        Self::TextOnlyChoice,
        Self::OptOutAck,
        Self::Resume,
        Self::ContactAttestation,
    ];

    /// The file stem: `opening`, `opening_sms`, and so on.
    pub fn file_stem(self) -> &'static str {
        match self {
            Self::Opening => "opening",
            Self::OpeningSms => "opening_sms",
            Self::Prompt => "prompt",
            Self::ConsentAck => "consent_ack",
            Self::ConsentAckUnverifiedNumber => "consent_ack_unverified_number",
            Self::FollowUp => "follow_up",
            Self::Closing => "closing",
            Self::TextOnly => "text_only",
            Self::TextOnlyChoice => "text_only_choice",
            Self::OptOutAck => "opt_out_ack",
            Self::Resume => "resume",
            Self::ContactAttestation => "contact_attestation",
        }
    }
}

/// A pack's committed messaging files, embedded at build time.
#[derive(Debug)]
pub struct MessageFiles {
    /// Every message in every locale.
    pub texts: &'static [(MessageKind, NoticeLocale, &'static str)],
    /// The stop keyword list of each locale.
    pub stop_keywords: &'static [(NoticeLocale, &'static str)],
}

impl MessageFiles {
    /// The template of `kind` in `locale`, with its placeholders unfilled and its trailing line
    /// break removed.
    pub fn text(&self, kind: MessageKind, locale: NoticeLocale) -> Option<&'static str> {
        self.texts
            .iter()
            .find(|(k, l, _)| *k == kind && *l == locale)
            .map(|(_, _, text)| text.trim_end_matches(['\n', '\r']))
    }

    /// The stop keywords of `locale`, in file order. Blank lines are skipped.
    pub fn stop_keywords(&self, locale: NoticeLocale) -> impl Iterator<Item = &'static str> {
        self.stop_keywords
            .iter()
            .filter(move |(l, _)| *l == locale)
            .flat_map(|(_, text)| text.lines())
            .map(str::trim)
            .filter(|line| !line.is_empty())
    }
}

/// A `{` or `}` that is not part of a placeholder, or a placeholder that is not allowed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaceholderError;

/// The placeholders `template` uses, in order. A placeholder outside [`PLACEHOLDERS`], an
/// unclosed `{`, and a stray `}` are errors.
pub fn placeholders(template: &str) -> Result<Vec<&str>, PlaceholderError> {
    let mut found = Vec::new();
    let mut rest = template;
    while let Some(at) = rest.find(['{', '}']) {
        if rest.as_bytes()[at] == b'}' {
            return Err(PlaceholderError);
        }
        let after = &rest[at + 1..];
        let end = after.find('}').ok_or(PlaceholderError)?;
        let name = &after[..end];
        if !PLACEHOLDERS.contains(&name) {
            return Err(PlaceholderError);
        }
        found.push(name);
        rest = &after[end + 1..];
    }
    Ok(found)
}

/// Fills the placeholders of `template` with `values`, a `(name, value)` list. A value is
/// inserted as it is and never searched again, so a value that holds `{link}` stays text.
pub fn fill(template: &str, values: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(at) = rest.find('{') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        match after.find('}') {
            Some(end) => {
                let name = &after[..end];
                match values.iter().find(|(n, _)| *n == name) {
                    Some((_, value)) => out.push_str(value),
                    None => {
                        out.push('{');
                        out.push_str(name);
                        out.push('}');
                    }
                }
                rest = &after[end + 1..];
            }
            None => {
                out.push_str(&rest[at..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholders_are_found_in_order_and_unknown_ones_are_errors() {
        assert_eq!(
            placeholders("Hi {organization_name}, see {link} and {link}"),
            Ok(vec!["organization_name", "link", "link"])
        );
        assert_eq!(placeholders("no placeholders"), Ok(vec![]));
        for bad in ["{name}", "{link", "link}", "{}", "{{link}}", "{ link }"] {
            assert_eq!(placeholders(bad), Err(PlaceholderError), "{bad}");
        }
    }

    use crate::country_packs::{CountryCode, CountryPackRegistry};
    use crate::messaging::ChannelKind;

    fn country(code: &str) -> CountryCode {
        CountryCode::parse(code).unwrap()
    }

    #[test]
    fn every_pack_has_every_message_in_both_locales_with_allowed_placeholders_only() {
        for pack in CountryPackRegistry::packs() {
            let files = pack.messaging_files();
            for kind in MessageKind::ALL {
                for locale in NoticeLocale::ALL {
                    let id = pack.id();
                    let text = files
                        .text(kind, locale)
                        .unwrap_or_else(|| panic!("{id:?} lacks {kind:?} in {locale}"));
                    assert!(!text.trim().is_empty(), "{id:?} {kind:?} {locale}");
                    assert!(
                        placeholders(text).is_ok(),
                        "{id:?} {kind:?} {locale} uses a placeholder that is not allowed"
                    );
                }
            }
            assert_eq!(
                files.texts.len(),
                MessageKind::ALL.len() * NoticeLocale::ALL.len()
            );
        }
    }

    #[test]
    fn the_files_on_disk_are_exactly_the_ones_the_packs_embed() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/country_packs");
        let expected: std::collections::BTreeSet<String> = MessageKind::ALL
            .iter()
            .map(|kind| kind.file_stem())
            .chain(["stop_keywords"])
            .flat_map(|stem| NoticeLocale::ALL.map(|l| format!("{stem}.{l}.txt")))
            .collect();
        for pack in CountryPackRegistry::packs() {
            let id = pack.id().as_str();
            let dir = root.join(id).join("messaging");
            let found: std::collections::BTreeSet<String> = std::fs::read_dir(&dir)
                .unwrap_or_else(|_| panic!("{} exists", dir.display()))
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            assert_eq!(found, expected, "{id}");
        }
    }

    #[test]
    fn the_opening_asks_for_the_choice_and_names_the_page() {
        for pack in CountryPackRegistry::packs() {
            for locale in NoticeLocale::ALL {
                let opening = pack
                    .messaging_files()
                    .text(MessageKind::Opening, locale)
                    .unwrap();
                let found = placeholders(opening).unwrap();
                for needed in ["organization_name", "job_title", "question_count", "link"] {
                    assert!(found.contains(&needed), "{locale} opening lacks {needed}");
                }
                assert!(opening.contains("1") && opening.contains("2"), "{locale}");
                let sms = pack
                    .messaging_files()
                    .text(MessageKind::OpeningSms, locale)
                    .unwrap();
                assert!(placeholders(sms).unwrap().contains(&"link"), "{locale}");
            }
        }
    }

    #[test]
    fn stop_keywords_are_listed_per_locale_and_are_never_a_choice() {
        for pack in CountryPackRegistry::packs() {
            let files = pack.messaging_files();
            for locale in NoticeLocale::ALL {
                let keywords: Vec<&str> = files.stop_keywords(locale).collect();
                assert!(!keywords.is_empty(), "{locale}");
                for keyword in &keywords {
                    assert!(!matches!(*keyword, "1" | "2"), "{keyword}");
                    assert!(keyword.chars().any(char::is_alphabetic), "{keyword}");
                }
                let unique: std::collections::BTreeSet<_> = keywords.iter().collect();
                assert_eq!(unique.len(), keywords.len(), "{locale} repeats a keyword");
            }
            let en: Vec<&str> = files.stop_keywords(NoticeLocale::EnUs).collect();
            assert_eq!(
                en,
                ["STOP", "STOPALL", "UNSUBSCRIBE", "CANCEL", "END", "QUIT"]
            );
            assert!(
                files
                    .stop_keywords(NoticeLocale::PtBr)
                    .any(|k| k == "SAÍDA")
            );
        }
    }

    #[test]
    fn routing_lists_follow_the_employers_market() {
        use ChannelKind::{Email, Sms, Whatsapp};
        let channels = |code: &str| {
            CountryPackRegistry::for_country(country(code)).screening_channels(country(code))
        };
        assert_eq!(channels("US"), [Sms, Email]);
        assert_eq!(channels("BR"), [Whatsapp, Email]);
        assert_eq!(channels("DE"), [Whatsapp, Email]);
        // A Latin American country without a pack of its own falls back to the generic pack.
        for code in ["AR", "MX", "CO", "CL"] {
            assert_eq!(
                CountryPackRegistry::for_country(country(code))
                    .id()
                    .as_str(),
                "generic",
                "{code}"
            );
            assert_eq!(channels(code), [Whatsapp, Email], "{code}");
        }
        for code in CountryCode::all() {
            let list = CountryPackRegistry::for_country(code).screening_channels(code);
            assert_eq!(list.last(), Some(&Email), "{code:?}");
            assert!(!list.is_empty() && list.len() <= 2);
        }
    }

    #[test]
    fn fill_inserts_values_once() {
        let out = fill(
            "{organization_name} asks {question_count} for {job_title}: {link}",
            &[
                ("organization_name", "Acme {link}"),
                ("question_count", "3"),
                ("job_title", "Cook"),
                ("link", "https://x.test/p"),
            ],
        );
        assert_eq!(out, "Acme {link} asks 3 for Cook: https://x.test/p");
        assert_eq!(fill("{unknown} {link", &[]), "{unknown} {link");
    }
}
