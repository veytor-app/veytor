//! The texts of the invitation and password reset emails (spec §7.4, §7.5) in each interface
//! language. They live with the Country Packs, in
//! `country_packs/generic/emails/<kind>.<locale>.txt`: a subject line, a `---` line, and the
//! body.

use crate::country_packs::NoticeLocale;

/// Which email.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountEmail {
    /// An invitation a user sends; fills `{inviter_name}`.
    Invitation,
    /// An invitation an API key sends: it names no person.
    InvitationByKey,
    PasswordReset,
}

macro_rules! template {
    ($name:literal) => {
        include_str!(concat!("../country_packs/generic/emails/", $name, ".txt"))
    };
}

impl AccountEmail {
    pub const ALL: [Self; 3] = [Self::Invitation, Self::InvitationByKey, Self::PasswordReset];

    fn template(self, locale: NoticeLocale) -> &'static str {
        match (self, locale) {
            (Self::Invitation, NoticeLocale::EnUs) => template!("invitation.en-US"),
            (Self::Invitation, NoticeLocale::PtBr) => template!("invitation.pt-BR"),
            (Self::InvitationByKey, NoticeLocale::EnUs) => template!("invitation_by_key.en-US"),
            (Self::InvitationByKey, NoticeLocale::PtBr) => template!("invitation_by_key.pt-BR"),
            (Self::PasswordReset, NoticeLocale::EnUs) => template!("password_reset.en-US"),
            (Self::PasswordReset, NoticeLocale::PtBr) => template!("password_reset.pt-BR"),
        }
    }

    /// The `(subject, body)` of the email with every `{name}` of `values` filled in. The values
    /// are never read as templates: a name that holds `{link}` stays as typed.
    pub fn render(self, locale: NoticeLocale, values: &[(&str, &str)]) -> (String, String) {
        let (subject, body) = self
            .template(locale)
            .split_once("\n---\n")
            .expect("an email template is a subject, a --- line, and a body");
        (fill(subject.trim(), values), fill(body, values))
    }
}

/// Replaces the `{name}` placeholders in one pass over the template.
fn fill(template: &str, values: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        let value = values.iter().find_map(|(name, value)| {
            let after = rest[1..].strip_prefix(name)?.strip_prefix('}')?;
            Some((*value, after))
        });
        match value {
            Some((value, after)) => {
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

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    const NAMES: [&str; 5] = [
        "organization_name",
        "inviter_name",
        "name",
        "expires",
        "link",
    ];

    #[test]
    fn every_template_fills_every_placeholder_and_keeps_the_link() {
        let values: Vec<(&str, &str)> = NAMES.iter().map(|name| (*name, "x")).collect();
        for email in AccountEmail::ALL {
            for locale in NoticeLocale::ALL {
                let (subject, body) = email.render(locale, &values);
                assert!(!subject.contains(['{', '\n']), "{subject}");
                assert!(!body.contains('{'), "{body}");
                assert!(email.template(locale).contains("{link}"));
            }
        }
    }

    proptest! {
        #[test]
        fn a_value_is_never_expanded(value in r"[a-z {}_]{0,12}(\{link\})?") {
            let (_, body) = AccountEmail::PasswordReset.render(
                NoticeLocale::EnUs,
                &[("name", &value), ("organization_name", "Acme"), ("link", "SECRET")],
            );
            let greeting = format!("Hello {value},");
            prop_assert!(body.contains(&greeting));
            prop_assert_eq!(
                body.matches("SECRET").count(),
                1
            );
        }
    }
}
