//! Reading a mailed-in message (resume matching spec §7.4, ADR 0016 A7): the sender, the
//! receipt's `Message-ID` digest, the attachments, the structural limits, and the relay's
//! `Authentication-Results`.

use ats_core::resumes::inbound::message::{MessageError, Unverified, read, verify_sender};
use proptest::prelude::*;

const PDF: &str = "JVBERi0xLjQKJSVFT0YK";
const EXE: &str = "TVqQAAMAAAAEAAAA";
const AUTHSERV: &str = "mx.example.com";

fn pdf_part(name: &str) -> String {
    format!(
        "Content-Type: application/pdf\r\nContent-Disposition: attachment; filename=\"{name}\"\r\n\
         Content-Transfer-Encoding: base64\r\n\r\n{PDF}\r\n"
    )
}

fn mixed(boundary: &str, parts: &[String]) -> String {
    let mut body = format!("Content-Type: multipart/mixed; boundary={boundary}\r\n\r\n");
    for part in parts {
        body.push_str(&format!("--{boundary}\r\n{part}"));
    }
    body.push_str(&format!("--{boundary}--\r\n"));
    body
}

fn message(headers: &str, entity: &str) -> Vec<u8> {
    format!("{headers}MIME-Version: 1.0\r\n{entity}").into_bytes()
}

fn plain_headers() -> &'static str {
    "From: Ana Souza <Ana.Souza@Example.org>\r\nMessage-ID: <abc.123@example.org>\r\n\
     Subject: Resume\r\n"
}

#[test]
fn reads_the_sender_the_digest_and_the_attachment() {
    let raw = message(plain_headers(), &mixed("b", &[pdf_part("cv.pdf")]));
    let read = read(&raw).expect("readable");
    assert_eq!(read.email, "ana.souza@example.org");
    assert_eq!(read.display_name, "Ana Souza");
    assert_eq!(read.attachments.len(), 1);
    assert_eq!(read.attachments[0].file_name.as_deref(), Some("cv.pdf"));
    assert!(read.attachments[0].bytes.starts_with(b"%PDF-"));
}

#[test]
fn the_digest_ignores_brackets_and_space_and_keeps_case() {
    let digest = |id: &str| {
        let headers = format!("From: a@example.org\r\nMessage-ID: {id}\r\n");
        read(&message(&headers, &pdf_part("cv.pdf")))
            .expect("readable")
            .message_digest
    };
    assert_eq!(digest("<x@h>"), digest("  x@h "));
    assert_ne!(digest("<x@h>"), digest("<X@h>"));
}

#[test]
fn an_encoded_display_name_is_decoded_and_a_missing_one_is_the_local_part() {
    let headers = "From: =?UTF-8?Q?Jo=C3=A3o_Lima?= <joao@example.org>\r\nMessage-ID: <1@x>\r\n";
    let named = read(&message(headers, &pdf_part("cv.pdf"))).expect("readable");
    assert_eq!(named.display_name, "João Lima");
    let headers = "From: joao@example.org\r\nMessage-ID: <1@x>\r\n";
    let bare = read(&message(headers, &pdf_part("cv.pdf"))).expect("readable");
    assert_eq!(bare.display_name, "joao");
}

#[test]
fn finds_attachments_in_nested_multiparts_and_messages() {
    let inner = format!(
        "Content-Type: message/rfc822\r\n\r\nFrom: b@example.org\r\n{}",
        mixed("inner", &[pdf_part("forwarded.pdf")])
    );
    let nested = mixed("mid", &[pdf_part("nested.pdf")]);
    let raw = message(plain_headers(), &mixed("out", &[nested, inner]));
    let read = read(&raw).expect("readable");
    let names: Vec<_> = read
        .attachments
        .iter()
        .filter_map(|a| a.file_name.as_deref())
        .collect();
    assert_eq!(names, ["nested.pdf", "forwarded.pdf"]);
    // The sender is the outer message's.
    assert_eq!(read.email, "ana.souza@example.org");
}

#[test]
fn an_inner_boundary_that_extends_the_outer_close_delimiter_does_not_close_it() {
    let inner = mixed("out--x", &[pdf_part("inner.pdf")]);
    let raw = message(
        plain_headers(),
        &mixed("out", &[inner, pdf_part("after.pdf")]),
    );
    let read = read(&raw).expect("readable");
    let names: Vec<_> = read
        .attachments
        .iter()
        .filter_map(|a| a.file_name.as_deref())
        .collect();
    assert_eq!(names, ["inner.pdf", "after.pdf"]);
}

#[test]
fn a_close_delimiter_followed_by_white_space_still_closes() {
    let entity = format!(
        "Content-Type: multipart/mixed; boundary=out\r\n\r\n--out\r\n{}--out-- \t\r\n\
         --out\r\n{}",
        pdf_part("cv.pdf"),
        pdf_part("epilogue.pdf")
    );
    let read = read(&message(plain_headers(), &entity)).expect("readable");
    assert_eq!(read.attachments.len(), 1);
}

#[test]
fn a_message_with_only_other_files_has_no_accepted_attachment() {
    let exe = format!(
        "Content-Type: application/pdf\r\nContent-Disposition: attachment; filename=cv.pdf\r\n\
         Content-Transfer-Encoding: base64\r\n\r\n{EXE}\r\n"
    );
    let text = "Content-Type: text/plain\r\n\r\nHello\r\n".to_owned();
    let raw = message(plain_headers(), &mixed("b", &[text, exe]));
    assert_eq!(read(&raw).err(), Some(MessageError::NoAttachment));
}

#[test]
fn refuses_a_missing_or_doubled_sender_or_message_id() {
    let part = pdf_part("cv.pdf");
    let cases = [
        ("Message-ID: <1@x>\r\n", MessageError::From),
        (
            "From: a@x.org, b@x.org\r\nMessage-ID: <1@x>\r\n",
            MessageError::From,
        ),
        (
            "From: a@x.org\r\nFrom: b@x.org\r\nMessage-ID: <1@x>\r\n",
            MessageError::From,
        ),
        (
            "From: team: a@x.org;\r\nMessage-ID: <1@x>\r\n",
            MessageError::From,
        ),
        ("From: a@x.org\r\n", MessageError::MessageId),
        (
            "From: a@x.org\r\nMessage-ID: <>\r\n",
            MessageError::MessageId,
        ),
        (
            "From: a@x.org\r\nMessage-ID: <1@x>\r\nMessage-ID: <2@x>\r\n",
            MessageError::MessageId,
        ),
    ];
    for (headers, expected) in cases {
        assert_eq!(
            read(&message(headers, &part)).err(),
            Some(expected),
            "{headers}"
        );
    }
}

#[test]
fn accepts_five_attachments_and_refuses_six() {
    let five = vec![pdf_part("cv.pdf"); 5];
    let raw = message(plain_headers(), &mixed("b", &five));
    assert_eq!(read(&raw).expect("readable").attachments.len(), 5);
    let six = vec![pdf_part("cv.pdf"); 6];
    let raw = message(plain_headers(), &mixed("b", &six));
    assert_eq!(read(&raw).err(), Some(MessageError::TooManyAttachments));
}

#[test]
fn refuses_more_than_fifty_parts_ten_levels_or_64_kib_of_headers() {
    let many = vec!["Content-Type: text/plain\r\n\r\nx\r\n".to_owned(); 50];
    let raw = message(plain_headers(), &mixed("b", &many));
    assert_eq!(read(&raw).err(), Some(MessageError::Structure));

    let mut deep = pdf_part("cv.pdf");
    for level in 0..11 {
        deep = mixed(&format!("d{level}"), &[deep]);
    }
    let raw = message(plain_headers(), &deep);
    assert_eq!(read(&raw).err(), Some(MessageError::Structure));

    let long = format!(
        "X-Long: {}\r\n{}",
        "a".repeat(65 * 1024),
        pdf_part("cv.pdf")
    );
    let raw = message(plain_headers(), &mixed("b", &[long]));
    assert_eq!(read(&raw).err(), Some(MessageError::Structure));
}

fn verified(results: &str) -> Vec<u8> {
    message(
        &format!("Authentication-Results: {results}\r\n{}", plain_headers()),
        &pdf_part("cv.pdf"),
    )
}

#[test]
fn honours_an_aligned_pass_in_the_first_header() {
    for results in [
        "mx.example.com; dmarc=pass header.from=example.org",
        "MX.example.com 1; spf=pass smtp.mailfrom=other.net;\r\n dmarc=pass (p=reject) header.from=Example.ORG",
        "(relay) mx.example.com (x); dkim=pass header.d=example.org; dmarc = pass header.from = \"example.org\"",
    ] {
        let sender = verify_sender(&verified(results), AUTHSERV).expect(results);
        assert_eq!(sender.header_from_domain, "example.org");
        assert_eq!(sender.authserv_id, AUTHSERV);
    }
}

#[test]
fn refuses_every_other_report() {
    for results in [
        "mx.attacker.net; dmarc=pass header.from=example.org",
        "mx.example.com; dmarc=fail header.from=example.org",
        "mx.example.com; dmarc=none header.from=example.org",
        "mx.example.com; dmarc=temperror header.from=example.org",
        "mx.example.com; dmarc=permerror header.from=example.org",
        "mx.example.com; dmarc=pass header.from=other.org",
        "mx.example.com; dmarc=pass header.from=sub.example.org",
        "mx.example.com; dmarc=pass",
        "mx.example.com; spf=pass smtp.mailfrom=example.org",
        "mx.example.com; none",
        "mx.example.com; spf=pass (dmarc=pass header.from=example.org)",
        "mx.example.com; spf=pass reason=\"x; dmarc=pass header.from=example.org\"",
        "mx.example.com; dmarc=fail header.from=example.org; dmarc=pass header.from=example.org",
        "mx.example.com; dmarc=pass header.from=example.org header.from=other.org",
        "mx.example.com; dmarc=pass header.from=example.org (unclosed",
    ] {
        assert_eq!(
            verify_sender(&verified(results), AUTHSERV).err(),
            Some(Unverified),
            "{results}"
        );
    }
}

#[test]
fn the_report_must_be_first_and_alone() {
    let pass = "mx.example.com; dmarc=pass header.from=example.org";
    let part = pdf_part("cv.pdf");
    let not_first = format!("{}Authentication-Results: {pass}\r\n", plain_headers());
    let second = format!(
        "Authentication-Results: {pass}\r\n{}Authentication-Results: mx.example.com; none\r\n",
        plain_headers()
    );
    for headers in [plain_headers().to_owned(), not_first, second] {
        assert_eq!(
            verify_sender(&message(&headers, &part), AUTHSERV).err(),
            Some(Unverified),
            "{headers}"
        );
    }
    // Another server's report below the relay's changes nothing.
    let other = format!(
        "Authentication-Results: {pass}\r\n{}Authentication-Results: mx.other.net; dmarc=fail\r\n",
        plain_headers()
    );
    assert!(verify_sender(&message(&other, &part), AUTHSERV).is_ok());
}

#[test]
fn two_senders_are_not_verified() {
    let pass = "Authentication-Results: mx.example.com; dmarc=pass header.from=example.org\r\n";
    for from in [
        "From: a@example.org, b@example.org\r\n",
        "From: a@example.org\r\nFrom: b@example.org\r\n",
    ] {
        let headers = format!("{pass}{from}Message-ID: <1@x>\r\n");
        let raw = message(&headers, &pdf_part("cv.pdf"));
        assert_eq!(verify_sender(&raw, AUTHSERV).err(), Some(Unverified));
    }
}

/// The size of the thread that reads a message in the server.
const BLOCKING_STACK: usize = 2 * 1024 * 1024;
const NEAR_LIMIT: usize = 25 * 1024 * 1024 - 1024;

fn read_on_a_small_stack(raw: Vec<u8>) -> Option<MessageError> {
    std::thread::Builder::new()
        .stack_size(BLOCKING_STACK)
        .spawn(move || read(&raw).err())
        .expect("a thread")
        .join()
        .expect("no panic")
}

fn repeated_to_the_limit(mut entity: String, unit: &str) -> Vec<u8> {
    let count = (NEAR_LIMIT - entity.len()) / unit.len();
    entity.push_str(&unit.repeat(count));
    message(plain_headers(), &entity)
}

#[test]
fn deeply_nested_messages_are_refused_before_they_are_built() {
    let unit = "Content-Type:message/rfc822\n\n";
    let raw = repeated_to_the_limit(unit.to_owned(), unit);
    assert_eq!(read_on_a_small_stack(raw), Some(MessageError::Structure));
}

#[test]
fn millions_of_empty_parts_are_refused_at_the_part_budget() {
    let head = "Content-Type: multipart/mixed; boundary=b\n\n".to_owned();
    let raw = repeated_to_the_limit(head, "--b\n\n");
    assert_eq!(read_on_a_small_stack(raw), Some(MessageError::Structure));
}

/// A part of an HTML body's signature, or a photo a person attached.
fn image_part(disposition: &str, content_id: bool) -> String {
    let id = if content_id {
        "Content-ID: <logo@x>\r\n"
    } else {
        ""
    };
    format!(
        "Content-Type: image/png\r\nContent-Disposition: {disposition}\r\n{id}\
         Content-Transfer-Encoding: base64\r\n\r\niVBORw0KGgoAAAANSUhEUg==\r\n"
    )
}

fn related(parts: &[String]) -> String {
    mixed("rel", parts).replacen("multipart/mixed", "multipart/related", 1)
}

#[test]
fn the_images_of_an_html_body_are_not_attachments() {
    let html = "Content-Type: text/html\r\n\r\n<img src=cid:logo@x>\r\n".to_owned();
    let mut body = vec![html];
    body.extend(vec![image_part("inline", true); 6]);
    let raw = message(
        plain_headers(),
        &mixed("b", &[related(&body), pdf_part("cv.pdf")]),
    );
    let read = read(&raw).expect("readable");
    assert_eq!(read.attachments.len(), 1);
    assert_eq!(read.attachments[0].file_name.as_deref(), Some("cv.pdf"));
}

#[test]
fn an_attached_or_loose_inline_file_is_still_imported() {
    let inline_pdf = pdf_part("cv.pdf").replace("attachment", "inline");
    for (entity, expected) in [
        (related(&[image_part("attachment", true)]), 1),
        (
            related(&[inline_pdf.replace("\r\n\r\n", "\r\nContent-ID: <cv@x>\r\n\r\n")]),
            1,
        ),
        (mixed("b", &[image_part("inline", true)]), 1),
        (related(&[image_part("inline", false)]), 1),
    ] {
        let raw = message(plain_headers(), &entity);
        assert_eq!(
            read(&raw).map(|read| read.attachments.len()),
            Ok(expected),
            "{entity}"
        );
    }
}

proptest! {
    #[test]
    fn any_bytes_are_read_or_refused(raw in proptest::collection::vec(any::<u8>(), 0..2048)) {
        let _ = read(&raw);
        let _ = verify_sender(&raw, AUTHSERV);
    }
}
