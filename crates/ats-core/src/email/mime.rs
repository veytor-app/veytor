//! Composes the raw RFC 5322 / MIME message the SMTP sender hands to the transport.
//!
//! The encoders come from `email-encoding`: RFC 2047 encoded words and base64 bodies wrapped at
//! 76 characters. This module only lays out the headers and the
//! `multipart/alternative` structure and folds header lines:
//!
//! - every header value was validated when it was constructed (no CR, LF, or other control
//!   character), so nothing here can start a new header;
//! - a subject or display name that is not plain ASCII becomes RFC 2047 encoded words; an ASCII
//!   display name with specials is quoted;
//! - header lines are folded with CRLF + space at 78 characters. The only exception is a single
//!   token that has no place to fold (an address, the `Message-ID`, or the idempotency key longer
//!   than a line), which RFC 5322 allows up to 998 characters;
//! - the output is ASCII only;
//! - both body parts are `Content-Transfer-Encoding: base64`, and the boundary contains `-`,
//!   which is outside the base64 alphabet, so it can never match a body line.

use std::fmt::Write as _;

use email_encoding::headers::rfc2047;
use email_encoding::headers::writer::EmailWriter;
use jiff::Timestamp;
use lettre::Address;
use lettre::address::Envelope;

use crate::email::{
    EmailError, IDEMPOTENCY_HEADER, Mailbox, OLD_IDEMPOTENCY_HEADER, OutboundEmail,
};

/// The longest header line, CRLF excluded (RFC 5322 §2.1.1).
pub(crate) const MAX_HEADER_LINE: usize = 78;
/// The longest header name followed by a word that must fit on its line (`Reply-To: `).
const LONGEST_NAME_PREFIX: usize = "Reply-To: ".len();
/// The most input bytes in one encoded word: `=?utf-8?b?` + 56 base64 characters + `?=` is 68
/// characters, under the RFC 2047 limit of 75 and short enough to follow `Reply-To: ` on a line.
const ENCODED_WORD_INPUT_BYTES: usize = 42;
/// The longest display name written as a quoted string; longer ones become encoded words, so
/// the quoted string (every character escaped, plus the quotes) fits after `Reply-To: `.
const MAX_QUOTED_NAME_CHARS: usize = (MAX_HEADER_LINE - LONGEST_NAME_PREFIX - 2) / 2;
/// The longest word of a plain subject; a subject with a longer word is encoded instead.
const MAX_PLAIN_WORD_CHARS: usize = 60;

/// A message ready for `send_raw`: the SMTP envelope and the bytes, both from the same
/// validated addresses.
pub(crate) struct RawMessage {
    pub envelope: Envelope,
    pub bytes: Vec<u8>,
}

/// A new random multipart boundary. It contains `-`, so it is not a base64 line.
pub(crate) fn new_boundary() -> String {
    format!("veytor-{}", uuid::Uuid::new_v4().simple())
}

/// Composes the message. `message_id` is without angle brackets; `date` becomes the `Date`
/// header; `boundary` is used only when the message has an HTML part.
pub(crate) fn compose(
    from: &Mailbox,
    email: &OutboundEmail,
    message_id: &str,
    date: Timestamp,
    boundary: &str,
) -> Result<RawMessage, EmailError> {
    let from = email.sender_mailbox(from);
    let from_address = address(&from)?;
    let to_addresses = email
        .to()
        .iter()
        .map(address)
        .collect::<Result<Vec<_>, _>>()?;
    let envelope = Envelope::new(Some(from_address.clone()), to_addresses.clone())
        .map_err(|_| EmailError::InvalidAddress)?;

    let date = jiff::fmt::rfc2822::to_string(&date.to_zoned(jiff::tz::TimeZone::UTC))
        .map_err(|_| EmailError::InvalidHeader)?;

    let mut out = String::new();
    header(&mut out, "Date", &[date]);
    header(&mut out, "Message-ID", &[format!("<{message_id}>")]);
    header(&mut out, "MIME-Version", &["1.0".to_owned()]);
    header(&mut out, "From", &mailbox_list(&[(&from, from_address)]));
    let to = email.to().iter().zip(to_addresses).collect::<Vec<_>>();
    header(&mut out, "To", &mailbox_list(&to));
    if let Some(reply_to) = email.reply_to() {
        header(
            &mut out,
            "Reply-To",
            &mailbox_list(&[(reply_to, address(reply_to)?)]),
        );
    }
    header(&mut out, "Subject", &subject_words(email.subject()));
    for (name, value) in email.unsubscribe_headers() {
        header(&mut out, name, &[value]);
    }
    for name in [IDEMPOTENCY_HEADER, OLD_IDEMPOTENCY_HEADER] {
        header(
            &mut out,
            name,
            &[email.idempotency_key().as_str().to_owned()],
        );
    }

    match email.html_body() {
        None => {
            write_part_headers(&mut out, "text/plain");
            out.push_str("\r\n");
            push_base64(&mut out, email.text_body());
        }
        Some(html) => {
            out.push_str("Content-Type: multipart/alternative;\r\n");
            let _ = write!(out, " boundary=\"{boundary}\"\r\n");
            out.push_str("\r\n");
            for (mime, body) in [("text/plain", email.text_body()), ("text/html", html)] {
                let _ = write!(out, "--{boundary}\r\n");
                write_part_headers(&mut out, mime);
                out.push_str("\r\n");
                push_base64(&mut out, body);
            }
            let _ = write!(out, "--{boundary}--\r\n");
        }
    }

    debug_assert!(out.is_ascii());
    Ok(RawMessage {
        envelope,
        bytes: out.into_bytes(),
    })
}

/// The address, through the SMTP library's own parser (the one the envelope uses).
fn address(mailbox: &Mailbox) -> Result<Address, EmailError> {
    mailbox
        .address()
        .parse()
        .map_err(|_| EmailError::InvalidAddress)
}

fn write_part_headers(out: &mut String, mime: &str) {
    let _ = write!(out, "Content-Type: {mime}; charset=utf-8\r\n");
    out.push_str("Content-Transfer-Encoding: base64\r\n");
}

/// The body in base64, lines of 76 characters, then CRLF.
fn push_base64(out: &mut String, body: &str) {
    // Writing to a `String` never fails.
    let _ = email_encoding::body::base64::encode(body.as_bytes(), out);
    out.push_str("\r\n");
}

/// Writes `Name: word word …`, folding with CRLF + space before a word that would take the
/// line past [`MAX_HEADER_LINE`]. A word is never split (a quoted string is one word) and never
/// contains a line break.
fn header(out: &mut String, name: &str, words: &[String]) {
    out.push_str(name);
    out.push(':');
    let mut line = name.len() + 1;
    for (i, word) in words.iter().enumerate() {
        if i > 0 && line + 1 + word.len() > MAX_HEADER_LINE {
            out.push_str("\r\n");
            line = 0;
        }
        out.push(' ');
        out.push_str(word);
        line += 1 + word.len();
    }
    out.push_str("\r\n");
}

/// `Name <address>, …` as foldable words; the comma sticks to the word before it.
fn mailbox_list(mailboxes: &[(&Mailbox, Address)]) -> Vec<String> {
    let mut words = Vec::new();
    for (i, (mailbox, address)) in mailboxes.iter().enumerate() {
        if i > 0
            && let Some(last) = words.last_mut()
        {
            let last: &mut String = last;
            last.push(',');
        }
        if let Some(name) = mailbox.display_name() {
            words.extend(display_name_words(name));
        }
        words.push(format!("<{address}>"));
    }
    words
}

/// A display name: as is when it is only letters, digits, `-`, and `_`; quoted (with `"`
/// and `\` escaped) when it is short printable ASCII with spaces or specials; otherwise RFC 2047
/// encoded words.
fn display_name_words(name: &str) -> Vec<String> {
    if name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        && name.len() <= MAX_QUOTED_NAME_CHARS
    {
        return vec![name.to_owned()];
    }
    let quotable = name.len() <= MAX_QUOTED_NAME_CHARS
        && name.bytes().all(|b| b == b' ' || b.is_ascii_graphic())
        && !name.contains("=?");
    if !quotable {
        return encoded_words(name);
    }
    let mut quoted = String::with_capacity(name.len() + 2);
    quoted.push('"');
    for c in name.chars() {
        if matches!(c, '"' | '\\') {
            quoted.push('\\');
        }
        quoted.push(c);
    }
    quoted.push('"');
    vec![quoted]
}

/// The subject as plain words when that round-trips exactly (printable ASCII, single spaces,
/// no word that could look like an encoded word or overflow a line), otherwise encoded words.
fn subject_words(subject: &str) -> Vec<String> {
    let words = subject.split(' ').collect::<Vec<_>>();
    let plain = !subject.is_empty()
        && words.iter().all(|word| {
            !word.is_empty()
                && word.len() <= MAX_PLAIN_WORD_CHARS
                && word.bytes().all(|b| b.is_ascii_graphic())
                && !word.contains("=?")
        });
    if plain {
        words.into_iter().map(str::to_owned).collect()
    } else {
        encoded_words(subject)
    }
}

/// RFC 2047 encoded words (UTF-8, base64), one per chunk of at most
/// [`ENCODED_WORD_INPUT_BYTES`] bytes split on character boundaries. A reader drops the space
/// between two encoded words, so the decoded text is exactly `text`.
fn encoded_words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let mut end = rest.len().min(ENCODED_WORD_INPUT_BYTES);
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        let (chunk, tail) = rest.split_at(end);
        let mut word = String::new();
        {
            let mut writer = EmailWriter::new(&mut word, 0, 0, false);
            // Writing to a `String` never fails; one chunk fits in one encoded word.
            let _ = rfc2047::encode(chunk, &mut writer);
        }
        words.push(word);
        rest = tail;
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::email::{IdempotencyKey, MAX_DISPLAY_NAME_CHARS, MAX_SUBJECT_CHARS};
    use proptest::prelude::*;

    const BOUNDARY: &str = "veytor-0123456789abcdef0123456789abcdef";

    fn date() -> Timestamp {
        Timestamp::from_second(1_800_000_000).unwrap()
    }

    fn from() -> Mailbox {
        Mailbox::with_name("no-reply@veytor.test", "Veytor Notifications 📬").unwrap()
    }

    fn render(email: &OutboundEmail) -> String {
        let raw = compose(&from(), email, "abc@veytor.test", date(), BOUNDARY).unwrap();
        String::from_utf8(raw.bytes).unwrap()
    }

    /// Standard base64 with padding, written here so the tests do not trust the encoder they
    /// check. Panics on anything else.
    fn b64_decode(input: &str) -> Vec<u8> {
        const ALPHABET: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        assert_eq!(input.len() % 4, 0, "{input:?}");
        let mut out = Vec::with_capacity(input.len() / 4 * 3);
        for quad in input.as_bytes().chunks(4) {
            let mut bits = 0u32;
            let mut padding = 0;
            for &c in quad {
                bits <<= 6;
                if c == b'=' {
                    padding += 1;
                } else {
                    assert_eq!(padding, 0, "{input:?}");
                    let value = ALPHABET.iter().position(|&a| a == c).expect("base64");
                    bits |= u32::try_from(value).unwrap();
                }
            }
            let bytes = bits.to_be_bytes();
            out.extend_from_slice(&bytes[1..4 - padding]);
        }
        out
    }

    /// Decodes one header's value: unfolds, then decodes encoded words (dropping the space
    /// between two adjacent ones) and quoted strings.
    fn decode_header(value: &str) -> String {
        let unfolded = value.replace("\r\n ", " ");
        let mut out = String::new();
        let mut previous_encoded = false;
        for (i, word) in unfolded.split(' ').enumerate() {
            if let Some(b64) = word
                .strip_prefix("=?utf-8?b?")
                .and_then(|w| w.strip_suffix("?="))
            {
                if i > 0 && !previous_encoded {
                    out.push(' ');
                }
                let bytes = b64_decode(b64);
                out.push_str(std::str::from_utf8(&bytes).unwrap());
                previous_encoded = true;
            } else {
                if i > 0 {
                    out.push(' ');
                }
                out.push_str(word);
                previous_encoded = false;
            }
        }
        out
    }

    fn headers_and_body(raw: &str) -> (&str, &str) {
        raw.split_once("\r\n\r\n").unwrap()
    }

    /// Splits the header block into `(name, raw value)` pairs, keeping folds in the value.
    fn header_fields(headers: &str) -> Vec<(String, String)> {
        let mut fields: Vec<(String, String)> = Vec::new();
        for line in headers.split("\r\n") {
            if let Some(continuation) = line.strip_prefix(' ') {
                let last = fields.last_mut().unwrap();
                last.1.push_str("\r\n ");
                last.1.push_str(continuation);
            } else {
                let (name, value) = line.split_once(':').unwrap();
                fields.push((
                    name.to_owned(),
                    value.strip_prefix(' ').unwrap_or(value).to_owned(),
                ));
            }
        }
        fields
    }

    fn field<'a>(fields: &'a [(String, String)], name: &str) -> &'a str {
        let found = fields.iter().filter(|(n, _)| n == name).collect::<Vec<_>>();
        assert_eq!(found.len(), 1, "{name}: {fields:?}");
        &found[0].1
    }

    /// The base64 parts of a multipart body, decoded, in order.
    fn decoded_parts(body: &str, boundary: &str) -> Vec<String> {
        let delimiter = format!("--{boundary}");
        body.split(&delimiter)
            .skip(1)
            .filter(|part| !part.starts_with("--"))
            .map(|part| {
                let (_, encoded) = part.split_once("\r\n\r\n").unwrap();
                let joined = encoded.split("\r\n").collect::<String>();
                String::from_utf8(b64_decode(&joined)).unwrap()
            })
            .collect()
    }

    #[test]
    fn a_text_and_html_message_has_every_required_header_and_both_parts() {
        let email = OutboundEmail::new(
            vec![
                Mailbox::with_name("ana@example.com", "Ana Souza").unwrap(),
                Mailbox::with_name("joao@example.com.br", "João, \"Jo\" Silva").unwrap(),
            ],
            "Interview with Ana — Monday at 10:00 🎉",
            "Hello, Ana. Café?\r\nSubject: injected",
            IdempotencyKey::new("key-1").unwrap(),
        )
        .unwrap()
        .with_html_body("<p>Hello, café</p>")
        .with_reply_to(Mailbox::with_name("rita@example.com", "Rita, Recruiter").unwrap());
        let raw = render(&email);
        assert!(raw.is_ascii());
        let (headers, body) = headers_and_body(&raw);
        let fields = header_fields(headers);
        assert_eq!(
            field(&fields, "Date"),
            "Fri, 15 Jan 2027 08:00:00 +0000",
            "the date comes from the given instant"
        );
        assert_eq!(field(&fields, "Message-ID"), "<abc@veytor.test>");
        assert_eq!(field(&fields, "MIME-Version"), "1.0");
        assert_eq!(field(&fields, IDEMPOTENCY_HEADER), "key-1");
        assert_eq!(field(&fields, OLD_IDEMPOTENCY_HEADER), "key-1");
        assert_eq!(
            decode_header(field(&fields, "Subject")),
            "Interview with Ana — Monday at 10:00 🎉"
        );
        assert_eq!(
            decode_header(field(&fields, "From")),
            "Veytor Notifications 📬 <no-reply@veytor.test>"
        );
        assert_eq!(
            decode_header(field(&fields, "To")),
            "\"Ana Souza\" <ana@example.com>, João, \"Jo\" Silva <joao@example.com.br>"
        );
        assert_eq!(
            field(&fields, "Reply-To"),
            "\"Rita, Recruiter\" <rita@example.com>"
        );
        assert_eq!(
            field(&fields, "Content-Type"),
            format!("multipart/alternative;\r\n boundary=\"{BOUNDARY}\"")
        );
        assert!(!headers.contains("injected"), "{headers}");
        assert_eq!(
            decoded_parts(body, BOUNDARY),
            vec![
                "Hello, Ana. Café?\r\nSubject: injected".to_owned(),
                "<p>Hello, café</p>".to_owned()
            ]
        );
        let text = body
            .find("Content-Type: text/plain; charset=utf-8")
            .unwrap();
        let html = body.find("Content-Type: text/html; charset=utf-8").unwrap();
        assert!(text < html, "plain text comes first");
        assert_eq!(body.matches("Content-Transfer-Encoding: base64").count(), 2);
        assert!(body.ends_with(&format!("--{BOUNDARY}--\r\n")));
    }

    #[test]
    fn a_text_only_message_is_one_base64_part() {
        let email = OutboundEmail::new(
            vec![Mailbox::new("ana@example.com").unwrap()],
            "Reset your password",
            "Use this link.",
            IdempotencyKey::new("key-2").unwrap(),
        )
        .unwrap();
        let raw = render(&email);
        let (headers, body) = headers_and_body(&raw);
        let fields = header_fields(headers);
        assert_eq!(field(&fields, "Subject"), "Reset your password");
        assert_eq!(field(&fields, "To"), "<ana@example.com>");
        assert_eq!(field(&fields, "Content-Type"), "text/plain; charset=utf-8");
        assert_eq!(field(&fields, "Content-Transfer-Encoding"), "base64");
        assert_eq!(body, "VXNlIHRoaXMgbGluay4=\r\n");
        assert!(!headers.contains("boundary"));
    }

    #[test]
    fn a_display_name_with_a_dot_is_quoted() {
        let email = OutboundEmail::new(
            vec![
                Mailbox::with_name("ana@example.com", "A.Souza").unwrap(),
                Mailbox::with_name("jo@example.com", "Jo").unwrap(),
            ],
            "Reset your password",
            "Use this link.",
            IdempotencyKey::new("key-3").unwrap(),
        )
        .unwrap();
        let raw = render(&email);
        let (headers, _) = headers_and_body(&raw);
        let fields = header_fields(headers);
        assert_eq!(
            field(&fields, "To"),
            "\"A.Souza\" <ana@example.com>, Jo <jo@example.com>",
            "`.` is not an atom character in an RFC 5322 phrase"
        );
    }

    #[test]
    fn the_envelope_uses_the_header_addresses() {
        let email = OutboundEmail::new(
            vec![
                Mailbox::new("ana@example.com").unwrap(),
                Mailbox::with_name("joao@example.com.br", "João").unwrap(),
            ],
            "Hi",
            "body",
            IdempotencyKey::new("key-3").unwrap(),
        )
        .unwrap();
        let raw = compose(&from(), &email, "id@veytor.test", date(), BOUNDARY).unwrap();
        assert_eq!(
            raw.envelope.from().map(ToString::to_string).as_deref(),
            Some("no-reply@veytor.test")
        );
        assert_eq!(
            raw.envelope
                .to()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            vec!["ana@example.com", "joao@example.com.br"]
        );
    }

    #[test]
    fn boundaries_are_random_and_never_base64() {
        let a = new_boundary();
        let b = new_boundary();
        assert_ne!(a, b);
        assert!(a.contains('-') && a.is_ascii() && a.len() <= 70, "{a}");
    }

    /// Unicode text without control characters (so no CR or LF).
    fn header_text(max: usize) -> impl Strategy<Value = String> {
        proptest::collection::vec(
            prop_oneof![
                3 => proptest::char::range(' ', '~'),
                2 => any::<char>().prop_map(|c| if c.is_control() { ' ' } else { c }),
                1 => Just(' '),
                1 => proptest::sample::select(vec!['ã', 'é', 'ç', 'õ', '—', '🎉', '"', '\\', '=', '?']),
            ],
            0..=max,
        )
        .prop_map(|chars| chars.into_iter().collect())
    }

    fn body_text() -> impl Strategy<Value = String> {
        proptest::collection::vec(
            prop_oneof![
                4 => any::<char>(),
                1 => Just('\r'),
                1 => Just('\n'),
                1 => Just('-'),
            ],
            0..600,
        )
        .prop_map(|chars| chars.into_iter().collect())
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        /// Whatever the subject, names and bodies: the message is ASCII, header lines are at
        /// most 78 characters and folded only with CRLF + space, the headers decode back to
        /// the input, the base64 parts decode back to the bodies, and no body line equals the
        /// boundary.
        #[test]
        fn any_message_is_well_formed_and_round_trips(
            subject in header_text(MAX_SUBJECT_CHARS),
            from_name in header_text(MAX_DISPLAY_NAME_CHARS),
            to_name in header_text(MAX_DISPLAY_NAME_CHARS),
            text in body_text(),
            html in proptest::option::of(body_text()),
        ) {
            let from = if from_name.is_empty() {
                Mailbox::new("no-reply@veytor.test").unwrap()
            } else {
                Mailbox::with_name("no-reply@veytor.test", &from_name).unwrap()
            };
            let to = if to_name.is_empty() {
                Mailbox::new("ana@example.com").unwrap()
            } else {
                Mailbox::with_name("ana@example.com", &to_name).unwrap()
            };
            let mut email = OutboundEmail::new(
                vec![to, Mailbox::new("joao@example.com.br").unwrap()],
                subject.clone(),
                text.clone(),
                IdempotencyKey::new("prop-key").unwrap(),
            )
            .unwrap();
            if let Some(html) = &html {
                email = email.with_html_body(html.clone());
            }
            let boundary = new_boundary();
            let raw = compose(&from, &email, "abc@veytor.test", date(), &boundary).unwrap();
            let raw = String::from_utf8(raw.bytes).unwrap();
            prop_assert!(raw.is_ascii());

            let (headers, body) = headers_and_body(&raw);
            for line in headers.split("\r\n") {
                prop_assert!(line.len() <= MAX_HEADER_LINE, "{line:?}");
                prop_assert!(!line.is_empty() && !line.contains(['\r', '\n']));
                // A continuation line starts with a space and has text after it.
                if line.starts_with(' ') {
                    prop_assert!(!line.trim().is_empty(), "{line:?}");
                }
            }
            let fields = header_fields(headers);
            prop_assert_eq!(decode_header(field(&fields, "Subject")), subject);
            let named = |name: &str, address: &str| if name.is_empty() {
                format!("<{address}>")
            } else {
                format!("{name} <{address}>")
            };
            let from_header = field(&fields, "From");
            let from_decoded = decode_header(from_header);
            let from_decoded = if from_header.starts_with('"') {
                unquote(&from_decoded)
            } else {
                from_decoded
            };
            prop_assert_eq!(from_decoded, named(&from_name, "no-reply@veytor.test"));

            match &html {
                None => {
                    let joined = body.split("\r\n").collect::<String>();
                    prop_assert_eq!(String::from_utf8(b64_decode(&joined)).unwrap(), text);
                    for line in body.split("\r\n") {
                        prop_assert!(line.len() <= 76);
                    }
                }
                Some(html) => {
                    prop_assert_eq!(decoded_parts(body, &boundary), vec![text, html.clone()]);
                    let delimiter = format!("--{boundary}");
                    for line in body.split("\r\n") {
                        prop_assert!(line.len() <= 76 || line.starts_with(&delimiter));
                        if !line.starts_with(&delimiter) {
                            prop_assert!(!line.contains(&boundary), "{line:?}");
                        }
                    }
                    prop_assert_eq!(body.matches(&delimiter).count(), 3);
                }
            }
        }
    }

    /// Removes the quoted-string quoting of a decoded `"name" <address>` header.
    fn unquote(value: &str) -> String {
        match value.strip_prefix('"').and_then(|v| v.rsplit_once("\" <")) {
            Some((name, address)) => format!(
                "{} <{address}",
                name.replace("\\\"", "\"").replace("\\\\", "\\")
            ),
            None => value.to_owned(),
        }
    }
}
