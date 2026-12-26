//! Reads a mailed-in message (resume matching spec §7.4, ADR 0016 A7). Pure: no I/O and no log.
//!
//! The sender, the `Message-ID` and the relay's report are read from the header block of the
//! outer message, in its order. `mail-parser` reads one header block at a time and the MIME
//! structure is walked here, under budgets that every part counts against, also one the importer
//! ignores: the crate's whole-message parse limits neither parts nor nesting.

use std::borrow::Cow;

use mail_parser::decoders::base64::base64_decode;
use mail_parser::decoders::quoted_printable::quoted_printable_decode;
use mail_parser::{Address, HeaderName, HeaderValue, Message, MessageParser, MimeHeaders};
use sha2::{Digest, Sha256};

use crate::candidates::identity::normalize_email;
use crate::candidates::valid_full_name;
use crate::fast_apply::apply::content_kind;
use crate::fast_apply::form::MAX_RESUME_BYTES;
use crate::storage::ContentKind;

pub const MAX_PARTS: usize = 50;
pub const MAX_DEPTH: usize = 10;
pub const MAX_HEADER_BYTES: usize = 64 * 1024;
pub const MAX_ATTACHMENTS: usize = 5;

/// Why a message is not imported. It names nothing of the message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MessageError {
    #[error("the message needs exactly one From address")]
    From,
    #[error("the message needs exactly one Message-ID")]
    MessageId,
    #[error("the message has too many parts, levels or header bytes")]
    Structure,
    #[error("the message has too many resume attachments")]
    TooManyAttachments,
    #[error("an attachment is too large")]
    AttachmentTooLarge,
    #[error("the message has no accepted attachment")]
    NoAttachment,
}

/// The relay's report does not prove the sender's domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the sender is not verified")]
pub struct Unverified;

/// An aligned `dmarc=pass`, as the receipt stores it.
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct VerifiedSender {
    pub authserv_id: String,
    pub dmarc: Dmarc,
    pub header_from_domain: String,
}

/// Only a pass is ever stored.
#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Dmarc {
    Pass,
}

/// One attachment of an accepted kind.
pub struct Attachment {
    pub bytes: Vec<u8>,
    pub kind: ContentKind,
    pub file_name: Option<String>,
}

/// What the import takes from a message. All but the digest is candidate PII.
pub struct Inbound {
    pub message_digest: [u8; 32],
    pub email: String,
    pub display_name: String,
    pub attachments: Vec<Attachment>,
}

/// The header block of `entity`, with its empty line, and the body after it. `None` when the
/// block is longer than the budget.
fn split_entity(entity: &[u8]) -> Option<(&[u8], &[u8])> {
    let mut end = 0;
    for line in entity.split_inclusive(|byte| *byte == b'\n') {
        end += line.len();
        if end > MAX_HEADER_BYTES {
            return None;
        }
        if matches!(line, b"\n" | b"\r\n") {
            break;
        }
    }
    Some(entity.split_at(end))
}

/// The header fields of the outer message, unfolded, in order. `None` when the block has a bare
/// carriage return or does not start with a field, so that no two readers can disagree on it.
fn header_fields(raw: &[u8]) -> Option<Vec<(String, String)>> {
    let mut fields: Vec<(String, String)> = Vec::new();
    for line in raw.split(|byte| *byte == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.is_empty() {
            break;
        }
        if line.contains(&b'\r') {
            return None;
        }
        let line = String::from_utf8_lossy(line);
        if line.starts_with([' ', '\t']) {
            fields.last_mut()?.1.push_str(&line);
        } else {
            let (name, value) = line.split_once(':')?;
            fields.push((name.trim_end().to_ascii_lowercase(), value.to_owned()));
        }
    }
    Some(fields)
}

fn only<'a>(fields: &'a [(String, String)], name: &str) -> Option<&'a str> {
    let mut found = fields.iter().filter(|(field, _)| field == name);
    let value = found.next()?;
    found.next().is_none().then_some(value.1.as_str())
}

/// The single mailbox of the single `From` field: its normalized address and display name.
fn sender(fields: &[(String, String)]) -> Option<(String, Option<String>)> {
    let value = only(fields, "from")?;
    let field = format!("From:{value}\r\n\r\n");
    let parsed = MessageParser::new().parse_headers(field.as_bytes())?;
    let header = parsed.root_part().headers.first()?;
    if header.name != HeaderName::From {
        return None;
    }
    let HeaderValue::Address(Address::List(mailboxes)) = &header.value else {
        return None;
    };
    let [mailbox] = mailboxes.as_slice() else {
        return None;
    };
    let email = normalize_email(mailbox.address.as_deref()?)?;
    Some((email, mailbox.name.as_deref().map(str::to_owned)))
}

/// The first delimiter line of `boundary` in `body` (RFC 2046 §5.1.1): where it starts, where
/// it ends, and whether it closes the multipart.
fn delimiter(body: &[u8], boundary: &str) -> Option<(usize, usize, bool)> {
    let mut at = 0;
    for line in body.split_inclusive(|byte| *byte == b'\n') {
        let end = at + line.len();
        if let Some(rest) = line
            .strip_prefix(b"--")
            .and_then(|rest| rest.strip_prefix(boundary.as_bytes()))
        {
            // A longer boundary of an inner part may start with this one and `--`.
            let (close, padding) = match rest.strip_prefix(b"--") {
                Some(padding) => (true, padding),
                None => (false, rest),
            };
            if padding.iter().all(u8::is_ascii_whitespace) {
                return Some((at, end, close));
            }
        }
        at = end;
    }
    None
}

/// The parts of a multipart body, one at a time, so that the part budget stops the scan.
/// Without a closing delimiter the last part runs to the end.
fn parts<'a>(body: &'a [u8], boundary: &'a str) -> impl Iterator<Item = &'a [u8]> {
    let mut rest = delimiter(body, boundary)
        .filter(|(_, _, close)| !close)
        .map(|(_, end, _)| &body[end..]);
    std::iter::from_fn(move || {
        let current = rest.take()?;
        let Some((at, end, close)) = delimiter(current, boundary) else {
            return Some(current);
        };
        rest = (!close).then(|| &current[end..]);
        // The line break before a delimiter belongs to the delimiter.
        let part = &current[..at];
        let part = part.strip_suffix(b"\n").unwrap_or(part);
        Some(part.strip_suffix(b"\r").unwrap_or(part))
    })
}

/// The content of a body under its transfer encoding, `None` when it does not decode.
fn decoded<'a>(body: &'a [u8], encoding: Option<&str>) -> Option<Cow<'a, [u8]>> {
    let encoding = encoding.unwrap_or_default().trim();
    if encoding.eq_ignore_ascii_case("base64") {
        base64_decode(body).map(Cow::Owned)
    } else if encoding.eq_ignore_ascii_case("quoted-printable") {
        quoted_printable_decode(body).map(Cow::Owned)
    } else {
        Some(Cow::Borrowed(body))
    }
}

/// What an entity takes from the one that holds it.
#[derive(Clone, Copy, Default)]
struct Holder {
    /// `multipart/related`: an HTML body and what it shows.
    related: bool,
    /// `multipart/digest`: a part with no type is a message.
    digest: bool,
}

/// Visits an entity and what it holds, also the messages it carries. Every budget is checked
/// before the entity is read further, so no message is ever built whole (ADR 0016 A7).
#[derive(Default)]
struct Walk {
    seen: usize,
    found: Vec<Attachment>,
}

impl Walk {
    fn entity(&mut self, entity: &[u8], depth: usize, holder: Holder) -> Result<(), MessageError> {
        self.seen += 1;
        if self.seen > MAX_PARTS || depth > MAX_DEPTH {
            return Err(MessageError::Structure);
        }
        let (header, body) = split_entity(entity).ok_or(MessageError::Structure)?;
        let parsed = MessageParser::new().parse_headers(header);
        let headers = parsed.as_ref().map(Message::root_part);
        let content_type = headers.and_then(|part| part.content_type());
        let (kind, subtype) = match content_type {
            Some(found) => (found.ctype(), found.subtype().unwrap_or_default()),
            None if holder.digest => ("message", "rfc822"),
            None => ("text", "plain"),
        };
        let is = |name: &str| kind.eq_ignore_ascii_case(name);
        let is_subtype = |name: &str| subtype.eq_ignore_ascii_case(name);
        let encoding = headers.and_then(|part| part.content_transfer_encoding());

        if is("multipart") {
            if let Some(boundary) = content_type.and_then(|found| found.attribute("boundary")) {
                let holder = Holder {
                    related: is_subtype("related"),
                    digest: is_subtype("digest"),
                };
                for part in parts(body, boundary) {
                    self.entity(part, depth + 1, holder)?;
                }
            }
        } else if is("message") && (is_subtype("rfc822") || is_subtype("global")) {
            if let Some(nested) = decoded(body, encoding) {
                self.entity(&nested, depth + 1, Holder::default())?;
            }
        } else if !is("text") {
            // An image the HTML body shows, such as a signature's logo, is not an attachment.
            let shown = holder.related
                && is("image")
                && headers.is_some_and(|part| {
                    part.content_id().is_some()
                        && !part
                            .content_disposition()
                            .is_some_and(|d| d.ctype().eq_ignore_ascii_case("attachment"))
                });
            if !shown && let Some(bytes) = decoded(body, encoding) {
                let name = headers.and_then(|part| part.attachment_name());
                self.attachment(bytes.into_owned(), name)?;
            }
        }
        Ok(())
    }

    /// Keeps a file of an accepted kind.
    fn attachment(&mut self, bytes: Vec<u8>, name: Option<&str>) -> Result<(), MessageError> {
        let oversized = bytes.len() as u64 > MAX_RESUME_BYTES;
        // The size does not decide the kind: an oversized accepted file is refused.
        let kind = if oversized {
            ContentKind::detect(&bytes).filter(|kind| {
                matches!(
                    kind,
                    ContentKind::Pdf | ContentKind::Docx | ContentKind::Jpeg | ContentKind::Png
                )
            })
        } else {
            content_kind(&bytes).ok()
        };
        let Some(kind) = kind else {
            return Ok(());
        };
        if oversized {
            return Err(MessageError::AttachmentTooLarge);
        }
        if self.found.len() == MAX_ATTACHMENTS {
            return Err(MessageError::TooManyAttachments);
        }
        self.found.push(Attachment {
            bytes,
            kind,
            file_name: name.map(str::to_owned),
        });
        Ok(())
    }
}

/// The sender, the receipt digest and the attachments of `raw`.
pub fn read(raw: &[u8]) -> Result<Inbound, MessageError> {
    let (header, _) = split_entity(raw).ok_or(MessageError::Structure)?;
    let fields = header_fields(header).ok_or(MessageError::From)?;
    let (email, name) = sender(&fields).ok_or(MessageError::From)?;
    let id = only(&fields, "message-id")
        .map(|id| id.trim_matches(|c: char| c.is_whitespace() || c == '<' || c == '>'))
        .filter(|id| !id.is_empty())
        .ok_or(MessageError::MessageId)?;
    let mut walk = Walk::default();
    walk.entity(raw, 0, Holder::default())?;
    let attachments = walk.found;
    if attachments.is_empty() {
        return Err(MessageError::NoAttachment);
    }
    let display_name = name
        .and_then(|name| valid_full_name(&name).ok())
        .or_else(|| {
            let local = email.split('@').next().unwrap_or_default();
            valid_full_name(local).ok()
        })
        .ok_or(MessageError::From)?;
    Ok(Inbound {
        message_digest: Sha256::digest(id.as_bytes()).into(),
        email,
        display_name,
        attachments,
    })
}

#[derive(PartialEq, Eq)]
enum Token {
    Word(String),
    Equals,
    Semicolon,
}

/// The tokens of a structured field (RFC 8601), without comments. `None` for an unclosed
/// comment or quoted string.
fn tokens(value: &str) -> Option<Vec<Token>> {
    let mut tokens = Vec::new();
    let mut word = String::new();
    let mut chars = value.chars();
    let flush = |word: &mut String, tokens: &mut Vec<Token>| {
        if !word.is_empty() {
            tokens.push(Token::Word(std::mem::take(word)));
        }
    };
    while let Some(c) = chars.next() {
        match c {
            '(' => {
                flush(&mut word, &mut tokens);
                let mut open = 1_u32;
                while open > 0 {
                    match chars.next()? {
                        '\\' => {
                            chars.next()?;
                        }
                        '(' => open += 1,
                        ')' => open -= 1,
                        _ => {}
                    }
                }
            }
            '"' => {
                flush(&mut word, &mut tokens);
                let mut quoted = String::new();
                loop {
                    match chars.next()? {
                        '\\' => quoted.push(chars.next()?),
                        '"' => break,
                        other => quoted.push(other),
                    }
                }
                tokens.push(Token::Word(quoted));
            }
            '=' => {
                flush(&mut word, &mut tokens);
                tokens.push(Token::Equals);
            }
            ';' => {
                flush(&mut word, &mut tokens);
                tokens.push(Token::Semicolon);
            }
            ' ' | '\t' => flush(&mut word, &mut tokens),
            other => word.push(other),
        }
    }
    flush(&mut word, &mut tokens);
    Some(tokens)
}

fn authserv_id(tokens: &[Token]) -> Option<&str> {
    match tokens.first()? {
        Token::Word(word) => Some(word),
        _ => None,
    }
}

/// Whether the results hold one DMARC result, a pass whose `header.from` is `domain`.
fn aligned_pass(tokens: &[Token], domain: &str) -> bool {
    let mut passes = tokens
        .split(|token| *token == Token::Semicolon)
        .skip(1)
        .filter(|result| {
            matches!(result.first(), Some(Token::Word(method))
                if method.split('/').next().is_some_and(|m| m.eq_ignore_ascii_case("dmarc")))
        });
    let (Some(result), None) = (passes.next(), passes.next()) else {
        return false;
    };
    let pairs: Vec<(&str, &str)> = result
        .windows(3)
        .filter_map(|window| match window {
            [Token::Word(key), Token::Equals, Token::Word(value)] => {
                Some((key.as_str(), value.as_str()))
            }
            _ => None,
        })
        .collect();
    let passed = pairs
        .first()
        .is_some_and(|(_, value)| value.eq_ignore_ascii_case("pass"));
    let mut from = pairs
        .iter()
        .filter(|(key, _)| key.eq_ignore_ascii_case("header.from"));
    let (Some((_, from)), None) = (from.next(), from.next()) else {
        return false;
    };
    passed && from.eq_ignore_ascii_case(domain)
}

/// The relay's report on `raw`: the first header field is an `Authentication-Results` of
/// `expected`, no other field of that server follows, and it reports an aligned DMARC pass.
pub fn verify_sender(raw: &[u8], expected: &str) -> Result<VerifiedSender, Unverified> {
    const FIELD: &str = "authentication-results";
    let (header, _) = split_entity(raw).ok_or(Unverified)?;
    let fields = header_fields(header).ok_or(Unverified)?;
    let (email, _) = sender(&fields).ok_or(Unverified)?;
    let domain = email.rsplit('@').next().ok_or(Unverified)?;
    let Some(((name, value), below)) = fields.split_first() else {
        return Err(Unverified);
    };
    if name != FIELD {
        return Err(Unverified);
    }
    let report = tokens(value).ok_or(Unverified)?;
    let ours = |id: &str| id.eq_ignore_ascii_case(expected);
    if !authserv_id(&report).is_some_and(ours) || !aligned_pass(&report, domain) {
        return Err(Unverified);
    }
    let repeated = below
        .iter()
        .filter(|(name, _)| name == FIELD)
        .any(|(_, value)| {
            // A field that cannot be read may be anyone's, so it refuses the message too.
            tokens(value).is_none_or(|other| authserv_id(&other).is_some_and(ours))
        });
    if repeated {
        return Err(Unverified);
    }
    Ok(VerifiedSender {
        authserv_id: expected.to_owned(),
        dmarc: Dmarc::Pass,
        header_from_domain: domain.to_owned(),
    })
}
