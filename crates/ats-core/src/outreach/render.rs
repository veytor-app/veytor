#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn outreach_facts_are_literal_and_never_reparsed(name in ".{1,200}") {
            let facts = Facts { full_name: &name, ..Default::default() };
            let rendered = render("Hello {full_name}", &facts).unwrap();
            prop_assert_eq!(rendered.text, format!("Hello {name}"));
            prop_assert_eq!(rendered.facts_used, ["full_name"]);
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
        assert_eq!(rendered.text, "Ada at your team: {skill}");
        assert_eq!(rendered.facts_used, ["first_name", "fallback"]);
        assert_eq!(rendered.missing_facts, ["skill"]);
    }
}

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

#[derive(Default)]
pub struct Rendered {
    pub text: String,
    pub facts_used: Vec<String>,
    pub missing_facts: Vec<String>,
}

fn maximum(name: &str) -> Option<usize> {
    Some(match name {
        "first_name" | "full_name" | "headline" | "job_title" => 200,
        "current_title" | "current_company" => 120,
        "skill" => 60,
        "organization_name" | "sender_name" => 200,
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

pub fn is_parameter(text: &str) -> bool {
    text.strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
        .and_then(placeholder)
        .is_some()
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
pub fn sms_footer_bound() -> usize {
    crate::country_packs::outreach::PACKS
        .iter()
        .flat_map(|p| p.sms)
        .map(|footer| footer.chars().count() + 200 + 200 + 40 + 254 + 256 + 2)
        .max()
        .unwrap_or_default()
}

pub fn render(text: &str, facts: &Facts<'_>) -> Option<Rendered> {
    let mut result = Rendered::default();
    visit(text, |token| {
        let (name, fallback) = match token {
            Token::Literal(s) => {
                result.text.push_str(s);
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
        if !value.trim().is_empty() {
            result.text.push_str(value);
            result.facts_used.push(name.to_owned());
        } else if let Some(fallback) = fallback {
            result.text.push_str(fallback);
            result.facts_used.push("fallback".to_owned());
        } else {
            result.missing_facts.push(name.to_owned());
            result.text.push('{');
            result.text.push_str(name);
            result.text.push('}');
        }
    })?;
    Some(result)
}
