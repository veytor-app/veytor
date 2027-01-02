//! Candidate-only citations. The model never supplies timestamps or stored quote text.
use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::interviews::{Segment, Speaker};
use crate::scorecards::Recommendation;

#[derive(Serialize, Deserialize, utoipa::ToSchema)]
pub struct Item {
    #[schema(value_type = String, format = "uuid")]
    pub attribute_id: Uuid,
    pub evidence: Vec<Evidence>,
    #[schema(required = true)]
    pub suggested_rating: Option<Recommendation>,
}

#[derive(Serialize, Deserialize, utoipa::ToSchema)]
pub struct Evidence {
    pub statement: String,
    pub polarity: Polarity,
    pub citations: Vec<InterviewCitation>,
}

#[derive(Clone, Copy, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Polarity {
    Supporting,
    Contradicting,
}

#[derive(Serialize, Deserialize, utoipa::ToSchema)]
pub struct InterviewCitation {
    pub segment_id: u32,
    pub start_ms: u32,
    pub end_ms: u32,
    pub quote: String,
}

/// What the model must answer. The gateway decodes into it, so that a wrongly
/// typed answer gets its repair attempt before anything is validated.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Answer {
    attributes: Vec<Attribute>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Attribute {
    attribute_id: Uuid,
    evidence: Vec<Claim>,
    suggested_rating: Option<Recommendation>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Claim {
    statement: String,
    polarity: Polarity,
    citations: Vec<Reference>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reference {
    segment_id: i64,
    quote: String,
}

/// Preserve byte offsets through whitespace folding, including Unicode whitespace.
/// A match must start and end on a character boundary in the original segment.
fn exact<'a>(text: &'a str, quote: &str) -> Option<&'a str> {
    let wanted = quote.split_whitespace().collect::<Vec<_>>().join(" ");
    if wanted.is_empty() {
        return None;
    }
    let mut folded = String::new();
    let mut offsets = Vec::new();
    let mut gap = false;
    for (start, ch) in text.char_indices() {
        if ch.is_whitespace() {
            gap = !folded.is_empty();
            continue;
        }
        if gap {
            folded.push(' ');
            offsets.push(start);
            gap = false;
        }
        folded.push(ch);
        offsets.extend(start..start + ch.len_utf8());
    }
    let index = folded.find(&wanted)?;
    Some(&text[offsets[index]..=offsets[index + wanted.len() - 1]])
}

fn cite(segments: &HashMap<u32, &Segment>, reference: &Reference) -> Option<InterviewCitation> {
    let id = u32::try_from(reference.segment_id).ok()?;
    let segment = segments.get(&id)?;
    let quote = exact(&segment.text, &reference.quote)?;
    Some(InterviewCitation {
        segment_id: id,
        start_ms: segment.start_ms,
        end_ms: segment.end_ms,
        quote: quote.to_owned(),
    })
}

/// All citations of an item must survive. Return one entry in template order,
/// including attributes the answer omitted.
pub fn validate(template: &[Uuid], transcript: &[Segment], answer: &Answer) -> (Vec<Item>, u32) {
    let segments: HashMap<_, _> = transcript
        .iter()
        .filter(|s| s.speaker == Speaker::Candidate)
        .map(|s| (s.segment_id, s))
        .collect();
    let mut items: Vec<_> = template
        .iter()
        .map(|&attribute_id| Item {
            attribute_id,
            evidence: vec![],
            suggested_rating: None,
        })
        .collect();
    let mut dropped = 0;
    for attr in &answer.attributes {
        let Some(item) = items
            .iter_mut()
            .find(|item| item.attribute_id == attr.attribute_id)
        else {
            dropped += attr.evidence.len() as u32;
            continue;
        };
        for claim in &attr.evidence {
            let citations = claim
                .citations
                .iter()
                .map(|r| cite(&segments, r))
                .collect::<Option<Vec<_>>>();
            if let Some(citations) =
                citations.filter(|c| !c.is_empty() && c.len() <= 3 && item.evidence.len() < 5)
            {
                item.evidence.push(Evidence {
                    statement: claim.statement.clone(),
                    polarity: claim.polarity,
                    citations,
                });
                item.suggested_rating = attr.suggested_rating;
            } else {
                dropped += 1;
            }
        }
    }
    (items, dropped)
}
