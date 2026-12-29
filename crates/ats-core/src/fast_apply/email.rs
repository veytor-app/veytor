//! The confirmation email of a Fast Apply submission (career-site-and-fast-apply §7.6): one
//! message for every case, holding the job (none for the talent pool), the unit, this
//! submission's reference, the purposes ticked on it, and one link. It holds no other submitted value
//! and nothing from a record.

use jiff::Timestamp;

use crate::auth::link_token::LinkToken;
use crate::country_packs::NoticeLocale;
use crate::country_packs::privacy::Purpose;
use crate::email::{EmailError, EmailTag, IdempotencyKey, Mailbox, OutboundEmail};
use crate::ids::ApplicationSubmissionId;
use crate::portal;

const TAG: &str = "application_confirmation";

/// One confirmation email. `to` is personal data: it goes into the message only.
pub struct ConfirmationEmail<'a> {
    pub submission_id: ApplicationSubmissionId,
    pub to: &'a str,
    pub locale: NoticeLocale,
    /// `None` for a talent pool submission, which has its own text.
    pub job_title: Option<&'a str>,
    pub unit_name: &'a str,
    pub reference: &'a str,
    /// The purposes ticked on this submission.
    pub purposes: &'a [Purpose],
    pub public_origin: &'a str,
    pub organization_slug: &'a str,
    pub token: &'a LinkToken,
    pub expires_at: Timestamp,
    /// The Message-ID stored on the link.
    pub message_id: &'a str,
}

/// The sentence about the ticked purposes. The file holds the sentence that names them, the
/// sentence for none, and one name per purpose, in the order of [`Purpose::ALL`].
fn purposes_sentence(locale: NoticeLocale, ticked: &[Purpose]) -> String {
    let lines: Vec<&str> = match locale {
        NoticeLocale::EnUs => include_str!(
            "../country_packs/generic/emails/application_confirmation_purposes.en-US.txt"
        ),
        NoticeLocale::PtBr => include_str!(
            "../country_packs/generic/emails/application_confirmation_purposes.pt-BR.txt"
        ),
    }
    .lines()
    .collect();
    let names: Vec<&str> = Purpose::ALL
        .iter()
        .zip(&lines[2..])
        .filter(|(purpose, _)| ticked.contains(purpose))
        .map(|(_, name)| *name)
        .collect();
    if names.is_empty() {
        lines[1].to_owned()
    } else {
        lines[0].replace("{names}", &names.join(", "))
    }
}

/// Fills every `{name}` of `template` in one pass, so no value can bring in a placeholder.
fn fill(template: &str, values: &[(&str, &str)]) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        match values
            .iter()
            .find_map(|(name, value)| Some((rest.strip_prefix(name)?, value)))
        {
            Some((after, value)) => {
                out.push_str(value);
                rest = after;
            }
            None => {
                out.push('{');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The text body as HTML: one paragraph per block, with `link` as an anchor.
fn html(body: &str, link: &str) -> String {
    let link = escape(link);
    let anchor = format!("<a href=\"{link}\">{link}</a>");
    body.trim_end()
        .split("\n\n")
        .map(|block| {
            let block = escape(block).replace(&link, &anchor);
            format!("<p>{}</p>\n", block.replace('\n', "<br>\n"))
        })
        .collect()
}

/// Builds the message. The idempotency key is the submission's: one submission, one email.
pub fn build(email: &ConfirmationEmail<'_>) -> Result<OutboundEmail, EmailError> {
    let template = match (email.job_title, email.locale) {
        (Some(_), NoticeLocale::EnUs) => {
            include_str!("../country_packs/generic/emails/application_confirmation.en-US.txt")
        }
        (Some(_), NoticeLocale::PtBr) => {
            include_str!("../country_packs/generic/emails/application_confirmation.pt-BR.txt")
        }
        (None, NoticeLocale::EnUs) => {
            include_str!("../country_packs/generic/emails/talent_pool_confirmation.en-US.txt")
        }
        (None, NoticeLocale::PtBr) => {
            include_str!("../country_packs/generic/emails/talent_pool_confirmation.pt-BR.txt")
        }
    };
    let (subject, body) = template
        .split_once("\n---\n")
        .expect("an email template is a subject, a --- line, and a body");
    let link = email.token.link(
        email.public_origin,
        &portal::confirm_path(email.organization_slug),
    );
    let purposes = purposes_sentence(email.locale, email.purposes);
    let expires = email.expires_at.strftime("%Y-%m-%d %H:%M").to_string();
    let values = [
        ("{job_title}", email.job_title.unwrap_or_default()),
        ("{unit_name}", email.unit_name),
        ("{reference}", email.reference),
        ("{purposes}", purposes.as_str()),
        ("{expires}", expires.as_str()),
        ("{link}", link.as_str()),
    ];
    let body = fill(body, &values);
    let html = html(&body, &link);
    Ok(OutboundEmail::new(
        vec![Mailbox::new(email.to)?],
        fill(subject.trim(), &values),
        body,
        IdempotencyKey::new(&format!("{TAG}.{}", email.submission_id.as_uuid()))?,
    )?
    .with_html_body(html)
    .with_message_id(email.message_id)?
    .with_tags(vec![EmailTag::new("kind", TAG).expect("a valid tag")]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn built(locale: NoticeLocale, job_title: &str, purposes: &[Purpose]) -> OutboundEmail {
        build(&ConfirmationEmail {
            submission_id: ApplicationSubmissionId::new(),
            to: "ana@example.com",
            locale,
            job_title: Some(job_title),
            unit_name: "Acme Brasil",
            reference: "0123ABCD",
            purposes,
            public_origin: "https://ats.example.com/",
            organization_slug: "acme",
            token: &LinkToken::from_bytes([0; 32]),
            expires_at: "2026-12-02T10:00:00Z".parse().unwrap(),
            message_id: "abc@ats.example.com",
        })
        .unwrap()
    }

    #[test]
    fn both_bodies_carry_exactly_the_confirmation_page_link_in_both_locales() {
        let link = format!(
            "https://ats.example.com/privacy/acme/confirm#token={}",
            "A".repeat(43)
        );
        for locale in NoticeLocale::ALL {
            let email = built(locale, "Welder", &[]);
            let html = email.html_body().unwrap();
            assert_eq!(
                email.text_body().lines().filter(|l| *l == link).count(),
                1,
                "{locale}"
            );
            assert!(
                html.contains(&format!("<a href=\"{link}\">{link}</a>")),
                "{locale}"
            );
            assert_eq!(html.matches("#token=").count(), 2, "{locale}");
            for text in [email.text_body(), email.subject(), html] {
                assert!(!text.contains('{'), "{locale}: {text}");
            }
            let body = email.text_body();
            for value in ["Welder", "Acme Brasil", "0123ABCD", "2026-12-02 10:00"] {
                assert!(body.contains(value), "{locale} {value}");
            }
        }
    }

    #[test]
    fn the_email_names_the_ticked_purposes_or_says_that_none_was_ticked() {
        let ticked = [Purpose::TalentPool, Purpose::AiScoring];
        let email = built(NoticeLocale::EnUs, "Welder", &ticked);
        assert!(
            email
                .text_body()
                .contains("You ticked consent for: AI evaluation, Talent pool.")
        );
        let email = built(NoticeLocale::PtBr, "Welder", &[]);
        assert!(
            email
                .text_body()
                .contains("Você não marcou nenhuma finalidade de consentimento.")
        );
    }

    #[test]
    fn a_talent_pool_email_names_the_unit_and_no_job_in_both_locales() {
        for locale in NoticeLocale::ALL {
            let email = build(&ConfirmationEmail {
                submission_id: ApplicationSubmissionId::new(),
                to: "ana@example.com",
                locale,
                job_title: None,
                unit_name: "Acme Brasil",
                reference: "0123ABCD",
                purposes: &[Purpose::TalentPool],
                public_origin: "https://ats.example.com/",
                organization_slug: "acme",
                token: &LinkToken::from_bytes([0; 32]),
                expires_at: "2026-12-02T10:00:00Z".parse().unwrap(),
                message_id: "abc@ats.example.com",
            })
            .unwrap();
            for text in [
                email.text_body(),
                email.subject(),
                email.html_body().unwrap(),
            ] {
                assert!(!text.contains('{'), "{locale}: {text}");
                assert!(text.contains("Acme Brasil"), "{locale}: {text}");
            }
            assert!(email.text_body().contains("#token="), "{locale}");
        }
    }

    #[test]
    fn a_job_title_is_text_in_both_bodies() {
        let email = built(NoticeLocale::EnUs, "<b>{link}</b>", &[]);
        assert_eq!(email.text_body().matches("#token=").count(), 1);
        assert!(email.text_body().contains("<b>{link}</b>"));
        assert!(
            email
                .html_body()
                .unwrap()
                .contains("&lt;b&gt;{link}&lt;/b&gt;")
        );
    }
}
