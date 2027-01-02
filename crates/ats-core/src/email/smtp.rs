//! The SMTP sender. TLS is rustls with the `ring` provider and the operating system's root
//! certificates (Board decision D6). Plain-text SMTP ([`SmtpTls::None`]) exists for a local
//! Mailpit only and is refused for any host that is not the loopback interface.

use std::fmt;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use lettre::transport::smtp::Error as SmtpError;
use lettre::transport::smtp::authentication::{Credentials, DEFAULT_MECHANISMS};
use lettre::transport::smtp::client::{AsyncSmtpConnection, Tls, TlsParameters};
use lettre::transport::smtp::commands::{Data, Mail, Rcpt};
use lettre::transport::smtp::extension::ClientId;
use lettre::transport::smtp::response::Severity;
use tokio::time::{Instant, timeout_at};

use crate::ai::{Clock, SystemClock};
use crate::email::mime::{compose, new_boundary};
use crate::email::{
    BoxFuture, EmailError, EmailSender, Mailbox, OutboundEmail, SentEmail, log_send, message_id_for,
};
use crate::secret::Secret;

/// How the connection to the SMTP server is secured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmtpTls {
    /// No TLS. Only for a server on the loopback interface (a local Mailpit).
    None,
    /// Plain connection upgraded with `STARTTLS`; the upgrade is required.
    StartTls,
    /// TLS from the first byte (implicit TLS, usually port 465).
    Tls,
}

impl SmtpTls {
    /// The usual port for the mode.
    pub fn default_port(self) -> u16 {
        match self {
            Self::None => 25,
            Self::StartTls => 587,
            Self::Tls => 465,
        }
    }
}

/// `SMTP_USERNAME` and `SMTP_PASSWORD`. `Debug` shows neither: the username is often an
/// address.
#[derive(Clone, PartialEq, Eq)]
pub struct SmtpCredentials {
    pub username: String,
    pub password: Secret<String>,
}

impl fmt::Debug for SmtpCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SmtpCredentials([REDACTED])")
    }
}

/// Where and how to reach the SMTP server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmtpSettings {
    pub host: String,
    pub port: u16,
    pub tls: SmtpTls,
    pub credentials: Option<SmtpCredentials>,
    /// The maximum time for the SMTP exchange, including connection and TLS setup.
    pub timeout: Duration,
}

/// True for `localhost` and loopback IP addresses.
pub(crate) fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// Sends through an SMTP server, one connection per message.
pub struct SmtpSender {
    host: String,
    port: u16,
    tls: Tls,
    credentials: Option<Credentials>,
    timeout: Duration,
    from: Mailbox,
    clock: Arc<dyn Clock>,
}

impl fmt::Debug for SmtpSender {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SmtpSender").finish_non_exhaustive()
    }
}

impl SmtpSender {
    /// Builds the sender. Opens no connection. [`SmtpTls::None`] with a host that is not the
    /// loopback interface, or a TLS setup that cannot be built, is
    /// [`EmailError::NotConfigured`]. The `Date` header reads the system clock; see
    /// [`SmtpSender::with_clock`].
    pub fn new(settings: &SmtpSettings, from: Mailbox) -> Result<Self, EmailError> {
        let host = settings.host.as_str();
        let tls = match settings.tls {
            SmtpTls::None if !is_loopback_host(host) => return Err(EmailError::NotConfigured),
            SmtpTls::None => Tls::None,
            SmtpTls::StartTls => Tls::Required(tls_parameters(host)?),
            SmtpTls::Tls => Tls::Wrapper(tls_parameters(host)?),
        };
        let credentials = settings.credentials.as_ref().map(|credentials| {
            Credentials::new(
                credentials.username.clone(),
                credentials.password.expose().clone(),
            )
        });
        Ok(Self {
            host: settings.host.clone(),
            port: settings.port,
            tls,
            credentials,
            timeout: settings.timeout,
            from,
            clock: Arc::new(SystemClock),
        })
    }

    /// The clock the `Date` header is read from.
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    async fn connect(&self) -> Result<AsyncSmtpConnection, SmtpError> {
        let hello = ClientId::Domain(self.from.domain().to_owned());
        let implicit_tls = match &self.tls {
            Tls::Wrapper(parameters) => Some(parameters.clone()),
            _ => None,
        };
        let mut connection = AsyncSmtpConnection::connect_tokio1(
            (self.host.as_str(), self.port),
            Some(self.timeout),
            &hello,
            implicit_tls,
            None,
        )
        .await?;
        if let Tls::Required(parameters) = &self.tls {
            connection.starttls(parameters.clone(), &hello).await?;
        }
        if let Some(credentials) = &self.credentials {
            connection.auth(DEFAULT_MECHANISMS, credentials).await?;
        }
        Ok(connection)
    }

    async fn deliver(&self, email: &OutboundEmail, message_id: &str) -> Result<(), EmailError> {
        let message = compose(
            &self.from,
            email,
            message_id,
            email.frozen_date.unwrap_or_else(|| self.clock.now()),
            &new_boundary(),
        )?;
        let deadline = Instant::now()
            .checked_add(self.timeout)
            .ok_or(EmailError::NotConfigured)?;
        let not_submitted = EmailError::Rejected {
            permanent: false,
            cause: crate::email::RejectionCause::Other,
        };
        let envelope = async {
            let mut connection = self
                .connect()
                .await
                .map_err(|e| map_smtp_error(&e, not_submitted))?;
            // The validated envelope is ASCII and MIME composition encodes all non-ASCII
            // content, so neither SMTPUTF8 nor 8BITMIME is needed.
            connection
                .command(Mail::new(message.envelope.from().cloned(), vec![]))
                .await
                .map_err(|e| map_smtp_error(&e, not_submitted))?;
            for recipient in message.envelope.to() {
                if let Err(error) = connection
                    .command(Rcpt::new(recipient.clone(), vec![]))
                    .await
                {
                    return Err(recipient_error(&error));
                }
            }
            let data = connection
                .command(Data)
                .await
                .map_err(|e| map_smtp_error(&e, not_submitted))?;
            Ok::<_, EmailError>((connection, data))
        };
        let (mut connection, data) = timeout_at(deadline, envelope)
            .await
            .map_err(|_| not_submitted)??;
        if !data.has_code(354) {
            return Err(not_submitted);
        }

        let response = timeout_at(deadline, connection.message(&message.bytes))
            .await
            .map_err(|_| EmailError::Unavailable)?
            .map_err(|error| map_smtp_error(&error, EmailError::Unavailable))?;
        if response.code().severity != Severity::PositiveCompletion {
            return Err(EmailError::Unavailable);
        }
        // The positive reply is the acceptance. Closing the connection needs no QUIT reply.
        Ok(())
    }
}

impl EmailSender for SmtpSender {
    fn send(&self, email: OutboundEmail) -> BoxFuture<'_, Result<SentEmail, EmailError>> {
        Box::pin(async move {
            let message_id = message_id_for(&email, &self.from);
            let result = self.deliver(&email, &message_id).await.map(|()| SentEmail {
                message_id: message_id.clone(),
            });
            log_send("smtp", &message_id, &email, &result);
            result
        })
    }
}

/// rustls with the operating system's roots, verifying the certificate against `host`.
fn tls_parameters(host: &str) -> Result<TlsParameters, EmailError> {
    TlsParameters::new(host.to_owned()).map_err(|_| EmailError::NotConfigured)
}

/// Whether a permanent reply to `RCPT TO` says that the recipient's address is bad. Only the
/// RFC 2034 status token at the start of the reply text is read: the rest is provider text,
/// which may hold the address.
fn rejection_cause(reply: &str) -> crate::email::RejectionCause {
    use crate::email::RejectionCause;
    match permanent_status(reply) {
        // 5.1.7 and 5.1.8 are about the sender's address.
        Some((1, 1 | 2 | 3 | 6 | 10)) => RejectionCause::Recipient,
        _ => RejectionCause::Other,
    }
}

/// The subject and detail of a leading `5.subject.detail` token (RFC 3463), each one to three
/// digits without a leading zero. The class must agree with the 5xx reply code.
fn permanent_status(reply: &str) -> Option<(u16, u16)> {
    let token = reply.split(' ').next()?;
    let (subject, detail) = token.strip_prefix("5.")?.split_once('.')?;
    let number = |part: &str| {
        let canonical = (1..=3).contains(&part.len())
            && part.bytes().all(|byte| byte.is_ascii_digit())
            && (part.len() == 1 || !part.starts_with('0'));
        canonical.then(|| part.parse().ok()).flatten()
    };
    Some((number(subject)?, number(detail)?))
}

/// Lettre exposes the reply code and keeps the reply text as the error's source.
fn recipient_error(error: &SmtpError) -> EmailError {
    let rejection = map_smtp_error(
        error,
        EmailError::Rejected {
            permanent: false,
            cause: crate::email::RejectionCause::Other,
        },
    );
    match rejection {
        EmailError::Rejected {
            permanent: true, ..
        } => EmailError::Rejected {
            permanent: true,
            cause: std::error::Error::source(error)
                .map_or(crate::email::RejectionCause::Other, |reply| {
                    rejection_cause(&reply.to_string())
                }),
        },
        other => other,
    }
}

fn map_smtp_error(err: &SmtpError, without_reply: EmailError) -> EmailError {
    let code = err.status().map(|code| code.to_string());
    match code.as_deref() {
        Some("530" | "534" | "535" | "538") => EmailError::NotConfigured,
        Some(_) if err.is_permanent() => EmailError::Rejected {
            permanent: true,
            cause: crate::email::RejectionCause::Other,
        },
        Some(_) if err.is_transient() => EmailError::Rejected {
            permanent: false,
            cause: crate::email::RejectionCause::Other,
        },
        _ => without_reply,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::email::RejectionCause::{Other, Recipient};

    proptest::proptest! {
        #[test]
        fn only_the_five_recipient_address_details_are_hard_bounces(
            subject in 0u16..=999,
            detail in 0u16..=999,
            text in ".{0,40}",
        ) {
            let expected = if subject == 1 && [1, 2, 3, 6, 10].contains(&detail) {
                Recipient
            } else {
                Other
            };
            assert_eq!(rejection_cause(&format!("5.{subject}.{detail} {text}")), expected);
            assert_eq!(rejection_cause(&format!("4.{subject}.{detail} {text}")), Other);
        }

        #[test]
        fn any_reply_text_is_classified_without_a_panic(reply in ".*") {
            let _ = rejection_cause(&reply);
        }
    }

    #[test]
    fn a_status_token_must_lead_the_reply_and_be_well_formed() {
        assert_eq!(rejection_cause("5.1.1"), Recipient);
        assert_eq!(rejection_cause("5.1.10 Null MX"), Recipient);
        for reply in [
            "",
            " 5.1.1 leading space",
            "User unknown 5.1.1",
            "<ada@example.org>: 5.1.1",
            "#5.1.1 Unknown",
            "5.1.1: Unknown",
            "5.1.1\tUnknown",
            "5.1",
            "5.1.",
            "5..1",
            "5.1.1.1",
            "5.01.1",
            "5.1.01",
            "5.1.0001",
            "5.1.+1",
            "05.1.1",
            "5.1.\u{661}",
            // A class that differs from the 5xx reply code.
            "2.1.1",
            "4.1.1",
            "5.1.7 Bad sender address",
            "5.1.8 Bad sender domain",
        ] {
            assert_eq!(rejection_cause(reply), Other, "{reply:?}");
        }
    }

    fn settings(host: &str, tls: SmtpTls) -> SmtpSettings {
        SmtpSettings {
            host: host.to_owned(),
            port: 2525,
            tls,
            credentials: None,
            timeout: Duration::from_secs(5),
        }
    }

    fn from() -> Mailbox {
        Mailbox::new("no-reply@veytor.test").unwrap()
    }

    #[test]
    fn plain_text_smtp_is_only_for_the_loopback_interface() {
        for host in ["127.0.0.1", "localhost", "::1", "[::1]", "127.0.0.2"] {
            assert!(
                SmtpSender::new(&settings(host, SmtpTls::None), from()).is_ok(),
                "{host}"
            );
        }
        for host in [
            "mail.example.com",
            "10.0.0.5",
            "0.0.0.0",
            "localhost.example.com",
        ] {
            assert_eq!(
                SmtpSender::new(&settings(host, SmtpTls::None), from()).unwrap_err(),
                EmailError::NotConfigured,
                "{host}"
            );
        }
        for tls in [SmtpTls::StartTls, SmtpTls::Tls] {
            assert!(SmtpSender::new(&settings("mail.example.com", tls), from()).is_ok());
        }
    }

    #[test]
    fn smtp_credentials_are_redacted() {
        let credentials = SmtpCredentials {
            username: "ana@example.com".to_owned(),
            password: Secret::new("hunter2".to_owned()),
        };
        let debug = format!("{credentials:?}");
        assert!(
            !debug.contains("ana@") && !debug.contains("hunter2"),
            "{debug}"
        );
    }
}
