//! Map the original WebVTT labels to roles on every assignment (spec §6.2).

use std::collections::{HashMap, HashSet};

use super::{Segment, Speaker, SpeakerRole, webvtt::Cue};

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("speakers.incomplete")]
    Incomplete,
    #[error("speakers.no_candidate")]
    NoCandidate,
}

/// Distinct labels in order of first appearance, including inherited labels only once.
pub fn labels(cues: &[Cue]) -> Vec<&str> {
    let mut seen = HashSet::new();
    cues.iter()
        .filter_map(|cue| cue.label.as_deref())
        .filter(|label| seen.insert(*label))
        .collect()
}

/// A leading unlabelled cue is never evidence from the candidate.
pub fn assign(cues: &[Cue], roles: &[(&str, SpeakerRole)]) -> Result<Vec<Segment>, Error> {
    let labels = labels(cues);
    let by_label: HashMap<_, _> = roles.iter().copied().collect();
    if roles.len() != labels.len() || labels.iter().any(|label| !by_label.contains_key(label)) {
        return Err(Error::Incomplete);
    }
    if !by_label
        .values()
        .any(|role| *role == SpeakerRole::Candidate)
    {
        return Err(Error::NoCandidate);
    }
    Ok(cues
        .iter()
        .enumerate()
        .map(|(index, cue)| Segment {
            segment_id: index as u32 + 1,
            speaker: cue
                .label
                .as_deref()
                .map_or(Speaker::Other, |label| by_label[label].into()),
            start_ms: cue.start_ms,
            end_ms: cue.end_ms,
            text: cue.text.clone(),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interviews::webvtt;

    #[test]
    fn changing_roles_preserves_the_original_cues() {
        let cues = webvtt::parse(b"WEBVTT\n\n00:00.000 --> 00:01.000\nWelcome\n\n00:01.000 --> 00:02.000\nAlex: Hello\n\n00:02.000 --> 00:03.000\nThanks\n\n00:03.000 --> 00:04.000\nLee: Good morning\n").unwrap();
        let original = assign(
            &cues,
            &[
                ("Alex", SpeakerRole::Candidate),
                ("Lee", SpeakerRole::Interviewer),
            ],
        )
        .unwrap();
        assert_eq!(labels(&cues), ["Alex", "Lee"]);
        let corrected = assign(
            &cues,
            &[
                ("Lee", SpeakerRole::Candidate),
                ("Alex", SpeakerRole::Other),
            ],
        )
        .unwrap();
        assert_eq!(
            original.iter().map(|s| s.speaker).collect::<Vec<_>>(),
            [
                Speaker::Other,
                Speaker::Candidate,
                Speaker::Candidate,
                Speaker::Interviewer
            ]
        );
        assert_eq!(
            corrected.iter().map(|s| s.speaker).collect::<Vec<_>>(),
            [
                Speaker::Other,
                Speaker::Other,
                Speaker::Other,
                Speaker::Candidate
            ]
        );
        for (index, segment) in corrected.iter().enumerate() {
            assert_eq!(segment.segment_id, index as u32 + 1);
            assert_eq!(segment.start_ms, cues[index].start_ms);
            assert_eq!(segment.end_ms, cues[index].end_ms);
            assert_eq!(segment.text, cues[index].text);
        }
    }

    #[test]
    fn every_label_needs_exactly_one_role_and_one_must_be_a_candidate() {
        let cues = webvtt::parse(b"WEBVTT\n\n00:00.000 --> 00:01.000\nAlex: Hello\n\n00:01.000 --> 00:02.000\nLee: Welcome\n").unwrap();
        let candidate = ("Alex", SpeakerRole::Candidate);
        let interviewer = ("Lee", SpeakerRole::Interviewer);
        for invalid in [
            vec![candidate],
            vec![candidate, candidate],
            vec![candidate, interviewer, candidate],
            vec![candidate, ("Unknown", SpeakerRole::Other)],
        ] {
            assert_eq!(assign(&cues, &invalid), Err(Error::Incomplete));
        }
        assert_eq!(
            assign(&cues, &[("Alex", SpeakerRole::Other), interviewer]),
            Err(Error::NoCandidate)
        );
    }

    proptest::proptest! {
        #[test]
        fn reassignment_keeps_segment_identity_and_only_marks_selected_labels(
            names in proptest::collection::vec(0..10usize, 1..100),
            selected in 0..10usize,
        ) {
            let cues: Vec<_> = names.iter().enumerate().map(|(index, name)| Cue {
                start_ms: index as u32,
                end_ms: index as u32 + 1,
                label: Some(name.to_string().into()),
                text: index.to_string(),
            }).collect();
            let candidate = names[selected % names.len()].to_string();
            let roles: Vec<_> = labels(&cues).into_iter().map(|label| {
                let role = if label == candidate { SpeakerRole::Candidate } else { SpeakerRole::Interviewer };
                (label, role)
            }).collect();
            let segments = assign(&cues, &roles).unwrap();
            proptest::prop_assert_eq!(segments.len(), cues.len());
            for (index, segment) in segments.iter().enumerate() {
                proptest::prop_assert_eq!(segment.segment_id, index as u32 + 1);
                proptest::prop_assert_eq!(segment.speaker == Speaker::Candidate, names[index].to_string() == candidate);
            }
        }
    }
}
