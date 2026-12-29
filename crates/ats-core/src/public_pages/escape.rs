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

/// `value` as inline Markdown on one line, in a heading, a list item, a paragraph or the text of
/// a link. It reads as the same words and starts no block, link, image, emphasis or HTML.
pub fn markdown_text(value: &str) -> String {
    let value = crate::jobs::distribution::xml_text(value);
    // One line: a line break could start a block, and leading space an indented code block.
    let line = value.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut escaped = String::with_capacity(line.len());
    // Where the marker of an ordered list would end.
    let number_end = line
        .find(|c: char| !c.is_ascii_digit())
        .filter(|&at| at > 0);
    for (at, c) in line.char_indices() {
        let marks = match c {
            '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '&' | '#' | '|' | '~' | '@' => true,
            // A list, a thematic break, a heading underline or a table delimiter.
            '-' | '+' | '=' | ':' if at == 0 => true,
            '.' | ')' if Some(at) == number_end => true,
            // Addresses that Markdown readers link without any markup.
            ':' => line[at + 1..].starts_with("//"),
            '.' => line[..at]
                .get(at.saturating_sub(3)..)
                .is_some_and(|before| before.eq_ignore_ascii_case("www")),
            _ => false,
        };
        if marks {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

/// `value` as Markdown paragraphs and lists, as the public job page shows a description: blank
/// lines separate blocks, and a line that starts with `- ` is a list item. Every line goes
/// through [`markdown_text`].
pub fn markdown_block(value: &str) -> String {
    let value = value.replace("\r\n", "\n").replace('\r', "\n");
    let mut markdown = String::with_capacity(value.len());
    // Whether the open block is a list, if one is open.
    let mut open: Option<bool> = None;
    for line in value.split('\n') {
        let item = line.strip_prefix("- ");
        let text = markdown_text(item.unwrap_or(line));
        if text.is_empty() && item.is_none() {
            open = None;
            continue;
        }
        let list = item.is_some();
        if !markdown.is_empty() {
            markdown.push_str(if open == Some(list) { "\n" } else { "\n\n" });
        }
        if list {
            markdown.push_str("- ");
        }
        markdown.push_str(&text);
        open = Some(list);
    }
    markdown
}

/// `value` as a double-quoted YAML scalar, quotes included: on one line, and it parses back to
/// `value`.
pub fn yaml_string(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('"');
    for c in crate::jobs::distribution::xml_text(value).chars() {
        match c {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            '\n' => quoted.push_str("\\n"),
            '\r' => quoted.push_str("\\r"),
            '\t' => quoted.push_str("\\t"),
            // Characters that YAML does not print as they are, or reads as a line break.
            '\u{7F}'..='\u{9F}' | '\u{2028}' | '\u{2029}' | '\u{FEFF}' => {
                quoted.push_str(&format!("\\u{:04X}", u32::from(c)));
            }
            c => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted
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

    /// What a Markdown reader sees in `markdown`: the names of its elements, and its text.
    fn read(markdown: &str) -> (Vec<String>, String) {
        use pulldown_cmark::{Event, Options, Parser, Tag};

        // The extensions of GitHub Flavored Markdown.
        let github = Options::ENABLE_TABLES
            | Options::ENABLE_FOOTNOTES
            | Options::ENABLE_STRIKETHROUGH
            | Options::ENABLE_TASKLISTS;
        let (mut elements, mut text) = (Vec::new(), String::new());
        for event in Parser::new_ext(markdown, github) {
            match event {
                Event::Start(Tag::Paragraph) => elements.push("p".to_owned()),
                Event::Start(Tag::Heading { level, .. }) => elements.push(level.to_string()),
                Event::Start(Tag::List(None)) => elements.push("ul".to_owned()),
                Event::Start(Tag::Item) => elements.push("li".to_owned()),
                Event::Start(tag) => elements.push(format!("{tag:?}")),
                Event::Text(part) => text.push_str(&part),
                Event::SoftBreak => text.push(' '),
                Event::End(_) => {}
                other => elements.push(format!("{other:?}")),
            }
        }
        (elements, text)
    }

    /// The words of `value`, which is what one line of Markdown can keep of it.
    fn words(value: &str) -> String {
        crate::jobs::distribution::xml_text(value)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Strings made of the pieces of Markdown and YAML syntax.
    fn syntax() -> impl Strategy<Value = String> {
        let pieces = vec![
            "# ",
            "## ",
            "- ",
            "+ ",
            "* ",
            "1. ",
            "12) ",
            "> ",
            "```",
            "~~~",
            "    ",
            "\n",
            "\r\n",
            "===",
            "---",
            "...",
            "[a]",
            "(b)",
            "![",
            "]: ",
            "<a>",
            "http://x.y",
            "www.x.y",
            "a@b.co",
            "&amp;",
            "|",
            ":--",
            "\\",
            "\"",
            "'",
            "key: ",
            "_",
            "**",
            " ",
            "word",
            "é",
            "\u{85}",
            "\u{2028}",
            "\0",
        ];
        prop::collection::vec(
            prop_oneof![
                prop::sample::select(pieces).prop_map(str::to_owned),
                any::<char>().prop_map(String::from),
            ],
            0..24,
        )
        .prop_map(|pieces| pieces.concat())
    }

    #[test]
    fn markdown_breaks_the_addresses_that_readers_link_without_markup() {
        assert_eq!(
            markdown_text("see http://x.example, WWW.x.example or a@x.example"),
            "see http\\://x.example, WWW\\.x.example or a\\@x.example"
        );
    }

    #[test]
    fn markdown_keeps_the_paragraphs_and_lists_of_a_description() {
        assert_eq!(
            markdown_block("Build services.\r\nRun them.\n\n- Rust\n- SQL\n# not a heading"),
            "Build services.\nRun them.\n\n- Rust\n- SQL\n\n\\# not a heading"
        );
    }

    proptest! {
        #[test]
        fn markdown_text_adds_no_element_wherever_it_stands(value in syntax()) {
            let escaped = markdown_text(&value);
            prop_assert!(!escaped.contains(['\n', '\r']));
            let words = words(&value);
            for (before, elements) in [("", vec!["p"]), ("## ", vec!["h2"]), ("- ", vec!["ul", "li"])] {
                let (read, text) = read(&format!("{before}{escaped}"));
                let elements: Vec<String> = if words.is_empty() {
                    elements.iter().filter(|e| **e != "p").map(|e| (*e).to_owned()).collect()
                } else {
                    elements.iter().map(|e| (*e).to_owned()).collect()
                };
                prop_assert_eq!(&read, &elements, "{:?}", escaped);
                prop_assert_eq!(&text, &words, "{:?}", escaped);
            }
            let (read, text) = read(&format!("[{escaped}](https://x.example/)"));
            prop_assert_eq!(read.len(), 2, "{:?}", escaped);
            prop_assert_eq!(&text, &words);
        }

        #[test]
        fn markdown_block_adds_only_paragraphs_and_lists(value in syntax()) {
            let (elements, _) = read(&markdown_block(&value));
            prop_assert!(
                elements.iter().all(|e| ["p", "ul", "li"].contains(&e.as_str())),
                "{:?}: {:?}", value, elements
            );
        }

        #[test]
        fn yaml_string_adds_no_key_and_parses_back(value in prop_oneof![syntax(), hostile()]) {
            let front = format!("title: {}\nposted: 1\n", yaml_string(&value));
            prop_assert_eq!(front.lines().count(), 2, "{:?}", front);
            let documents = yaml_rust2::YamlLoader::load_from_str(&front)
                .map_err(|err| TestCaseError::fail(format!("{err}: {front:?}")))?;
            prop_assert_eq!(documents.len(), 1);
            let keys = documents[0].as_hash().map(|map| map.len());
            prop_assert_eq!(keys, Some(2));
            let title = crate::jobs::distribution::xml_text(&value);
            prop_assert_eq!(documents[0]["title"].as_str(), Some(title.as_str()));
        }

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
