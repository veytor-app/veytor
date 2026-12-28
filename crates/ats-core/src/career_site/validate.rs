//! The one validator of the block document, whoever wrote it (spec §6.3).

use reqwest::Url;

use super::document::{CareerSiteBlock, CareerSiteDocument, CareerSiteFeature, DOCUMENT_VERSION};

pub(crate) const LOGO_URL_MAX_CHARS: usize = 2048;

/// One rejected member. Never contains the submitted value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Violation {
    /// JSON pointer to the member.
    pub pointer: String,
    /// `career_site.<rule>`.
    pub code: &'static str,
}

#[derive(Default)]
struct Violations(Vec<Violation>);

impl Violations {
    fn push(&mut self, pointer: impl Into<String>, code: &'static str) {
        self.0.push(Violation {
            pointer: pointer.into(),
            code,
        });
    }

    fn line(&mut self, pointer: String, value: &str, min: usize, max: usize) {
        self.text(pointer, value, min, max, false);
    }

    fn paragraphs(&mut self, pointer: String, value: &str, min: usize, max: usize) {
        self.text(pointer, value, min, max, true);
    }

    fn text(&mut self, pointer: String, value: &str, min: usize, max: usize, breaks: bool) {
        if !(min..=max).contains(&value.chars().count()) {
            self.push(pointer.clone(), "career_site.length");
        }
        if value
            .chars()
            .any(|c| c.is_control() && !(breaks && matches!(c, '\n' | '\r')))
        {
            self.push(pointer.clone(), "career_site.control_character");
        }
        let compact = compact(value);
        if value.contains(['<', '>']) || has_script_scheme(&compact) {
            self.push(pointer, "career_site.markup");
        }
    }

    fn feature(&mut self, at: &str, item: &CareerSiteFeature) {
        self.line(format!("{at}/title"), &item.title, 1, 60);
        self.line(format!("{at}/description"), &item.description, 1, 300);
    }

    fn count(&mut self, pointer: String, len: usize, min: usize, max: usize) {
        if !(min..=max).contains(&len) {
            self.push(pointer, "career_site.item_count");
        }
    }
}

/// Without whitespace and control characters, lowercased.
fn compact(value: &str) -> String {
    value
        .chars()
        .filter(|c| !c.is_whitespace() && !c.is_control())
        .flat_map(char::to_lowercase)
        .collect()
}

fn has_script_scheme(compact: &str) -> bool {
    compact.contains("javascript:") || compact.contains("vbscript:")
}

/// `on<letters>=`, the shape of an event handler attribute.
fn has_event_handler(compact: &str) -> bool {
    compact.match_indices("on").any(|(at, on)| {
        let rest = &compact[at + on.len()..];
        let name = rest.bytes().take_while(u8::is_ascii_lowercase).count();
        name > 0 && rest.as_bytes().get(name) == Some(&b'=')
    })
}

/// The submitted text is checked as well as the serialization: parsing percent-encodes spaces,
/// which would otherwise hide `onload =`.
pub(crate) fn https_url_is_safe(value: &str, max_chars: usize) -> bool {
    let Ok(url) = Url::parse(value) else {
        return false;
    };
    value.chars().count() <= max_chars
        && url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && [value, url.as_str()].into_iter().all(|form| {
            let compact = compact(form);
            !has_script_scheme(&compact)
                && !compact.contains("data:")
                && !has_event_handler(&compact)
        })
}

fn is_hex_color(value: &str) -> bool {
    value
        .strip_prefix('#')
        .is_some_and(|hex| hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Every violation of the document, not only the first one.
pub fn validate(document: &CareerSiteDocument) -> Result<(), Vec<Violation>> {
    let mut found = Violations::default();
    if !(1..=DOCUMENT_VERSION).contains(&document.version) {
        found.push("/version", "career_site.version");
    }
    if !is_hex_color(&document.theme.brand_primary_color) {
        found.push("/theme/brand_primary_color", "career_site.color");
    }
    if document
        .theme
        .logo_url
        .as_deref()
        .is_some_and(|url| !https_url_is_safe(url, LOGO_URL_MAX_CHARS))
    {
        found.push("/theme/logo_url", "career_site.logo_url");
    }
    if !(2..=12).contains(&document.blocks.len()) {
        found.push("/blocks", "career_site.block_count");
    }

    let mut seen = Vec::new();
    let (mut has_hero, mut has_board) = (false, false);
    for (index, block) in document.blocks.iter().enumerate() {
        let kind = std::mem::discriminant(block);
        if seen.contains(&kind) {
            found.push(
                format!("/blocks/{index}/type"),
                "career_site.duplicate_block",
            );
        }
        seen.push(kind);
        has_hero |= matches!(block, CareerSiteBlock::Hero { .. });
        has_board |= matches!(block, CareerSiteBlock::OpenRolesBoard { .. });
        validate_block(&mut found, &format!("/blocks/{index}"), block);
    }
    if !has_hero {
        found.push("/blocks", "career_site.missing_hero");
    }
    if !has_board {
        found.push("/blocks", "career_site.missing_open_roles_board");
    }

    if found.0.is_empty() {
        Ok(())
    } else {
        Err(found.0)
    }
}

fn validate_block(found: &mut Violations, at: &str, block: &CareerSiteBlock) {
    match block {
        CareerSiteBlock::Hero {
            headline,
            subheadline,
            cta_label,
            ..
        } => {
            found.line(format!("{at}/headline"), headline, 1, 120);
            found.line(format!("{at}/subheadline"), subheadline, 0, 300);
            found.line(format!("{at}/cta_label"), cta_label, 1, 40);
        }
        CareerSiteBlock::StatsStrip { items, .. } => {
            found.count(format!("{at}/items"), items.len(), 2, 4);
            for (i, item) in items.iter().enumerate() {
                found.line(format!("{at}/items/{i}/value"), &item.value, 1, 16);
                found.line(format!("{at}/items/{i}/label"), &item.label, 1, 60);
            }
        }
        CareerSiteBlock::CultureValues { title, items, .. }
        | CareerSiteBlock::BenefitsGrid { title, items, .. } => {
            let max = if matches!(block, CareerSiteBlock::CultureValues { .. }) {
                6
            } else {
                12
            };
            found.line(format!("{at}/title"), title, 1, 80);
            found.count(format!("{at}/items"), items.len(), 2, max);
            for (i, item) in items.iter().enumerate() {
                found.feature(&format!("{at}/items/{i}"), item);
            }
        }
        CareerSiteBlock::TeamTestimonials { title, items, .. } => {
            found.line(format!("{at}/title"), title, 1, 80);
            found.count(format!("{at}/items"), items.len(), 1, 6);
            for (i, item) in items.iter().enumerate() {
                found.paragraphs(format!("{at}/items/{i}/quote"), &item.quote, 1, 500);
                found.line(
                    format!("{at}/items/{i}/author_name"),
                    &item.author_name,
                    1,
                    80,
                );
                found.line(
                    format!("{at}/items/{i}/author_role"),
                    &item.author_role,
                    0,
                    80,
                );
            }
        }
        CareerSiteBlock::OpenRolesBoard { title, .. } => {
            found.line(format!("{at}/title"), title, 1, 80);
        }
        CareerSiteBlock::FaqAccordion { title, items, .. } => {
            found.line(format!("{at}/title"), title, 1, 80);
            found.count(format!("{at}/items"), items.len(), 1, 12);
            for (i, item) in items.iter().enumerate() {
                found.line(format!("{at}/items/{i}/question"), &item.question, 1, 200);
                found.paragraphs(format!("{at}/items/{i}/answer"), &item.answer, 1, 1000);
            }
        }
        CareerSiteBlock::CtaBanner {
            headline,
            button_label,
            ..
        } => {
            found.line(format!("{at}/headline"), headline, 1, 120);
            found.line(format!("{at}/button_label"), button_label, 1, 40);
        }
        CareerSiteBlock::HiringProcess {
            title,
            subtitle,
            steps,
            ..
        } => {
            found.line(format!("{at}/title"), title, 1, 80);
            found.line(format!("{at}/subtitle"), subtitle, 0, 300);
            found.count(format!("{at}/steps"), steps.len(), 2, 6);
            for (i, step) in steps.iter().enumerate() {
                if usize::from(step.step_number) != i + 1 {
                    found.push(
                        format!("{at}/steps/{i}/step_number"),
                        "career_site.step_number",
                    );
                }
                found.line(format!("{at}/steps/{i}/title"), &step.title, 1, 60);
                found.line(
                    format!("{at}/steps/{i}/description"),
                    &step.description,
                    1,
                    300,
                );
                found.line(
                    format!("{at}/steps/{i}/duration_hint"),
                    &step.duration_hint,
                    0,
                    40,
                );
            }
        }
        CareerSiteBlock::ProblemSpaces { title, items, .. } => {
            found.line(format!("{at}/title"), title, 1, 80);
            found.count(format!("{at}/items"), items.len(), 2, 6);
            for (i, item) in items.iter().enumerate() {
                found.feature(&format!("{at}/items/{i}"), item);
            }
        }
        // Refused until the job-free intake exists: no button without a destination (§5.4).
        CareerSiteBlock::TalentPoolCta {
            headline,
            description,
            button_label,
            ..
        } => {
            found.push(format!("{at}/type"), "career_site.block_unavailable");
            found.line(format!("{at}/headline"), headline, 1, 120);
            found.line(format!("{at}/description"), description, 1, 300);
            found.line(format!("{at}/button_label"), button_label, 1, 40);
        }
        CareerSiteBlock::WorkModelHighlight {
            title,
            model_summary,
            highlights,
            ..
        } => {
            found.line(format!("{at}/title"), title, 1, 80);
            found.line(format!("{at}/model_summary"), model_summary, 1, 300);
            found.count(format!("{at}/highlights"), highlights.len(), 2, 4);
            for (i, item) in highlights.iter().enumerate() {
                found.feature(&format!("{at}/highlights/{i}"), item);
            }
        }
    }
}
