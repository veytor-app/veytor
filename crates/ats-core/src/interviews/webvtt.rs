//! WebVTT transcripts for human interviews (spec §6.2).

use std::collections::HashSet;
use std::sync::Arc;

pub const MAX_BYTES: usize = 5 * 1024 * 1024;
const MAX_CUES: usize = 5000;
const MAX_CHARACTERS: usize = 4000;
const MAX_SPEAKERS: usize = 10;
const MAX_MS: u32 = 4 * 60 * 60 * 1000;

/// A cue before staff assign roles. A leading cue may have no preceding speaker.
#[derive(Clone, PartialEq, Eq)]
pub struct Cue {
    pub start_ms: u32,
    pub end_ms: u32,
    pub label: Option<Arc<str>>,
    pub text: String,
}

// Keep the original array shape. Only a label's first cue carries its text.
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct StoredCue {
    start_ms: u32,
    end_ms: u32,
    label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    label_ref: Option<usize>,
    text: String,
}

pub(super) fn encode(cues: &[Cue]) -> Vec<StoredCue> {
    let mut first = std::collections::HashMap::new();
    cues.iter()
        .enumerate()
        .map(|(index, cue)| {
            let (label, label_ref) = match cue.label.as_deref() {
                None => (None, None),
                Some(name) => match first.entry(name) {
                    std::collections::hash_map::Entry::Occupied(entry) => {
                        (None, Some(*entry.get()))
                    }
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        entry.insert(index);
                        (Some(name.to_owned()), None)
                    }
                },
            };
            StoredCue {
                start_ms: cue.start_ms,
                end_ms: cue.end_ms,
                label,
                label_ref,
                text: cue.text.clone(),
            }
        })
        .collect()
}

pub(super) fn decode(stored: Vec<StoredCue>) -> Result<Vec<Cue>, crate::db::DbError> {
    let mut cues: Vec<Cue> = Vec::with_capacity(stored.len());
    for cue in stored {
        let label = match cue.label_ref {
            None => cue.label.map(Arc::from),
            Some(index) => Some(
                cues.get(index)
                    .and_then(|first| first.label.clone())
                    .ok_or_else(|| {
                        crate::db::DbError::Query(Box::new(std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            "invalid speaker reference",
                        )))
                    })?,
            ),
        };
        cues.push(Cue {
            start_ms: cue.start_ms,
            end_ms: cue.end_ms,
            label,
            text: cue.text,
        });
    }
    Ok(cues)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("transcript.not_webvtt")]
    NotWebVtt,
    #[error("transcript.too_large")]
    TooLarge,
    #[error("transcript.too_many_cues")]
    TooManyCues,
    #[error("transcript.cue_too_long")]
    CueTooLong,
    #[error("transcript.bad_timing")]
    BadTiming,
    #[error("transcript.no_speakers")]
    NoSpeakers,
    #[error("transcript.too_many_speakers")]
    TooManySpeakers,
}

/// Parse a bounded UTF-8 upload without retaining the original file or logging its contents.
pub fn parse(bytes: &[u8]) -> Result<Vec<Cue>, Error> {
    if bytes.len() > MAX_BYTES {
        return Err(Error::TooLarge);
    }
    let input = std::str::from_utf8(bytes).map_err(|_| Error::NotWebVtt)?;
    if input.contains('\0') {
        return Err(Error::NotWebVtt);
    }
    let input = input
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let mut lines = input.lines();
    let header = lines.next().ok_or(Error::NotWebVtt)?;
    if header != "WEBVTT" && !header.starts_with("WEBVTT ") && !header.starts_with("WEBVTT\t") {
        return Err(Error::NotWebVtt);
    }
    for line in lines.by_ref() {
        if line.is_empty() {
            break;
        }
        if line.contains("-->") {
            return Err(Error::NotWebVtt);
        }
    }

    let mut cues: Vec<Cue> = Vec::new();
    let mut speakers = HashSet::new();
    while let Some(first) = lines.next() {
        if first.is_empty() {
            continue;
        }
        if matches!(first, "NOTE" | "STYLE" | "REGION")
            || first.starts_with("NOTE ")
            || first.starts_with("NOTE\t")
        {
            for line in lines.by_ref() {
                if line.is_empty() {
                    break;
                }
            }
            continue;
        }
        if cues.len() == MAX_CUES {
            return Err(Error::TooManyCues);
        }
        let timing = if first.contains("-->") {
            first
        } else {
            lines.next().ok_or(Error::BadTiming)?
        };
        let (start, end) = timing.split_once("-->").ok_or(Error::BadTiming)?;
        let start_ms = timestamp(start.trim())?;
        let end_ms = timestamp(end.split_whitespace().next().ok_or(Error::BadTiming)?)?;
        if end_ms < start_ms || cues.last().is_some_and(|cue| start_ms < cue.start_ms) {
            return Err(Error::BadTiming);
        }
        let mut payload = String::new();
        for line in lines.by_ref() {
            if line.is_empty() {
                break;
            }
            if !payload.is_empty() {
                payload.push('\n');
            }
            payload.push_str(line);
        }
        let (label, text) = speaker_and_text(&payload);
        if text.chars().count() > MAX_CHARACTERS {
            return Err(Error::CueTooLong);
        }
        let label = label.or_else(|| cues.last().and_then(|cue| cue.label.clone()));
        if let Some(name) = &label {
            speakers.insert(name.clone());
            if speakers.len() > MAX_SPEAKERS {
                return Err(Error::TooManySpeakers);
            }
        }
        cues.push(Cue {
            start_ms,
            end_ms,
            label,
            text,
        });
    }
    if speakers.is_empty() {
        return Err(Error::NoSpeakers);
    }
    Ok(cues)
}

fn timestamp(value: &str) -> Result<u32, Error> {
    let (clock, ms) = value.split_once('.').ok_or(Error::BadTiming)?;
    let (hours, minutes, seconds) = match clock.split(':').collect::<Vec<_>>().as_slice() {
        [minutes, seconds] => ("00", *minutes, *seconds),
        [hours, minutes, seconds] if hours.len() >= 2 => (*hours, *minutes, *seconds),
        _ => return Err(Error::BadTiming),
    };
    let number = |part: &str, length: usize| {
        if part.len() != length || !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(Error::BadTiming);
        }
        part.parse::<u32>().map_err(|_| Error::BadTiming)
    };
    let hours = number(hours, hours.len())?;
    let minutes = number(minutes, 2)?;
    let seconds = number(seconds, 2)?;
    let ms = number(ms, 3)?;
    if hours > 4 || minutes > 59 || seconds > 59 {
        return Err(Error::BadTiming);
    }
    let total = ((hours * 60 + minutes) * 60 + seconds) * 1000 + ms;
    if total > MAX_MS {
        return Err(Error::BadTiming);
    }
    Ok(total)
}

fn speaker_and_text(payload: &str) -> (Option<Arc<str>>, String) {
    let mut voice = None;
    let mut visible = String::new();
    let mut remaining = payload;
    while let Some((before, tag)) = remaining.split_once('<') {
        visible.push_str(before);
        let Some((tag, after)) = tag.split_once('>') else {
            visible.push('<');
            remaining = tag;
            break;
        };
        if let Some(name) = tag.strip_prefix("v ").filter(|_| voice.is_none()) {
            let name = name.trim();
            if !name.is_empty() {
                voice = Some(Arc::from(name));
            }
        }
        remaining = after;
    }
    visible.push_str(remaining);
    if let Some((name, text)) = visible
        .split_once(": ")
        .filter(|(name, _)| voice.is_none() && !name.contains('\n') && !name.trim().is_empty())
    {
        return (Some(Arc::from(name.trim())), text.to_owned());
    }
    (voice, visible)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inherited_labels_are_stored_once() {
        let label = "a".repeat(300 * 1024);
        let input = format!(
            "WEBVTT\n\n00:00.000 --> 00:01.000\n<v {label}>First</v>\n{}",
            "\n00:01.000 --> 00:02.000\nNext\n".repeat(4999)
        );
        let cues = parse(input.as_bytes()).unwrap();
        let json = serde_json::to_vec(&encode(&cues)).unwrap();
        assert!(json.len() < 1024 * 1024);
        assert!(decode(serde_json::from_slice(&json).unwrap()).unwrap() == cues);
    }

    #[test]
    fn voice_and_inherited_labels_preserve_cue_order() {
        let input =
            b"WEBVTT\n\n00:00:01.020 --> 00:00:02.000\n<v Alex>One\n\n00:02.000 --> 00:03.000\nTwo";
        let cues = parse(input).unwrap();
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].start_ms, 1020);
        assert_eq!(cues[0].end_ms, 2000);
        assert_eq!(cues[0].text, "One");
        assert_eq!(cues[1].text, "Two");
        assert_eq!(cues[0].label.as_deref(), Some("Alex"));
        assert_eq!(cues[1].label.as_deref(), Some("Alex"));
    }

    #[test]
    fn meeting_exports_preserve_speakers_and_visible_text() {
        for (input, second_label, first_text) in [
            (
                include_bytes!("zoom.vtt").as_slice(),
                "Alex Green",
                "We worked on two releases.",
            ),
            (
                include_bytes!("teams.vtt").as_slice(),
                "Sam Lee",
                "We worked on\ntwo releases.",
            ),
            (
                include_bytes!("meet.vtt").as_slice(),
                "Sam Lee",
                "We worked on two releases.",
            ),
        ] {
            let cues = parse(input).unwrap();
            assert_eq!(cues.len(), 2);
            assert_eq!(cues[0].label.as_deref(), Some("Alex Green"));
            assert_eq!(cues[0].text, first_text);
            assert_eq!(cues[1].label.as_deref(), Some(second_label));
        }
    }

    #[test]
    fn leading_cue_is_not_attributed_to_a_later_speaker() {
        let cues = parse(b"\xef\xbb\xbfWEBVTT\r\n\r\nNOTE comment\r\nskip\r\n\r\n00:00.000 --> 00:01.000\r\nWelcome\r\n\r\n00:01.000 --> 00:02.000\r\n<v Sam>Topic: work</v>").unwrap();
        assert!(cues[0].label.is_none());
        assert_eq!(cues[1].label.as_deref(), Some("Sam"));
        assert_eq!(cues[1].text, "Topic: work");
    }

    #[test]
    fn rejects_invalid_transcripts_with_stable_codes() {
        let cue = "00:00.000 --> 00:01.000\nSam: Hello\n\n";
        let input = |body: &str| format!("WEBVTT\n\n{body}").into_bytes();
        let cases = [
            (b"Hello".to_vec(), Error::NotWebVtt),
            (b"WEBVTT\n\n\xff".to_vec(), Error::NotWebVtt),
            (vec![b'a'; MAX_BYTES + 1], Error::TooLarge),
            (input(&cue.repeat(5001)), Error::TooManyCues),
            (
                input(&format!(
                    "00:00.000 --> 00:01.000\nSam: {}",
                    "a".repeat(4001)
                )),
                Error::CueTooLong,
            ),
            (
                input("00:01.000 --> 00:00.000\nSam: Hello"),
                Error::BadTiming,
            ),
            (
                input(&format!("00:01.000 --> 00:02.000\nSam: Hello\n\n{cue}")),
                Error::BadTiming,
            ),
            (
                input("00:00.000 --> 04:00:00.001\nSam: Hello"),
                Error::BadTiming,
            ),
            (input("00:00.000 --> 00:01.000\nHello"), Error::NoSpeakers),
            (
                input(
                    &(0..11)
                        .map(|i| format!("00:00.000 --> 00:01.000\nSpeaker {i}: Hello\n\n"))
                        .collect::<String>(),
                ),
                Error::TooManySpeakers,
            ),
        ];
        for (bytes, error) in cases {
            assert_eq!(parse(&bytes).err(), Some(error));
        }
        assert_eq!(parse(&input(&cue.repeat(5000))).unwrap().len(), 5000);
        assert!(
            parse(&input(&format!(
                "00:00.000 --> 04:00:00.000\nSam: {}",
                "a".repeat(4000)
            )))
            .is_ok()
        );
    }

    proptest::proptest! {
        #[test]
        fn cue_lists_round_trip(
            entries in proptest::collection::vec((0u32..30000, 0u32..90000, 0u8..10, "[a-zA-Z0-9 ]{1,80}"), 1..50)
        ) {
            use std::fmt::Write;
            let timestamp = |ms: u32| format!("{:02}:{:02}:{:02}.{:03}", ms / 3600000, ms / 60000 % 60, ms / 1000 % 60, ms % 1000);
            let mut input = String::from("WEBVTT\n\n");
            let mut start = 0;
            for (delta, duration, speaker, text) in &entries {
                start += delta;
                writeln!(input, "{} --> {}\n<v Speaker {speaker}>{text}</v>\n", timestamp(start), timestamp(start + duration)).unwrap();
            }
            let cues = parse(input.as_bytes()).unwrap();
            proptest::prop_assert_eq!(cues.len(), entries.len());
            let mut expected_start = 0;
            for (cue, (delta, duration, speaker, text)) in cues.iter().zip(entries) {
                expected_start += delta;
                proptest::prop_assert_eq!(cue.start_ms, expected_start);
                proptest::prop_assert_eq!(cue.end_ms, expected_start + duration);
                let expected = format!("Speaker {speaker}");
                proptest::prop_assert_eq!(cue.label.as_deref(), Some(expected.as_str()));
                proptest::prop_assert_eq!(&cue.text, &text);
            }
        }
    }
}
