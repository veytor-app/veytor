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
use lettre::transport::smtp::extension::ClientId;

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
    /// The limit for connecting and for each SMTP command.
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
            self.clock.now(),
            &new_boundary(),
        )?;
        let mut connection = self
            .connect()
            .await
            .map_err(|err| map_smtp_error(&err, EmailError::Rejected { permanent: false }))?;
        connection
            .send(&message.envelope, &message.bytes)
            .await
            .map_err(|err| map_smtp_error(&err, EmailError::Unavailable))?;
        connection.abort().await;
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

/// Authentication failures indicate a configuration problem. A reply can confirm rejection.
/// A failure without a reply is retryable during setup and uncertain during submission.
fn map_smtp_error(err: &SmtpError, without_reply: EmailError) -> EmailError {
    let code = err.status().map(|code| code.to_string());
    match code.as_deref() {
        Some("530" | "534" | "535" | "538") => EmailError::NotConfigured,
        Some(_) if err.is_permanent() => EmailError::Rejected { permanent: true },
        Some(_) if err.is_transient() => EmailError::Rejected { permanent: false },
        _ => without_reply,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
