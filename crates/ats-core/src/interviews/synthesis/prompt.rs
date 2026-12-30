//! Structured evidence only, with whole transcript segments in the configured input budget.
use crate::ai::{CandidateRequest, GatewaySettings, JsonSchema};
use crate::db::DbError;
use crate::interviews::{Segment, Speaker};
use crate::jobs::ScorecardAttribute;
use crate::privacy::guard::ConsentProof;
use crate::tenancy::TenantTx;
use serde_json::json;

pub(super) const INSTRUCTIONS: &str = "Draft evidence for each template attribute from the candidate's words only. Cite exact quotes from candidate segments with their IDs. Use only job-related content. Never infer or evaluate tone, emotion, sentiment, confidence, fluency, pace, accent, pronunciation, appearance or gaze. Do not decide or rank. Leave ratings null without evidence.";

fn schema() -> JsonSchema {
    let citation = json!({"type":"object","additionalProperties":false,
    "required":["segment_id","quote"],"properties":{
        "segment_id":{"type":"integer"},"quote":{"type":"string","minLength":1,"maxLength":300}
    }});
    let evidence = json!({"type":"object","additionalProperties":false,
    "required":["statement","polarity","citations"],"properties":{
        "statement":{"type":"string","minLength":1,"maxLength":240},
        "polarity":{"type":"string","enum":["supporting","contradicting"]},
        "citations":{"type":"array","minItems":1,"maxItems":3,"items":citation}
    }});
    let attribute = json!({"type":"object","additionalProperties":false,
    "required":["attribute_id","evidence","suggested_rating"],"properties":{
        "attribute_id":{"type":"string","format":"uuid"},
        "evidence":{"type":"array","maxItems":5,"items":evidence},
        "suggested_rating":{"type":["string","null"],"enum":["strong_no","no","yes","strong_yes",null]}
    }});
    JsonSchema::new(json!({"type":"object","additionalProperties":false,
        "required":["attributes"],"properties":{"attributes":{"type":"array","maxItems":20,"items":attribute}}
    })).expect("fixed synthesis schema")
}

pub(super) fn build(
    tx: &mut TenantTx,
    proof: &ConsentProof,
    template: &[ScorecardAttribute],
    segments: &[Segment],
    settings: &GatewaySettings,
) -> Result<Option<(CandidateRequest, Vec<Segment>)>, DbError> {
    let attributes = serde_json::to_string(template).map_err(|e| DbError::Query(Box::new(e)))?;
    let mut content = format!("{{\"attributes\":{attributes},\"segments\":[");
    let budget = settings.max_untrusted_input_chars.min(
        usize::try_from(settings.max_input_tokens.saturating_mul(4))
            .unwrap_or(usize::MAX)
            .saturating_sub(
                INSTRUCTIONS.len() + crate::ai::sanitize::DATA_NOT_INSTRUCTIONS.len() + 256,
            ),
    );
    let mut left = budget.saturating_sub(content.chars().count() + 2);
    let mut selected = Vec::new();
    for candidate in [true, false] {
        for (index, segment) in segments
            .iter()
            .enumerate()
            .filter(|(_, s)| (s.speaker == Speaker::Candidate) == candidate)
        {
            let value = json!({"segment_id":segment.segment_id,"speaker":segment.speaker,"text":segment.text}).to_string();
            let size = value.chars().count() + 1;
            if size <= left {
                left -= size;
                selected.push((index, value));
            }
        }
        if selected.is_empty() {
            return Ok(None);
        }
    }
    selected.sort_unstable_by_key(|(index, _)| *index);
    let mut sent = Vec::new();
    for (index, value) in selected {
        if !sent.is_empty() {
            content.push(',');
        }
        content.push_str(&value);
        sent.push(segments[index].clone());
    }
    content.push_str("]}");
    let input = crate::privacy::ai_inputs::interview_transcript(tx, proof, content)
        .map_err(|e| DbError::Query(Box::new(e)))?;
    Ok(Some((
        CandidateRequest {
            instructions: INSTRUCTIONS.into(),
            inputs: vec![input],
            image: None,
            schema: schema(),
            max_output_tokens: 4096,
        },
        sent,
    )))
}
