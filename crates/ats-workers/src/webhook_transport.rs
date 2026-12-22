//! The real webhook transport (ADR 0020 B4): resolve once, check every address, connect to a
//! checked one, set up TLS, ask for admission, and only then write the request. It reads no
//! proxy variable, follows no redirect, and never reuses a connection.

use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use ats_core::webhooks::address::{AddressPolicy, is_allowed};
use ats_core::webhooks::transport::{Admission, Attempt, Outcome, SendError, WebhookTransport};
use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::{Method, Request, Response};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::crypto::ring;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{ClientConfig, RootCertStore};

/// The time to reach one of the checked addresses.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// The most of a response body that is read, then discarded.
const MAX_RESPONSE_BYTES: usize = 4096;

pub type Resolved<'a> =
    Pin<Box<dyn Future<Output = std::io::Result<Vec<IpAddr>>> + Send + 'a>>;

/// Name resolution, asked once per attempt.
pub trait Resolver: Send + Sync {
    fn resolve<'a>(&'a self, host: &'a str, port: u16) -> Resolved<'a>;
}

/// The system resolver.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemResolver;

impl Resolver for SystemResolver {
    fn resolve<'a>(&'a self, host: &'a str, port: u16) -> Resolved<'a> {
        Box::pin(async move {
            Ok(tokio::net::lookup_host((host, port))
                .await?
                .map(|address| address.ip())
                .collect())
        })
    }
}

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

/// Ends the connection's driver with the attempt.
struct Driver(JoinHandle<()>);

impl Drop for Driver {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub struct HttpWebhookTransport {
    policy: AddressPolicy,
    resolver: Arc<dyn Resolver>,
    tls: TlsConnector,
}

/// The trusted roots could not be set up.
#[derive(Debug, thiserror::Error)]
#[error("the webhook TLS configuration could not be built")]
pub struct TlsSetupError;

impl HttpWebhookTransport {
    /// Loads the operating system's roots once.
    pub fn new(policy: AddressPolicy) -> Result<Self, TlsSetupError> {
        let mut roots = RootCertStore::empty();
        roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
        let config = ClientConfig::builder_with_provider(Arc::new(ring::default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(|_| TlsSetupError)?
            .with_root_certificates(roots)
            .with_no_client_auth();
        Ok(Self {
            policy,
            resolver: Arc::new(SystemResolver),
            tls: TlsConnector::from(Arc::new(config)),
        })
    }

    pub fn with_resolver(mut self, resolver: Arc<dyn Resolver>) -> Self {
        self.resolver = resolver;
        self
    }

    /// The checked addresses of the attempt's host: all of them, or none.
    async fn addresses(&self, attempt: &Attempt) -> Result<Vec<SocketAddr>, SendError> {
        let host = attempt.target.host();
        let port = attempt.target.port();
        let addresses = match host.parse::<IpAddr>() {
            Ok(address) => vec![address],
            Err(_) => self
                .resolver
                .resolve(host, port)
                .await
                .map_err(|_| SendError::Dns)?,
        };
        if addresses.is_empty() {
            return Err(SendError::Dns);
        }
        if !addresses
            .iter()
            .all(|address| is_allowed(*address, &self.policy))
        {
            return Err(SendError::BlockedAddress);
        }
        Ok(addresses
            .into_iter()
            .map(|address| SocketAddr::new(address, port))
            .collect())
    }

    async fn connect(&self, attempt: &Attempt) -> Result<Box<dyn Stream>, SendError> {
        let addresses = self.addresses(attempt).await?;
        let connected = tokio::time::timeout(CONNECT_TIMEOUT, async {
            for address in addresses {
                if let Ok(stream) = TcpStream::connect(address).await {
                    return Ok(stream);
                }
            }
            Err(SendError::Connect)
        })
        .await
        .map_err(|_| SendError::Timeout)??;
        if !attempt.target.https() {
            return Ok(Box::new(connected));
        }
        let name = ServerName::try_from(attempt.target.host().to_owned())
            .map_err(|_| SendError::Tls)?;
        let stream = self
            .tls
            .connect(name, connected)
            .await
            .map_err(|_| SendError::Tls)?;
        Ok(Box::new(stream))
    }

    /// Up to the head of the response.
    async fn exchange(
        &self,
        attempt: &Attempt,
        admission: &dyn Admission,
    ) -> Result<Option<(Response<Incoming>, Driver)>, SendError> {
        let stream = self.connect(attempt).await?;
        if !admission.admit().await {
            return Ok(None);
        }
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|_| SendError::Connect)?;
        let driver = Driver(tokio::spawn(async move {
            let _ = connection.await;
        }));
        let mut request = Request::builder()
            .method(Method::POST)
            .uri(attempt.target.path_and_query())
            .header("host", attempt.target.authority())
            .header("connection", "close");
        for (name, value) in &attempt.headers {
            request = request.header(*name, value);
        }
        let request = request
            .body(Full::new(Bytes::from(attempt.body.clone())))
            .map_err(|_| SendError::Connect)?;
        let response = sender
            .send_request(request)
            .await
            .map_err(|_| SendError::Connect)?;
        Ok(Some((response, driver)))
    }
}

/// Reads and discards the start of the body, so a receiver sees its answer taken.
async fn drain(mut body: Incoming) {
    let mut read = 0;
    while read < MAX_RESPONSE_BYTES {
        match body.frame().await {
            Some(Ok(frame)) => read += frame.data_ref().map_or(0, Bytes::len),
            _ => break,
        }
    }
}

impl WebhookTransport for HttpWebhookTransport {
    fn send<'a>(
        &'a self,
        attempt: &'a Attempt,
        admission: &'a dyn Admission,
    ) -> Pin<Box<dyn Future<Output = Outcome> + Send + 'a>> {
        Box::pin(async move {
            let deadline = Instant::now() + attempt.budget;
            let exchange = self.exchange(attempt, admission);
            let (response, _driver) = match tokio::time::timeout_at(deadline, exchange).await {
                Err(_) => return Outcome::Failed(SendError::Timeout),
                Ok(Err(error)) => return Outcome::Failed(error),
                Ok(Ok(None)) => return Outcome::NotAdmitted,
                Ok(Ok(Some(answer))) => answer,
            };
            let status = response.status().as_u16();
            let retry_after = response
                .headers()
                .get("retry-after")
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);
            // The status is already the answer: a slow body does not undo it.
            let _ = tokio::time::timeout_at(deadline, drain(response.into_body())).await;
            Outcome::Response {
                status,
                retry_after,
            }
        })
    }
}
