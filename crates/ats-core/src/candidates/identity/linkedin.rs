//! The LinkedIn profile URL normalizer (ADR 0010 section 2). The URL is an identifier, never a
//! data source: nothing here, or anywhere, requests it.

use unicode_normalization::UnicodeNormalization;

/// The URL is not a LinkedIn profile: a company page, a school page, a post, the legacy `/pub/`
/// form, another host, a userinfo part, a port, or a slug outside 3 to 100 letters, digits and
/// `-`. `422 linkedin_url.invalid`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the LinkedIn profile URL is not valid")]
pub struct LinkedinError;

impl LinkedinError {
    pub fn code(self) -> &'static str {
        "linkedin_url.invalid"
    }
}

const CANONICAL_PREFIX: &str = "https://www.linkedin.com/in/";

fn strip_scheme(input: &str) -> Option<&str> {
    for scheme in ["https://", "http://"] {
        if let Some(head) = input.get(..scheme.len())
            && head.eq_ignore_ascii_case(scheme)
        {
            return Some(&input[scheme.len()..]);
        }
    }
    None
}

fn is_linkedin_host(host: &str) -> bool {
    match host.strip_suffix("linkedin.com") {
        Some("") => true,
        Some(prefix) => {
            let Some(label) = prefix.strip_suffix('.') else {
                return false;
            };
            label == "www" || (label.len() == 2 && label.bytes().all(|b| b.is_ascii_lowercase()))
        }
        None => false,
    }
}

/// A locale suffix of a profile URL: `pt`, `pt-br`, `zh_cn`.
fn is_locale(segment: &str) -> bool {
    let mut parts = segment.split(['-', '_']);
    let language = parts.next().unwrap_or_default();
    let region = parts.next();
    parts.next().is_none()
        && language.len() == 2
        && language.bytes().all(|b| b.is_ascii_alphabetic())
        && region.is_none_or(|region| {
            region.len() == 2 && region.bytes().all(|b| b.is_ascii_alphabetic())
        })
}

fn percent_decode(segment: &str) -> Option<String> {
    let bytes = segment.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = segment.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// The canonical form `https://www.linkedin.com/in/<slug>` of a profile URL.
pub fn normalize_linkedin_url(input: &str) -> Result<String, LinkedinError> {
    let input = input.trim();
    if input.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(LinkedinError);
    }
    let rest = strip_scheme(input).ok_or(LinkedinError)?;
    let rest = rest.split('#').next().unwrap_or_default();
    let rest = rest.split('?').next().unwrap_or_default();
    let (authority, path) = rest.split_once('/').ok_or(LinkedinError)?;
    if authority.contains(['@', ':']) || !is_linkedin_host(&authority.to_ascii_lowercase()) {
        return Err(LinkedinError);
    }
    let mut segments: Vec<&str> = path.split('/').collect();
    while segments.last() == Some(&"") {
        segments.pop();
    }
    let slug = match segments.as_slice() {
        [section, slug] if section.eq_ignore_ascii_case("in") => slug,
        [section, slug, locale] if section.eq_ignore_ascii_case("in") && is_locale(locale) => slug,
        _ => return Err(LinkedinError),
    };
    let decoded: String = percent_decode(slug).ok_or(LinkedinError)?.nfc().collect();
    let slug: String = decoded.to_lowercase().nfc().collect();
    let length = slug.chars().count();
    if !(3..=100).contains(&length)
        || !slug
            .chars()
            .all(|c| c.is_alphabetic() || c.is_ascii_digit() || c == '-')
    {
        return Err(LinkedinError);
    }
    Ok(format!("{CANONICAL_PREFIX}{slug}"))
}
