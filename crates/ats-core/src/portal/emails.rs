//! The candidate emails of the privacy portal (consent and privacy spec §4, §7.3): the magic
//! link a candidate asks for, and the privacy notice sent when staff create a candidate.
//!
//! Both are written in the candidate's locale. Their texts are candidate-facing legal texts, so
//! they live with the Country Packs, in `country_packs/generic/emails/<kind>.<locale>.txt`: a
//! subject line, a `---` line, and the body. Each email carries the Message-ID Veytor stored on
//! its link and an idempotency key. Send logs omit both identifiers for privacy notices.

use jiff::Timestamp;

use crate::country_packs::NoticeLocale;
use crate::email::{EmailError, EmailTag, IdempotencyKey, Mailbox, OutboundEmail};
use crate::ids::PortalLinkId;

/// `(subject, body)` templates of one email kind in one locale.
struct Template {
    subject: &'static str,
    body: &'static str,
}

fn split(text: &'static str) -> Template {
    let (subject, body) = text
        .split_once("\n---\n")
        .expect("an email template is a subject, a --- line, and a body");
    Template {
        subject: subject.trim(),
        body: body.trim_start_matches('\n'),
    }
}

/// Which email.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortalEmailKind {
    /// The link a candidate asked for on the portal.
    Link,
    /// The privacy notice and a link, sent when staff create the candidate.
    PrivacyNotice,
}

impl PortalEmailKind {
    pub const ALL: [Self; 2] = [Self::Link, Self::PrivacyNotice];

    fn tag(self) -> &'static str {
        match self {
            Self::Link => "portal_link",
            Self::PrivacyNotice => "privacy_notice",
        }
    }

    fn template(self, locale: NoticeLocale) -> Template {
        split(match (self, locale) {
            (Self::Link, NoticeLocale::EnUs) => {
                include_str!("../country_packs/generic/emails/portal_link.en-US.txt")
            }
            (Self::Link, NoticeLocale::PtBr) => {
                include_str!("../country_packs/generic/emails/portal_link.pt-BR.txt")
            }
            (Self::PrivacyNotice, NoticeLocale::EnUs) => {
                include_str!("../country_packs/generic/emails/privacy_notice.en-US.txt")
            }
            (Self::PrivacyNotice, NoticeLocale::PtBr) => {
                include_str!("../country_packs/generic/emails/privacy_notice.pt-BR.txt")
            }
        })
    }
}

/// One portal email to build. `to` and `notice` are personal or controller data: they go into
/// the message only.
pub struct PortalEmail<'a> {
    pub kind: PortalEmailKind,
    pub link_id: PortalLinkId,
    pub to: &'a str,
    pub locale: NoticeLocale,
    pub organization_name: &'a str,
    pub business_unit_name: &'a str,
    /// `{PUBLIC_ORIGIN}/privacy/{slug}/open#token=…`.
    pub link: &'a str,
    pub expires_at: Timestamp,
    /// The rendered privacy notice, for [`PortalEmailKind::PrivacyNotice`].
    pub notice: Option<&'a str>,
    /// The Message-ID stored on the link.
    pub message_id: &'a str,
}

fn fill(template: &str, email: &PortalEmail<'_>) -> String {
    template
        .replace("{organization_name}", email.organization_name)
        .replace("{business_unit_name}", email.business_unit_name)
        .replace(
            "{expires}",
            &email.expires_at.strftime("%Y-%m-%d %H:%M").to_string(),
        )
        .replace("{notice}", email.notice.unwrap_or_default())
        // Last, so no value above can smuggle a placeholder in.
        .replace("{link}", email.link)
}

/// Builds the message. The idempotency key is the link's ID: one link, one email.
pub fn build(email: &PortalEmail<'_>) -> Result<OutboundEmail, EmailError> {
    build_for_attempt(email, email.link_id.as_uuid())
}

/// Builds a message keyed by one durable notice attempt, including after a known rejection.
pub(crate) fn build_for_attempt(
    email: &PortalEmail<'_>,
    attempt_id: uuid::Uuid,
) -> Result<OutboundEmail, EmailError> {
    let template = email.kind.template(email.locale);
    let subject = template
        .subject
        .replace("{organization_name}", email.organization_name);
    OutboundEmail::new(
        vec![Mailbox::new(email.to)?],
        subject,
        fill(template.body, email),
        IdempotencyKey::new(&if email.kind == PortalEmailKind::PrivacyNotice
            && email.message_id.starts_with("n.")
        {
            attempt_id.to_string()
        } else {
            format!("{}.{}", email.kind.tag(), attempt_id)
        })?,
    )?
    .with_message_id(email.message_id)
    .map(|built| {
        let built = built.with_tags(vec![
            EmailTag::new("kind", email.kind.tag()).expect("a valid tag"),
        ]);
        if email.kind == PortalEmailKind::PrivacyNotice {
            built.without_delivery_id_logs()
        } else {
            built
        }
    })
}

/// The two messages in a review request's lifecycle. Both lead to the portal sign-in page.
#[derive(Clone, Copy)]
pub enum ReviewNotification {
    Received,
    Resolved,
}

/// A review notification carries the portal URL only. Request and response text stay in the app.
pub fn review_notification(
    kind: ReviewNotification,
    request_id: uuid::Uuid,
    to: &str,
    locale: NoticeLocale,
    origin: &str,
    organization_slug: &str,
) -> Result<OutboundEmail, EmailError> {
    let tag = match kind {
        ReviewNotification::Received => "privacy_request_received",
        ReviewNotification::Resolved => "privacy_request_resolved",
    };
    let template = split(match (kind, locale) {
        (ReviewNotification::Received, NoticeLocale::EnUs) => {
            include_str!("../country_packs/generic/emails/privacy_request_received.en-US.txt")
        }
        (ReviewNotification::Received, NoticeLocale::PtBr) => {
            include_str!("../country_packs/generic/emails/privacy_request_received.pt-BR.txt")
        }
        (ReviewNotification::Resolved, NoticeLocale::EnUs) => {
            include_str!("../country_packs/generic/emails/privacy_request_resolved.en-US.txt")
        }
        (ReviewNotification::Resolved, NoticeLocale::PtBr) => {
            include_str!("../country_packs/generic/emails/privacy_request_resolved.pt-BR.txt")
        }
    });
    let url = format!(
        "{}{}",
        origin.trim_end_matches('/'),
        super::portal_path(organization_slug)
    );
    OutboundEmail::new(
        vec![Mailbox::new(to)?],
        template.subject,
        template.body.replace("{link}", &url),
        IdempotencyKey::new(&format!("{tag}.{request_id}"))?,
    )
    .map(|email| email.with_tags(vec![EmailTag::new("kind", tag).expect("a valid tag")]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn email(kind: PortalEmailKind, locale: NoticeLocale) -> OutboundEmail {
        build(&PortalEmail {
            kind,
            link_id: PortalLinkId::new(),
            to: "ana@example.com",
            locale,
            organization_name: "Acme",
            business_unit_name: "Acme Brasil",
            link: "https://ats.example.com/privacy/acme/open#token=SECRET",
            expires_at: "2026-12-02T10:00:00Z".parse().unwrap(),
            notice: Some("THE NOTICE"),
            message_id: "abc@ats.example.com",
        })
        .unwrap()
    }

    #[test]
    fn every_kind_and_locale_fills_every_placeholder_and_carries_the_link() {
        for kind in PortalEmailKind::ALL {
            for locale in NoticeLocale::ALL {
                let built = email(kind, locale);
                let body = built.text_body();
                assert!(body.contains("#token=SECRET"), "{kind:?} {locale}");
                assert!(body.contains("Acme Brasil"), "{kind:?} {locale}");
                assert!(body.contains("2026-12-02 10:00"), "{kind:?} {locale}");
                assert!(built.subject().contains("Acme"), "{kind:?} {locale}");
                assert!(!body.contains('{') && !built.subject().contains('{'));
                assert_eq!(
                    body.contains("THE NOTICE"),
                    kind == PortalEmailKind::PrivacyNotice
                );
                assert_eq!(built.message_id(), Some("abc@ats.example.com"));
                // The key is logged: IDs only.
                let key = built.idempotency_key().as_str();
                assert!(!key.contains("SECRET") && !key.contains("ana"), "{key}");
            }
        }
        assert_ne!(
            email(PortalEmailKind::Link, NoticeLocale::EnUs).subject(),
            email(PortalEmailKind::Link, NoticeLocale::PtBr).subject()
        );
    }
}
