//! EBML inspection for recordings. Only the header, Segment, Tracks and
//! TrackEntry are descended into. Sizes select slices of the supplied prefix.

const HEADER: u64 = 0x1a45dfa3;
const SEGMENT: u64 = 0x18538067;
const TRACKS: u64 = 0x1654ae6b;
const ENTRY: u64 = 0xae;
const TRACK_TYPE: u64 = 0x83;
const DOC_TYPE: u64 = 0x4282;
const VOID: u64 = 0xec;
const CRC: u64 = 0xbf;
const MAX_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("unreadable WebM tracks")]
pub struct UnreadableWebm;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct WebmTracks {
    pub audio: bool,
    pub video: bool,
    pub other: bool,
}

impl WebmTracks {
    pub fn audio_only(self) -> bool {
        self.audio && !self.video && !self.other
    }
}

type Result<T> = std::result::Result<T, UnreadableWebm>;

fn vint(input: &mut &[u8], id: bool) -> Result<Option<u64>> {
    let first = *input.first().ok_or(UnreadableWebm)?;
    let width = first.leading_zeros() as usize + 1;
    if width > if id { 4 } else { 8 } {
        return Err(UnreadableWebm);
    }
    let (encoded, rest) = input.split_at_checked(width).ok_or(UnreadableWebm)?;
    *input = rest;
    let mut value = u64::from(first & (0xff_u8.checked_shr(width as u32).unwrap_or(0)));
    for byte in &encoded[1..] {
        value = (value << 8) | u64::from(*byte);
    }
    let marker = 1_u64 << (7 * width);
    if id {
        if value == 0 || value == marker - 1 {
            return Err(UnreadableWebm);
        }
        return Ok(Some(marker | value));
    }
    Ok((value != marker - 1).then_some(value))
}

struct Reader {
    remaining: u8,
}

impl Reader {
    fn element<'a>(&mut self, input: &mut &'a [u8]) -> Result<(u64, &'a [u8])> {
        self.read(input, false)
    }

    fn read<'a>(&mut self, input: &mut &'a [u8], allow_segment: bool) -> Result<(u64, &'a [u8])> {
        self.remaining = self.remaining.checked_sub(1).ok_or(UnreadableWebm)?;
        let id = vint(input, true)?.ok_or(UnreadableWebm)?;
        let size = vint(input, false)?;
        let length = if id == SEGMENT && allow_segment {
            size.unwrap_or(u64::MAX).min(input.len() as u64)
        } else {
            size.ok_or(UnreadableWebm)?
        };
        let (body, rest) = input
            .split_at_checked(usize::try_from(length).map_err(|_| UnreadableWebm)?)
            .ok_or(UnreadableWebm)?;
        *input = rest;
        Ok((id, body))
    }

    fn header(&mut self, input: &mut &[u8]) -> Result<()> {
        let (id, mut body) = self.element(input)?;
        if id != HEADER {
            return Err(UnreadableWebm);
        }
        let mut found = false;
        while !body.is_empty() {
            let (id, value) = self.element(&mut body)?;
            if matches!(id, HEADER | SEGMENT | TRACKS | ENTRY | TRACK_TYPE) {
                return Err(UnreadableWebm);
            }
            if id == DOC_TYPE {
                if found || value != b"webm" {
                    return Err(UnreadableWebm);
                }
                found = true;
            }
        }
        found.then_some(()).ok_or(UnreadableWebm)
    }

    fn track_type(&mut self, mut entry: &[u8]) -> Result<u64> {
        let mut kind = None;
        while !entry.is_empty() {
            let (id, body) = self.element(&mut entry)?;
            if matches!(id, HEADER | SEGMENT | TRACKS | ENTRY | DOC_TYPE) {
                return Err(UnreadableWebm);
            }
            if id == TRACK_TYPE {
                if kind.is_some() || body.is_empty() || body.len() > 8 {
                    return Err(UnreadableWebm);
                }
                kind = Some(body.iter().fold(0_u64, |n, b| (n << 8) | u64::from(*b)));
            }
        }
        kind.filter(|&n| n != 0).ok_or(UnreadableWebm)
    }

    fn tracks(&mut self, mut body: &[u8]) -> Result<WebmTracks> {
        let mut tracks = WebmTracks::default();
        while !body.is_empty() {
            let (id, entry) = self.element(&mut body)?;
            match id {
                VOID | CRC => continue,
                ENTRY => match self.track_type(entry)? {
                    1 => tracks.video = true,
                    2 => tracks.audio = true,
                    _ => tracks.other = true,
                },
                _ => return Err(UnreadableWebm),
            }
        }
        if tracks == WebmTracks::default() {
            return Err(UnreadableWebm);
        }
        Ok(tracks)
    }
}

pub(super) fn has_header(bytes: &[u8]) -> bool {
    let mut input = &bytes[..bytes.len().min(4096)];
    Reader { remaining: 64 }.header(&mut input).is_ok()
}

/// Inspect the first Tracks element within the first MiB. A streaming Segment
/// can have an unknown size. Every element needed to identify tracks must fit.
pub fn webm_tracks(bytes: &[u8]) -> Result<WebmTracks> {
    let mut input = &bytes[..bytes.len().min(MAX_BYTES)];
    let mut reader = Reader { remaining: 64 };
    reader.header(&mut input)?;
    let mut segment = loop {
        match reader.read(&mut input, true)? {
            (SEGMENT, body) => break body,
            (VOID | CRC, _) => continue,
            _ => return Err(UnreadableWebm),
        }
    };
    loop {
        let (id, body) = reader.element(&mut segment)?;
        if id == TRACKS {
            return reader.tracks(body);
        }
        if matches!(id, HEADER | SEGMENT | ENTRY | TRACK_TYPE | DOC_TYPE) {
            return Err(UnreadableWebm);
        }
    }
}
