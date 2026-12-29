//! Finds the places of a shell. It reads tags the way the build writes them: quoted attribute
//! values, and `script`, `style` and comment content that is not markup.

use std::ops::Range;

use super::{Place, ShellError};

pub(super) struct Parsed {
    pub places: Vec<(Range<usize>, Place)>,
    pub inline_scripts: Vec<Range<usize>>,
}

struct Tag {
    name: String,
    /// Names in lower case, and where each value is.
    attributes: Vec<(String, Range<usize>)>,
    /// The position after `>`.
    end: usize,
}

impl Tag {
    fn attribute(&self, name: &str) -> Option<Range<usize>> {
        self.attributes
            .iter()
            .find(|(found, _)| found == name)
            .map(|(_, value)| value.clone())
    }
}

/// The tag that starts at `start`, which is `<`. `None` when the text ends inside it.
fn tag(html: &str, start: usize) -> Option<Tag> {
    let bytes = html.as_bytes();
    let space = |i: usize| bytes.get(i).is_some_and(u8::is_ascii_whitespace);
    let word = |mut i: usize| {
        while bytes
            .get(i)
            .is_some_and(|b| !b.is_ascii_whitespace() && !matches!(b, b'=' | b'>'))
        {
            i += 1;
        }
        i
    };
    let mut i = start + 1;
    // The `/` of an end tag belongs to the name.
    i = word(i);
    let name = html[start + 1..i]
        .trim_end_matches('/')
        .to_ascii_lowercase();
    let mut attributes = Vec::new();
    loop {
        while space(i) {
            i += 1;
        }
        match *bytes.get(i)? {
            b'>' => {
                return Some(Tag {
                    name,
                    attributes,
                    end: i + 1,
                });
            }
            b'=' => i += 1,
            _ => {
                let from = i;
                i = word(i);
                let attribute = html[from..i].to_ascii_lowercase();
                if bytes.get(i) != Some(&b'=') {
                    attributes.push((attribute, i..i));
                    continue;
                }
                i += 1;
                let value = match *bytes.get(i)? {
                    quote @ (b'"' | b'\'') => {
                        let from = i + 1;
                        let to = from + html[from..].find(char::from(quote))?;
                        i = to + 1;
                        from..to
                    }
                    _ => {
                        let from = i;
                        i = word(i);
                        from..i
                    }
                };
                attributes.push((attribute, value));
            }
        }
    }
}

/// Where the end tag of the raw text element `name` starts.
fn end_of_raw_text(html: &str, from: usize, name: &str) -> Option<usize> {
    let close = format!("</{name}");
    html.as_bytes()[from..]
        .windows(close.len())
        .position(|window| window.eq_ignore_ascii_case(close.as_bytes()))
        .map(|position| from + position)
}

pub(super) fn parse(html: &str) -> Result<Parsed, ShellError> {
    let mut found: [Option<Range<usize>>; 11] = Default::default();
    let mut inline_scripts = Vec::new();
    let mut image_sizes = Vec::new();
    let mut in_head = false;
    let mut at = 0;
    while let Some(offset) = html[at..].find('<') {
        let start = at + offset;
        if html[start..].starts_with("<!--") {
            at = match html[start + 4..].find("-->") {
                Some(end) => start + 4 + end + 3,
                None => break,
            };
            continue;
        }
        let Some(tag) = tag(html, start) else { break };
        at = tag.end;
        let mut keep = |place: Place, range: Option<Range<usize>>| {
            let slot = &mut found[place as usize];
            if slot.is_none() {
                *slot = range;
            }
        };
        match tag.name.as_str() {
            "html" => keep(Place::Language, tag.attribute("lang")),
            "head" => in_head = true,
            "/head" => {
                in_head = false;
                keep(Place::HeadEnd, Some(start..start));
            }
            "body" => keep(Place::BodyStart, Some(tag.end..tag.end)),
            "meta" if in_head => {
                let value = |name: &str| tag.attribute(name).map(|range| &html[range]);
                let place = match (value("name"), value("property")) {
                    (Some("description"), _) => Some(Place::Description),
                    (_, Some("og:title")) => Some(Place::OgTitle),
                    (_, Some("og:description")) => Some(Place::OgDescription),
                    (_, Some("og:image")) => Some(Place::OgImage),
                    (Some("twitter:image"), _) => Some(Place::TwitterImage),
                    (_, Some("og:image:width" | "og:image:height")) => {
                        image_sizes.push((start..tag.end, Place::OgImageSize));
                        None
                    }
                    _ => None,
                };
                if let Some(place) = place {
                    keep(place, tag.attribute("content"));
                }
            }
            raw @ ("script" | "style" | "title") => {
                let Some(end) = end_of_raw_text(html, tag.end, raw) else {
                    break;
                };
                at = end;
                if raw == "title" && in_head {
                    keep(Place::Title, Some(tag.end..end));
                }
                if raw == "script" && tag.attribute("src").is_none() {
                    inline_scripts.push(tag.end..end);
                }
            }
            _ => {}
        }
    }
    let names = [
        (Place::Language, "html element with a lang attribute"),
        (Place::Title, "title element"),
        (Place::Description, "description meta element"),
        (Place::OgTitle, "og:title meta element"),
        (Place::OgDescription, "og:description meta element"),
        (Place::OgImage, "og:image meta element"),
        (Place::HeadEnd, "end of head"),
        (Place::BodyStart, "body element"),
    ];
    let mut places = Vec::with_capacity(names.len());
    for (place, name) in names {
        let range = found[place as usize]
            .take()
            .ok_or(ShellError::Missing(name))?;
        places.push((range, place));
    }
    // A shell may lack these.
    if let Some(range) = found[Place::TwitterImage as usize].take() {
        places.push((range, Place::TwitterImage));
    }
    places.append(&mut image_sizes);
    places.sort_by_key(|(range, _)| range.start);
    Ok(Parsed {
        places,
        inline_scripts,
    })
}
