/// A single pass over the original template. Inserted values are never parsed.
#[derive(Default)]
pub struct Facts<'a> {
    pub full_name: &'a str,
    pub current_title: &'a str,
    pub current_company: &'a str,
    pub headline: &'a str,
    pub skill: &'a str,
    pub job_title: &'a str,
    pub organization_name: &'a str,
    pub sender_name: &'a str,
}

#[derive(serde::Serialize, utoipa::ToSchema)]
pub struct FactUse {
    pub placeholder: String,
    pub fact: String,
}

/// A substitution in the rendered field, measured in UTF-16 code units.
#[derive(serde::Serialize, utoipa::ToSchema)]
pub struct FactSpan {
    pub start: usize,
    pub end: usize,
    pub fact: String,
}

#[derive(Default)]
pub struct Rendered {
    pub text: Option<String>,
    pub spans: Vec<FactSpan>,
    pub facts_used: Vec<FactUse>,
    pub missing_facts: Vec<String>,
}

fn maximum(name: &str) -> Option<usize> {
    Some(match name {
        "first_name" | "full_name" | "headline" | "job_title" => 200,
        "current_title" | "current_company" => 120,
        "skill" => 60,
        "organization_name" => 120,
        "sender_name" => 200,
        _ => return None,
    })
}

fn placeholder(raw: &str) -> Option<(&str, Option<&str>)> {
    let (name, fallback) = match raw.split_once('|') {
        Some((name, value)) => {
            if value.trim().is_empty()
                || value.chars().count() > 60
                || value.contains(['{', '}', '|'])
            {
                return None;
            }
            (name, Some(value))
        }
        None => (raw, None),
    };
    maximum(name)?;
    Some((name, fallback))
}

pub fn parameter_name(text: &str) -> Option<&str> {
    let raw = text.strip_prefix('{')?.strip_suffix('}')?;
    placeholder(raw).map(|(name, _)| name)
}

pub fn is_parameter(text: &str) -> bool {
    parameter_name(text).is_some()
}

enum Token<'a> {
    Literal(&'a str),
    Fact(&'a str, Option<&'a str>),
}

fn visit<'a>(mut text: &'a str, mut consume: impl FnMut(Token<'a>)) -> Option<()> {
    while let Some((before, rest)) = text.split_once('{') {
        if before.contains('}') {
            return None;
        }
        consume(Token::Literal(before));
        let (raw, after) = rest.split_once('}')?;
        let (name, fallback) = placeholder(raw)?;
        consume(Token::Fact(name, fallback));
        text = after;
    }
    if text.contains('}') {
        return None;
    }
    consume(Token::Literal(text));
    Some(())
}

pub fn max_length(text: &str) -> Option<usize> {
    let mut length = 0;
    visit(text, |token| {
        length += match token {
            Token::Literal(s) => s.chars().count(),
            Token::Fact(name, _) => maximum(name).unwrap_or_default(),
        }
    })?;
    Some(length)
}

/// Include the longest locale, the two display names, the privacy mailbox and the public link.
pub fn sms_footer_bound(origin: &str) -> usize {
    let origin_length = origin.chars().count();
    let notice = origin_length + "/outreach/notice#token=".len() + 66;
    let portal = crate::portal::portal_path(&"a".repeat(crate::auth::validate::MAX_SLUG_CHARS));
    let contact = 254.max(origin_length + portal.len());
    crate::country_packs::outreach::PACKS
        .iter()
        .flat_map(|p| p.sms)
        .map(|footer| {
            let mut length = 2; // Blank line between the body and footer.
            for part in footer.split_inclusive('}') {
                match part.split_once('{') {
                    Some((literal, slot)) => {
                        length += literal.chars().count()
                            + match slot {
                                "organization_name}" => 120,
                                "job_title}" => 200,
                                "source_label}" => 40,
                                "privacy_contact}" => contact,
                                "notice_link}" => notice,
                                _ => unreachable!("unknown SMS footer placeholder"),
                            };
                    }
                    None => length += part.chars().count(),
                }
            }
            length
        })
        .max()
        .unwrap_or_default()
}

pub fn render(text: &str, facts: &Facts<'_>) -> Option<Rendered> {
    let mut result = Rendered::default();
    let mut output = String::new();
    let mut offset = 0;
    visit(text, |token| {
        let (name, fallback) = match token {
            Token::Literal(s) => {
                output.push_str(s);
                offset += s.encode_utf16().count();
                return;
            }
            Token::Fact(name, fallback) => (name, fallback),
        };
        let value = match name {
            "first_name" => facts
                .full_name
                .split_whitespace()
                .next()
                .unwrap_or_default(),
            "full_name" => facts.full_name,
            "current_title" => facts.current_title,
            "current_company" => facts.current_company,
            "headline" => facts.headline,
            "skill" => facts.skill,
            "job_title" => facts.job_title,
            "organization_name" => facts.organization_name,
            "sender_name" => facts.sender_name,
            _ => unreachable!("validated placeholder"),
        };
        let (replacement, fact) = if !value.trim().is_empty() {
            let source = match name {
                "first_name" => "full_name",
                "skill" => "skills",
                _ => name,
            };
            (value, source)
        } else if let Some(fallback) = fallback {
            (fallback, "fallback")
        } else {
            result.missing_facts.push(name.to_owned());
            return;
        };
        output.push_str(replacement);
        let start = offset;
        offset += replacement.encode_utf16().count();
        result.spans.push(FactSpan {
            start,
            end: offset,
            fact: fact.to_owned(),
        });
        result.facts_used.push(FactUse {
            placeholder: name.to_owned(),
            fact: fact.to_owned(),
        });
    })?;
    if result.missing_facts.is_empty() {
        result.text = Some(output);
    } else {
        result.spans.clear();
    }
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn fact(limit: usize) -> impl Strategy<Value = String> {
        prop_oneof![
            Just(String::new()),
            Just("  ".to_owned()),
            Just("{skill} and {full_name}".to_owned()),
            Just("x".repeat(limit)),
            proptest::string::string_regex(&format!(".{{1,{limit}}}")).unwrap(),
        ]
    }

    proptest! {
        #[test]
        fn outreach_facts_are_literal_and_never_reparsed(
            name in fact(200),
            title in fact(120),
            company in fact(120),
            headline in fact(200),
            skill in fact(60),
            job in fact(200),
            unit in fact(120),
            sender in fact(200),
            parts in prop::collection::vec((
                "[^{}]{0,12}", 0..9usize, prop::option::of("[a-zA-Z0-9 ]{0,59}[a-z]"),
            ), 1..20),
        ) {
            let facts = Facts {
                full_name: &name, current_title: &title, current_company: &company,
                headline: &headline, skill: &skill, job_title: &job,
                organization_name: &unit, sender_name: &sender,
            };
            let slots = [
                ("first_name", "full_name", name.split_whitespace().next().unwrap_or_default()),
                ("full_name", "full_name", name.as_str()),
                ("current_title", "current_title", title.as_str()),
                ("current_company", "current_company", company.as_str()),
                ("headline", "headline", headline.as_str()),
                ("skill", "skills", skill.as_str()),
                ("job_title", "job_title", job.as_str()),
                ("organization_name", "organization_name", unit.as_str()),
                ("sender_name", "sender_name", sender.as_str()),
            ];
            let mut template = String::new();
            let mut expected = String::new();
            let mut used = Vec::new();
            let mut ranges = Vec::new();
            let mut missing = Vec::new();
            for (literal, slot, fallback) in parts {
                template.push_str(&literal);
                expected.push_str(&literal);
                let (key, source, value) = slots[slot];
                template.push('{');
                template.push_str(key);
                if let Some(text) = &fallback {
                    template.push('|');
                    template.push_str(text);
                }
                template.push('}');
                let (fact, replacement) = if !value.trim().is_empty() {
                    (source, value)
                } else if let Some(text) = &fallback {
                    ("fallback", text.as_str())
                } else {
                    missing.push(key);
                    continue;
                };
                let start = expected.encode_utf16().count();
                expected.push_str(replacement);
                ranges.push((start, expected.encode_utf16().count(), fact));
                used.push((key, fact));
            }
            let rendered = render(&template, &facts).unwrap();
            let actual: Vec<_> = rendered.facts_used.iter()
                .map(|item| (item.placeholder.as_str(), item.fact.as_str())).collect();
            prop_assert_eq!(actual, used);
            prop_assert_eq!(&rendered.missing_facts, &missing);
            let spans: Vec<_> = rendered.spans.iter().map(|s| (s.start, s.end, s.fact.as_str())).collect();
            if !missing.is_empty() {
                ranges.clear();
            }
            prop_assert_eq!(spans, ranges);
            prop_assert_eq!(rendered.text, missing.is_empty().then_some(expected));
        }
    }

    #[test]
    fn outreach_fallback_and_missing_facts_are_distinct() {
        let rendered = render(
            "{first_name} at {current_company|your team}: {skill}",
            &Facts {
                full_name: "Ada Lovelace",
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rendered.text, None);
        assert_eq!(
            serde_json::to_value(rendered.facts_used).unwrap(),
            serde_json::json!([
                {"placeholder":"first_name","fact":"full_name"},
                {"placeholder":"current_company","fact":"fallback"}
            ])
        );
        assert_eq!(rendered.missing_facts, ["skill"]);
    }

    #[test]
    fn outreach_sms_bounds_count_the_origin_and_substitutions_once() {
        let origin = "https://ats.example.com";
        assert_eq!(sms_footer_bound(origin), 806);
        assert_eq!(sms_footer_bound("https://ats.example.com:8443"), 811);
        let long = format!(
            "https://{}.{}.{}.{}.com",
            "a".repeat(60),
            "b".repeat(60),
            "c".repeat(60),
            "d".repeat(39)
        );
        assert_eq!(sms_footer_bound(&long), 1069);
    }
}
