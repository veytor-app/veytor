//! The invitation and password reset emails (spec §7.4, §7.5).
//!
//! Each link carries its token in the URL fragment, which browsers never send to a server, so it
//! cannot land in an access log. The idempotency key holds IDs only, because senders log it.

use ats_core::email::{EmailError, EmailTag, IdempotencyKey, Mailbox, OutboundEmail};
use ats_core::ids::{ApiKeyId, InvitationId, UserId};
use jiff::Timestamp;
use uuid::Uuid;

use crate::error::ApiError;

/// An invitation to join an organization.
pub struct Invitation<'a> {
    pub id: InvitationId,
    pub to: &'a str,
    pub organization_name: &'a str,
    /// The user who sends the invitation. `None` for an invitation an API key sends: the email
    /// then names the organization and no person (spec §7.5).
    pub inviter_name: Option<&'a str>,
    /// `{PUBLIC_ORIGIN}/auth/accept-invitation#token=…`.
    pub link: &'a str,
    pub sent_at: Timestamp,
    pub expires_at: Timestamp,
    /// A random ID chosen for this issuance before the send. Never stored, and not derived from
    /// the token.
    pub issuance_id: Uuid,
}

/// The invitation email. Each issuance (a creation, a replacement, a resend) is its own message
/// with its own idempotency key: `invitation.<id>.<sent_at in microseconds>.<issuance_id>`
/// (spec §7.5, ADR 0007 §2). A retry of the provider call of one send reuses the key; nothing
/// else does, also when the clock does not move.
pub fn invitation(invitation: &Invitation<'_>) -> Result<OutboundEmail, EmailError> {
    let (subject, greeting) = match invitation.inviter_name {
        Some(inviter) => (
            format!("Join {} on Veytor", invitation.organization_name),
            format!(
                "{inviter} invited you to join {} on Veytor.",
                invitation.organization_name
            ),
        ),
        None => (
            format!(
                "You are invited to join {} on Veytor",
                invitation.organization_name
            ),
            format!(
                "You are invited to join {} on Veytor.",
                invitation.organization_name
            ),
        ),
    };
    let text = format!(
        "Hello,\n\n\
         {greeting}\n\n\
         Accept the invitation and choose your password here:\n{link}\n\n\
         This link works once and expires on {expires} (UTC). If you did not expect this \
         invitation, you can ignore this email.\n",
        link = invitation.link,
        expires = invitation.expires_at.strftime("%Y-%m-%d %H:%M"),
    );
    OutboundEmail::new(
        vec![Mailbox::new(invitation.to)?],
        subject,
        text,
        IdempotencyKey::new(&format!(
            "invitation.{}.{}.{}",
            invitation.id,
            invitation.sent_at.as_microsecond(),
            invitation.issuance_id
        ))?,
    )
    .map(|email| {
        email.with_tags(vec![
            EmailTag::new("kind", "invitation").expect("a valid tag"),
        ])
    })
}

/// A password reset link.
pub struct PasswordReset<'a> {
    pub user_id: UserId,
    pub to: &'a str,
    pub display_name: &'a str,
    pub organization_name: &'a str,
    /// `{PUBLIC_ORIGIN}/auth/reset-password#token=…`.
    pub link: &'a str,
    pub sent_at: Timestamp,
    /// A random ID chosen for this issuance, so two links of one user never share a key.
    pub issuance_id: Uuid,
}

/// The password reset email.
pub fn password_reset(reset: &PasswordReset<'_>) -> Result<OutboundEmail, EmailError> {
    let text = format!(
        "Hello {name},\n\n\
         Someone asked to reset the password of your Veytor account in {organization}.\n\n\
         Choose a new password here:\n{link}\n\n\
         This link works once and expires in one hour. Setting a new password signs you out \
         everywhere. If you did not ask for this, you can ignore this email; your password \
         stays the same.\n",
        name = reset.display_name,
        organization = reset.organization_name,
        link = reset.link,
    );
    OutboundEmail::new(
        vec![Mailbox::new(reset.to)?],
        "Reset your Veytor password",
        text,
        IdempotencyKey::new(&format!(
            "password-reset.{}.{}.{}",
            reset.user_id,
            reset.sent_at.as_microsecond(),
            reset.issuance_id
        ))?,
    )
    .map(|email| {
        email.with_tags(vec![
            EmailTag::new("kind", "password_reset").expect("a valid tag"),
        ])
    })
}

/// A new MCP key, told to the user it acts as. It holds no key material.
pub struct McpKeyCreated<'a> {
    pub api_key_id: ApiKeyId,
    pub to: &'a str,
    pub display_name: &'a str,
    pub organization_name: &'a str,
    /// The name the user gave the key.
    pub name: &'a str,
    pub expires_at: Timestamp,
}

/// The notice of a new MCP key.
pub fn mcp_key_created(key: &McpKeyCreated<'_>) -> Result<OutboundEmail, EmailError> {
    let text = format!(
        "Hello {recipient},\n\n\
         A new MCP key named \"{name}\" was created for your Veytor account in \
         {organization}. It lets an AI agent act as you until {expires} (UTC).\n\n\
         If you did not create it, revoke it and change your password.\n",
        recipient = key.display_name,
        name = key.name,
        organization = key.organization_name,
        expires = key.expires_at.strftime("%Y-%m-%d %H:%M"),
    );
    OutboundEmail::new(
        vec![Mailbox::new(key.to)?],
        "A new MCP key for your Veytor account",
        text,
        IdempotencyKey::new(&format!("mcp-key.{}", key.api_key_id))?,
    )
    .map(|email| {
        email.with_tags(vec![
            EmailTag::new("kind", "mcp_key_created").expect("a valid tag"),
        ])
    })
}

/// How a failed send answers a request that had to send it: no sender configured is `503`, a
/// failing provider is `502`, and anything else (an address the validation let through) is
/// `500`.
pub fn send_error(err: EmailError) -> ApiError {
    match err {
        EmailError::NotConfigured => ApiError::service_unavailable(err),
        EmailError::Unavailable | EmailError::Rejected { .. } => ApiError::upstream_failed(err),
        EmailError::InvalidAddress | EmailError::InvalidHeader => ApiError::internal(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINK: &str = "https://ats.example.com/auth/accept-invitation#token=SECRET";

    #[test]
    fn the_invitation_names_the_organization_and_carries_the_link() {
        let id = InvitationId::new();
        let issuance_id = Uuid::new_v4();
        let sent_at: Timestamp = "2026-12-01T10:00:00Z".parse().unwrap();
        let email = invitation(&Invitation {
            id,
            to: "ana@example.com",
            organization_name: "Acme",
            inviter_name: Some("Owner Name"),
            link: LINK,
            sent_at,
            expires_at: "2026-12-08T10:00:00Z".parse().unwrap(),
            issuance_id,
        })
        .unwrap();
        assert_eq!(email.subject(), "Join Acme on Veytor");
        assert!(email.text_body().contains(LINK));
        assert!(
            email
                .text_body()
                .contains("Owner Name invited you to join Acme")
        );
        assert!(email.text_body().contains("2026-12-08 10:00"));
        assert_eq!(
            email.idempotency_key().as_str(),
            format!("invitation.{id}.{}.{issuance_id}", sent_at.as_microsecond())
        );
        // The key is logged: it never holds the token or the address.
        assert!(!email.idempotency_key().as_str().contains("SECRET"));
        assert!(!email.idempotency_key().as_str().contains("ana"));
    }

    #[test]
    fn a_key_invitation_names_the_organization_and_no_person() {
        let issuance_id = Uuid::new_v4();
        let build = |issuance_id| {
            invitation(&Invitation {
                id: InvitationId::new(),
                to: "ana@example.com",
                organization_name: "Acme",
                inviter_name: None,
                link: LINK,
                sent_at: "2026-12-01T10:00:00Z".parse().unwrap(),
                expires_at: "2026-12-08T10:00:00Z".parse().unwrap(),
                issuance_id,
            })
            .unwrap()
        };
        let email = build(issuance_id);
        assert_eq!(email.subject(), "You are invited to join Acme on Veytor");
        assert!(
            email
                .text_body()
                .contains("You are invited to join Acme on Veytor.")
        );
        assert_ne!(
            build(Uuid::new_v4()).idempotency_key().as_str(),
            email.idempotency_key().as_str()
        );
    }

    #[test]
    fn the_same_issuance_builds_the_same_key() {
        let id = InvitationId::new();
        let issuance_id = Uuid::new_v4();
        let sent_at: Timestamp = "2026-12-01T10:00:00Z".parse().unwrap();
        let build = || {
            invitation(&Invitation {
                id,
                to: "ana@example.com",
                organization_name: "Acme",
                inviter_name: Some("Ana"),
                link: LINK,
                sent_at,
                expires_at: "2026-12-08T10:00:00Z".parse().unwrap(),
                issuance_id,
            })
            .unwrap()
        };
        assert_eq!(
            build().idempotency_key().as_str(),
            build().idempotency_key().as_str()
        );
    }

    #[test]
    fn the_reset_email_carries_the_link_and_a_key_without_personal_data() {
        let user_id = UserId::new();
        let email = password_reset(&PasswordReset {
            user_id,
            to: "ana@example.com",
            display_name: "Ana",
            organization_name: "Acme",
            link: "https://ats.example.com/auth/reset-password#token=SECRET",
            sent_at: "2026-12-01T10:00:00Z".parse().unwrap(),
            issuance_id: Uuid::new_v4(),
        })
        .unwrap();
        assert!(email.text_body().contains("#token=SECRET"));
        assert!(
            email
                .idempotency_key()
                .as_str()
                .starts_with("password-reset.")
        );
        assert!(!email.idempotency_key().as_str().contains("SECRET"));
    }

    #[test]
    fn send_errors_map_to_their_problem_types() {
        assert_eq!(send_error(EmailError::NotConfigured).status(), 503);
        assert_eq!(send_error(EmailError::Unavailable).status(), 502);
        assert_eq!(
            send_error(EmailError::Rejected { permanent: true }).status(),
            502
        );
        assert_eq!(send_error(EmailError::InvalidAddress).status(), 500);
    }
}
