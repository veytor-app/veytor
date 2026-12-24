//! Reads a mailed-in message (resume matching spec §7.4, ADR 0016 A7). Pure: no I/O and no log.
//!
//! The sender, the `Message-ID` and the relay's report are read from the header block of the
//! outer message, in its order. MIME structure and attachments come from `mail-parser`, under
//! budgets that every part counts against, also one the importer ignores.

use mail_parser::{
    Address, HeaderName, HeaderValue, Message, MessageParser, MimeHeaders, PartType,
};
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

/// Visits every entity, the message's own parts and those of the messages it carries.
fn walk(
    message: &Message<'_>,
    part: u32,
    depth: usize,
    seen: &mut usize,
    found: &mut Vec<Attachment>,
) -> Result<(), MessageError> {
    let part = message
        .parts
        .get(part as usize)
        .ok_or(MessageError::Structure)?;
    *seen += 1;
    let header_bytes = part.offset_body.saturating_sub(part.offset_header) as usize;
    if *seen > MAX_PARTS || depth > MAX_DEPTH || header_bytes > MAX_HEADER_BYTES {
        return Err(MessageError::Structure);
    }
    match &part.body {
        PartType::Multipart(children) => {
            for child in children {
                walk(message, *child, depth + 1, seen, found)?;
            }
        }
        PartType::Message(nested) => walk(nested, 0, depth + 1, seen, found)?,
        PartType::Binary(bytes) | PartType::InlineBinary(bytes) if !part.is_encoding_problem => {
            let oversized = bytes.len() as u64 > MAX_RESUME_BYTES;
            // The size does not decide the kind: an oversized accepted file is refused.
            let kind = if oversized {
                ContentKind::detect(bytes).filter(|kind| {
                    matches!(
                        kind,
                        ContentKind::Pdf | ContentKind::Docx | ContentKind::Jpeg | ContentKind::Png
                    )
                })
            } else {
                content_kind(bytes).ok()
            };
            if let Some(kind) = kind {
                if oversized {
                    return Err(MessageError::AttachmentTooLarge);
                }
                if found.len() == MAX_ATTACHMENTS {
                    return Err(MessageError::TooManyAttachments);
                }
                found.push(Attachment {
                    bytes: bytes.to_vec(),
                    kind,
                    file_name: part.attachment_name().map(str::to_owned),
                });
            }
        }
        _ => {}
    }
    Ok(())
}

/// The sender, the receipt digest and the attachments of `raw`.
pub fn read(raw: &[u8]) -> Result<Inbound, MessageError> {
    let fields = header_fields(raw).ok_or(MessageError::From)?;
    let (email, name) = sender(&fields).ok_or(MessageError::From)?;
    let id = only(&fields, "message-id")
        .map(|id| id.trim_matches(|c: char| c.is_whitespace() || c == '<' || c == '>'))
        .filter(|id| !id.is_empty())
        .ok_or(MessageError::MessageId)?;
    let message = MessageParser::new()
        .parse(raw)
        .ok_or(MessageError::Structure)?;
    let mut attachments = Vec::new();
    walk(&message, 0, 0, &mut 0, &mut attachments)?;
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
    let fields = header_fields(raw).ok_or(Unverified)?;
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
