//! The two facts Veytor reads from an Ogg Opus voice note (spec §7.10): its duration and the
//! comments of its `OpusTags` header. The input is untrusted: anything unexpected is `None`.

/// Opus granule positions count 48 kHz samples, whatever the input rate was (RFC 7845 §4).
const SAMPLE_RATE: u64 = 48_000;

struct Page<'a> {
    granule: u64,
    flags: u8,
    serial: u32,
    lacing: &'a [u8],
    body: &'a [u8],
}

fn page(bytes: &[u8]) -> Option<(Page<'_>, &[u8])> {
    let header = bytes.get(..27)?;
    if &header[..4] != b"OggS" || header[4] != 0 {
        return None;
    }
    let lacing = bytes.get(27..27 + usize::from(header[26]))?;
    let length: usize = lacing.iter().map(|&segment| usize::from(segment)).sum();
    let start = 27 + lacing.len();
    let body = bytes.get(start..start + length)?;
    let page = Page {
        flags: header[5],
        granule: u64::from_le_bytes(header[6..14].try_into().ok()?),
        serial: u32::from_le_bytes(header[14..18].try_into().ok()?),
        lacing,
        body,
    };
    Some((page, &bytes[start + length..]))
}

/// The identification and comment headers, the first two packets of the first logical stream.
fn headers(mut bytes: &[u8]) -> Option<(u32, Vec<u8>, Vec<u8>)> {
    let mut packets = Vec::with_capacity(2);
    let mut packet = Vec::new();
    let mut stream = None;
    while packets.len() < 2 {
        let (page, rest) = page(bytes)?;
        bytes = rest;
        if *stream.get_or_insert(page.serial) != page.serial {
            continue;
        }
        let mut body = page.body;
        for &segment in page.lacing {
            let (part, remaining) = body.split_at_checked(usize::from(segment))?;
            body = remaining;
            packet.extend_from_slice(part);
            if segment < 255 && packets.len() < 2 {
                packets.push(std::mem::take(&mut packet));
            }
        }
    }
    let tags = packets.pop()?;
    let head = packets.pop()?;
    Some((stream?, head, tags))
}

/// The duration of the Opus stream in seconds, rounded up.
pub fn opus_seconds(bytes: &[u8]) -> Option<u32> {
    let (stream, head, _) = headers(bytes)?;
    if !head.starts_with(b"OpusHead") {
        return None;
    }
    let pre_skip = u64::from(u16::from_le_bytes(head.get(10..12)?.try_into().ok()?));
    let mut rest = bytes;
    let mut last = 0;
    // Only a single logical stream with a final granule can establish a duration.
    loop {
        let (page, after) = page(rest)?;
        if page.serial != stream || (page.flags & 2 != 0) != (rest.len() == bytes.len()) {
            return None;
        }
        if page.granule != u64::MAX {
            if page.granule < last {
                return None;
            }
            last = page.granule;
        }
        if page.flags & 4 != 0 {
            if !after.is_empty() || page.granule == u64::MAX || *page.lacing.last()? == 255 {
                return None;
            }
            return u32::try_from(last.checked_sub(pre_skip)?.div_ceil(SAMPLE_RATE)).ok();
        }
        rest = after;
    }
}

/// The value of the first `name=value` comment of the `OpusTags` header. Names are compared
/// without regard to ASCII case (RFC 7845 §5.2).
pub fn opus_comment(bytes: &[u8], name: &str) -> Option<String> {
    let (_, _, tags) = headers(bytes)?;
    let mut rest = tags.strip_prefix(b"OpusTags")?;
    let mut take = |length: usize| {
        let (part, remaining) = rest.split_at_checked(length)?;
        rest = remaining;
        Some(part)
    };
    let number = |part: &[u8]| Some(u32::from_le_bytes(part.try_into().ok()?) as usize);
    let vendor = number(take(4)?)?;
    take(vendor)?;
    for _ in 0..number(take(4)?)? {
        let length = number(take(4)?)?;
        let comment = std::str::from_utf8(take(length)?).ok()?;
        if let Some((key, value)) = comment.split_once('=')
            && key.eq_ignore_ascii_case(name)
        {
            return Some(value.to_owned());
        }
    }
    None
}

/// A silent Ogg Opus file of `seconds` that carries `comments`, for tests.
#[cfg(any(test, feature = "test-support"))]
pub fn opus_fixture(seconds: u32, comments: &[(&str, &str)]) -> Vec<u8> {
    const PRE_SKIP: u16 = 312;
    let mut head = b"OpusHead\x01\x01".to_vec();
    head.extend_from_slice(&PRE_SKIP.to_le_bytes());
    head.extend_from_slice(&48_000u32.to_le_bytes());
    head.extend_from_slice(&[0, 0, 0]);
    let mut tags = b"OpusTags".to_vec();
    tags.extend_from_slice(&4u32.to_le_bytes());
    tags.extend_from_slice(b"test");
    tags.extend_from_slice(&(comments.len() as u32).to_le_bytes());
    for (name, value) in comments {
        let comment = format!("{name}={value}");
        tags.extend_from_slice(&(comment.len() as u32).to_le_bytes());
        tags.extend_from_slice(comment.as_bytes());
    }
    let granule = u64::from(seconds) * SAMPLE_RATE + u64::from(PRE_SKIP);
    let mut file = Vec::new();
    let mut sequence = 0;
    // One code-3 packet with a single silent 20 ms frame stands for the audio.
    let audio: &[u8] = &[0xf8, 0xff, 0xfe];
    for (packet, granule, flags) in [
        (head.as_slice(), 0, 2),
        (tags.as_slice(), 0, 0),
        (audio, granule, 4),
    ] {
        write_packet(&mut file, &mut sequence, packet, granule, flags);
    }
    file
}

/// Writes one packet on as many pages as it needs.
#[cfg(any(test, feature = "test-support"))]
fn write_packet(file: &mut Vec<u8>, sequence: &mut u32, packet: &[u8], granule: u64, flags: u8) {
    let mut lacing = vec![255u8; packet.len() / 255];
    lacing.push((packet.len() % 255) as u8);
    let mut body = packet;
    let pages = lacing.chunks(255).count();
    for (index, segments) in lacing.chunks(255).enumerate() {
        let length: usize = segments.iter().map(|&s| usize::from(s)).sum();
        let (part, rest) = body.split_at(length);
        body = rest;
        let start = file.len();
        let ends = index + 1 == pages;
        file.extend_from_slice(b"OggS\x00");
        file.push(if index == 0 { flags } else { 1 });
        file.extend_from_slice(&if ends { granule } else { u64::MAX }.to_le_bytes());
        file.extend_from_slice(&1u32.to_le_bytes());
        file.extend_from_slice(&sequence.to_le_bytes());
        file.extend_from_slice(&[0; 4]);
        file.push(segments.len() as u8);
        file.extend_from_slice(segments);
        file.extend_from_slice(part);
        let crc = checksum(&file[start..]);
        file[start + 22..start + 26].copy_from_slice(&crc.to_le_bytes());
        *sequence += 1;
    }
}

/// The Ogg page checksum: CRC-32 with the polynomial `0x04c11db7`, unreflected (RFC 3533).
#[cfg(any(test, feature = "test-support"))]
fn checksum(page: &[u8]) -> u32 {
    page.iter().fold(0u32, |crc, &byte| {
        (0..8).fold(crc ^ (u32::from(byte) << 24), |crc, _| {
            if crc & 0x8000_0000 == 0 {
                crc << 1
            } else {
                (crc << 1) ^ 0x04c1_1db7
            }
        })
    })
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn chained_or_incomplete_streams_cannot_hide_duration() {
        let mut chained = opus_fixture(1, &[]);
        chained.extend(opus_fixture(601, &[]));
        assert_eq!(opus_seconds(&chained), None);
        let mut partial = opus_fixture(601, &[]);
        partial.truncate(partial.len() - 31);
        assert_eq!(opus_seconds(&partial), None);
        let mut unknown = opus_fixture(601, &[]);
        let offset = unknown.len() - 31;
        unknown[offset + 6..offset + 14].fill(255);
        assert_eq!(opus_seconds(&unknown), None);
        assert_eq!(opus_seconds(&opus_fixture(600, &[])), Some(600));
        assert_eq!(opus_seconds(&opus_fixture(601, &[])), Some(601));
    }

    #[test]
    fn a_truncated_final_page_cannot_turn_long_audio_into_zero_seconds() {
        let mut file = opus_fixture(601, &[]);
        file.pop();
        assert_eq!(opus_seconds(&file), None);
    }

    proptest! {
        #[test]
        fn a_fixture_reads_back(seconds in 0u32..1_000, text in "\\PC{0,3000}") {
            let file = opus_fixture(seconds, &[("OTHER", "x"), ("VEYTOR_FAKE_TRANSCRIPT", &text)]);
            prop_assert_eq!(opus_seconds(&file), Some(seconds));
            prop_assert_eq!(opus_comment(&file, "veytor_fake_transcript"), Some(text));
            prop_assert_eq!(opus_comment(&file, "ABSENT"), None);
        }

        #[test]
        fn any_bytes_are_read_without_a_panic(
            bytes in prop::collection::vec(any::<u8>(), 0..600),
            cut in 0usize..200,
        ) {
            let _ = (opus_seconds(&bytes), opus_comment(&bytes, "A"));
            let mut file = opus_fixture(3, &[("A", "b")]);
            file.truncate(cut);
            let at = cut / 2;
            if let Some(byte) = file.get_mut(at) {
                *byte = byte.wrapping_add(*bytes.first().unwrap_or(&1));
            }
            let _ = (opus_seconds(&file), opus_comment(&file, "A"));
        }
    }
}
