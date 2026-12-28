//! One function per output context (ADR 0025 §5). A page builder never writes a stored value
//! without one of them.

use serde_json::Value;

/// `value` as HTML text content.
pub fn html_text(value: &str) -> String {
    escape_html(value)
}

/// `value` as the content of a quoted HTML attribute.
pub fn html_attribute(value: &str) -> String {
    escape_html(value)
}

/// `value` as JSON that can be written inside a `script` element: no character of it can end
/// the element or open a comment, and it parses back to `value`.
pub fn script_json(value: &Value) -> String {
    // Outside of strings JSON has none of these characters, so the replacements only touch
    // string contents, where the `\u` form means the same.
    value
        .to_string()
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

fn escape_html(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    // Characters that HTML does not allow in a document are dropped.
    for c in crate::jobs::distribution::xml_text(value).chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            c => escaped.push(c),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use serde_json::json;

    use super::*;

    fn unescape(value: &str) -> String {
        value
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&#39;", "'")
            .replace("&amp;", "&")
    }

    /// Every character, with the dangerous ones often.
    fn hostile() -> impl Strategy<Value = String> {
        prop::collection::vec(
            prop_oneof![
                any::<char>(),
                prop::sample::select(vec!['<', '>', '&', '"', '\'', '/', '\\', '\u{2028}', '\0']),
            ],
            0..64,
        )
        .prop_map(String::from_iter)
    }

    proptest! {
        #[test]
        fn html_text_holds_no_markup_and_keeps_the_text(value in hostile()) {
            let escaped = html_text(&value);
            prop_assert!(!escaped.contains(['<', '>']));
            prop_assert_eq!(unescape(&escaped), crate::jobs::distribution::xml_text(&value));
        }

        #[test]
        fn an_attribute_value_cannot_end_its_quotes(value in hostile()) {
            let escaped = html_attribute(&value);
            prop_assert!(!escaped.contains(['<', '>', '"', '\'']));
            prop_assert_eq!(unescape(&escaped), crate::jobs::distribution::xml_text(&value));
        }

        #[test]
        fn script_json_cannot_end_the_element_and_parses_back(key in hostile(), value in hostile()) {
            let document = json!({ key: [value] });
            let written = script_json(&document);
            let breaks = written.contains(['<', '>', '&', '\u{2028}', '\u{2029}']);
            prop_assert!(!breaks, "{}", written);
            prop_assert_eq!(serde_json::from_str::<serde_json::Value>(&written).unwrap(), document);
        }
    }
}
