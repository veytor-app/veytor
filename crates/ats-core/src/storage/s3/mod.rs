//! [`S3ObjectStore`]: one implementation for AWS S3, Cloudflare R2, MinIO, and SeaweedFS.
//!
//! Requests go through the workspace `reqwest` (rustls with the operating system's roots, no
//! redirects) and are signed with [`sigv4`]. Choices that keep the rules of spec §5.5:
//!
//! - **No overwrite, race-safe.** `put` is a conditional write (`If-None-Match: *`): when two
//!   writers race on one key, the server lets exactly one of them create it and answers `412`
//!   to the other, which becomes [`StorageError::AlreadyExists`].
//! - **Metadata.** The canonical media type is the object's `Content-Type`, and the SHA-256
//!   is stored as `x-amz-meta-sha256`, so `head` needs one request.
//! - **Signed URLs** are presigned `GET`s that force the canonical `Content-Type` and
//!   `Content-Disposition: attachment` through the `response-content-*` parameters. Their
//!   validity window comes from the store's [`Clock`]. Every other request is signed with the
//!   wall clock, because S3 refuses a request signed more than 15 minutes off.
//! - **Hard delete** lists every version and delete marker of the key and deletes each one by
//!   version ID, then checks that none is left.

mod multipart;
mod sigv4;
mod xml;

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use reqwest::header::{CONTENT_LENGTH, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use reqwest::{Method, StatusCode, Url};

use super::{
    ATTACHMENT, BackendFailure, BoxFuture, ContentKind, ErasureReceipt, ObjectContent, ObjectKey,
    ObjectStore, SignedUrl, StorageError, StoredObject, check_ttl, sha256_hex, validate,
};
use crate::ai::Clock;
use crate::secret::Secret;
use sigv4::Signer;

/// The metadata header that carries the SHA-256 of the content.
const SHA256_HEADER: &str = "x-amz-meta-sha256";
/// How long one S3 request may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// How many list-and-delete rounds `delete_permanently` makes before it gives up.
const MAX_ERASE_ROUNDS: usize = 5;

/// Where the bucket is and how to sign for it.
#[derive(Clone, PartialEq, Eq)]
pub struct S3Settings {
    /// `S3_ENDPOINT`: an `http` or `https` base URL, without a trailing slash.
    pub endpoint: String,
    /// `S3_REGION`.
    pub region: String,
    /// `S3_BUCKET`.
    pub bucket: String,
    /// `AWS_ACCESS_KEY_ID`.
    pub access_key_id: Secret<String>,
    /// `AWS_SECRET_ACCESS_KEY`.
    pub secret_access_key: Secret<String>,
    /// `S3_FORCE_PATH_STYLE`, default `true`: `<endpoint>/<bucket>/<key>`. When `false`,
    /// `<bucket>.<endpoint host>/<key>`.
    pub force_path_style: bool,
}

/// Shows neither the endpoint nor the bucket, nor the credentials: `Debug` output can end up
/// in a log.
impl fmt::Debug for S3Settings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("S3Settings")
            .field("endpoint", &"[endpoint]")
            .field("region", &self.region)
            .field("bucket", &"[bucket]")
            .field("access_key_id", &self.access_key_id)
            .field("secret_access_key", &self.secret_access_key)
            .field("force_path_style", &self.force_path_style)
            .finish()
    }
}

fn unreachable(_: reqwest::Error) -> StorageError {
    StorageError::Backend(BackendFailure::Unreachable)
}

fn invalid_response() -> StorageError {
    StorageError::Backend(BackendFailure::InvalidResponse)
}

fn unexpected(status: StatusCode) -> StorageError {
    StorageError::Backend(BackendFailure::Status(status.as_u16()))
}

/// One S3 response, fully read.
pub(crate) struct S3Response {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

/// Signed requests against one bucket.
pub(crate) struct S3Client {
    http: reqwest::Client,
    settings: S3Settings,
    /// The origin requests go to: the endpoint, or `<bucket>.<host>` without path style.
    origin: Url,
    /// The path before the key: `<endpoint path>/<bucket>` with path style, else the endpoint
    /// path. Already encoded.
    bucket_path: String,
}

impl fmt::Debug for S3Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("S3Client")
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

impl S3Client {
    pub fn new(settings: S3Settings) -> Result<Self, StorageError> {
        let configuration = StorageError::Backend(BackendFailure::Configuration);
        let mut origin = Url::parse(&settings.endpoint).map_err(|_| configuration)?;
        let endpoint_path = origin.path().trim_end_matches('/').to_owned();
        let bucket = sigv4::uri_encode(&settings.bucket, false);
        let bucket_path = if settings.force_path_style {
            format!("{endpoint_path}/{bucket}")
        } else {
            let host = origin.host_str().ok_or(configuration)?;
            let host = format!("{}.{host}", settings.bucket);
            origin.set_host(Some(&host)).map_err(|_| configuration)?;
            endpoint_path
        };
        origin.set_path("");
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|_| configuration)?;
        Ok(Self {
            http,
            settings,
            origin,
            bucket_path,
        })
    }

    /// The `host` header value: host, plus the port when it is not the scheme's default.
    fn host(&self) -> String {
        let host = self.origin.host_str().unwrap_or_default();
        match self.origin.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_owned(),
        }
    }

    /// The encoded path of a key, or of the bucket itself (`None`).
    fn path(&self, key: Option<&str>) -> String {
        match key {
            Some(key) => format!("{}/{}", self.bucket_path, sigv4::uri_encode(key, true)),
            None if self.bucket_path.is_empty() => "/".to_owned(),
            None => self.bucket_path.clone(),
        }
    }

    fn url(&self, path: &str, query: &str) -> Result<Url, StorageError> {
        let origin = self.origin.as_str().trim_end_matches('/');
        let url = if query.is_empty() {
            format!("{origin}{path}")
        } else {
            format!("{origin}{path}?{query}")
        };
        Url::parse(&url).map_err(|_| StorageError::Backend(BackendFailure::Configuration))
    }

    fn signer(&self, time: Timestamp) -> Signer<'_> {
        Signer {
            access_key_id: self.settings.access_key_id.expose(),
            secret_access_key: self.settings.secret_access_key.expose(),
            region: &self.settings.region,
            time,
        }
    }

    /// Sends one signed request and reads the whole response.
    pub async fn send(
        &self,
        method: Method,
        key: Option<&str>,
        query: &[(&str, &str)],
        headers: &[(&'static str, String)],
        body: Vec<u8>,
    ) -> Result<S3Response, StorageError> {
        self.send_bounded(method, key, query, headers, body, u64::MAX)
            .await
    }

    async fn send_bounded(
        &self,
        method: Method,
        key: Option<&str>,
        query: &[(&str, &str)],
        headers: &[(&'static str, String)],
        body: Vec<u8>,
        limit: u64,
    ) -> Result<S3Response, StorageError> {
        let mut response = self.request(method, key, query, headers, body).await?;
        let status = response.status();
        let headers = response.headers().clone();
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(unreachable)? {
            if (body.len() as u64).saturating_add(chunk.len() as u64) > limit {
                return Err(StorageError::TooLarge { limit });
            }
            body.extend_from_slice(&chunk);
        }
        Ok(S3Response {
            status,
            headers,
            body,
        })
    }

    async fn request(
        &self,
        method: Method,
        key: Option<&str>,
        query: &[(&str, &str)],
        headers: &[(&'static str, String)],
        body: Vec<u8>,
    ) -> Result<reqwest::Response, StorageError> {
        let path = self.path(key);
        let query = sigv4::canonical_query(query);
        let url = self.url(&path, &query)?;
        let signer = self.signer(Timestamp::now());
        let payload_hash = sigv4::payload_hash(&body);
        let date = signer.date_header();
        let host = self.host();
        let mut signed: Vec<(&str, &str)> = vec![
            ("host", &host),
            ("x-amz-content-sha256", &payload_hash),
            ("x-amz-date", &date),
        ];
        signed.extend(headers.iter().map(|(name, value)| (*name, value.as_str())));
        let authorization =
            signer.authorization(method.as_str(), &path, &query, &signed, &payload_hash);

        let mut request = self
            .http
            .request(method, url)
            .header("x-amz-content-sha256", &payload_hash)
            .header("x-amz-date", &date)
            .header("authorization", authorization);
        for (name, value) in headers {
            request = request.header(HeaderName::from_static(name), value);
        }
        request.body(body).send().await.map_err(unreachable)
    }

    /// A presigned `GET` for `key`, valid for `ttl_secs` from `now`.
    fn presigned_get(
        &self,
        key: &str,
        now: Timestamp,
        ttl_secs: u64,
        extra: &[(&str, &str)],
    ) -> Result<String, StorageError> {
        let path = self.path(Some(key));
        let query = self
            .signer(now)
            .presigned_query(&path, &self.host(), ttl_secs, extra);
        Ok(self.url(&path, &query)?.to_string())
    }

    /// Every version and delete marker of exactly `key`, across all pages. `Ok(None)` when
    /// the backend does not implement version listing (`501`).
    pub async fn versions_of(
        &self,
        prefix: &str,
        exact: bool,
    ) -> Result<Option<Vec<xml::VersionEntry>>, StorageError> {
        let mut entries = Vec::new();
        let mut marker: Option<(String, String)> = None;
        loop {
            let mut query = vec![("versions", ""), ("prefix", prefix)];
            if let Some((key_marker, version_marker)) = &marker {
                query.push(("key-marker", key_marker));
                if !version_marker.is_empty() {
                    query.push(("version-id-marker", version_marker));
                }
            }
            let response = self
                .send(Method::GET, None, &query, &[], Vec::new())
                .await?;
            if response.status == StatusCode::NOT_IMPLEMENTED {
                return Ok(None);
            }
            if response.status != StatusCode::OK {
                return Err(unexpected(response.status));
            }
            let text = std::str::from_utf8(&response.body).map_err(|_| invalid_response())?;
            let page = xml::parse_version_page(text).ok_or_else(invalid_response)?;
            let past_key = exact && page.entries.iter().any(|e| e.key != prefix);
            entries.extend(
                page.entries
                    .into_iter()
                    .filter(|entry| !exact || entry.key == prefix),
            );
            // Listing is sorted by key, and the key itself sorts before every longer key that
            // starts with it: once another key shows up, there is nothing more to find.
            match page.next {
                Some(next) if !past_key && marker.as_ref() != Some(&next) => marker = Some(next),
                _ => return Ok(Some(entries)),
            }
        }
    }

    /// Deletes one version (or delete marker). A missing one is not an error.
    pub async fn delete_version(&self, key: &str, version_id: &str) -> Result<(), StorageError> {
        let response = self
            .send(
                Method::DELETE,
                Some(key),
                &[("versionId", version_id)],
                &[],
                Vec::new(),
            )
            .await?;
        match response.status {
            StatusCode::OK | StatusCode::NO_CONTENT | StatusCode::NOT_FOUND => Ok(()),
            status => Err(unexpected(status)),
        }
    }

    /// `HEAD` on the bucket.
    pub async fn bucket_status(&self) -> Result<StatusCode, StorageError> {
        Ok(self
            .send(Method::HEAD, None, &[], &[], Vec::new())
            .await?
            .status)
    }
}

/// Reads `Content-Type`, `Content-Length`, and the SHA-256 metadata of a `HEAD` or `GET`.
fn describe(key: &ObjectKey, headers: &HeaderMap) -> Result<StoredObject, StorageError> {
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|v: &HeaderValue| v.to_str().ok())
    };
    let content_kind = header(CONTENT_TYPE.as_str())
        .and_then(ContentKind::from_media_type)
        .ok_or_else(invalid_response)?;
    let size_bytes = header(CONTENT_LENGTH.as_str())
        .and_then(|v| v.parse().ok())
        .ok_or_else(invalid_response)?;
    let sha256 = header(SHA256_HEADER)
        .filter(|v| v.len() == 64 && v.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .ok_or_else(invalid_response)?
        .to_owned();
    Ok(StoredObject {
        key: key.clone(),
        content_kind,
        size_bytes,
        sha256,
    })
}

/// Objects in one S3 bucket.
pub struct S3ObjectStore {
    client: Arc<S3Client>,
    max_object_bytes: u64,
    clock: Arc<dyn Clock>,
}

impl fmt::Debug for S3ObjectStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("S3ObjectStore")
            .field("client", &self.client)
            .field("max_object_bytes", &self.max_object_bytes)
            .finish_non_exhaustive()
    }
}

impl S3ObjectStore {
    /// Builds the HTTP client. Opens no connection.
    pub fn new(
        settings: S3Settings,
        max_object_bytes: u64,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, StorageError> {
        Ok(Self {
            client: Arc::new(S3Client::new(settings)?),
            max_object_bytes,
            clock,
        })
    }

    async fn erase(&self, key: &ObjectKey) -> Result<usize, StorageError> {
        let mut erased = 0;
        for _ in 0..MAX_ERASE_ROUNDS {
            let Some(versions) = self.client.versions_of(key.as_str(), true).await? else {
                // No version listing (an unversioned backend): one plain delete removes it.
                let response = self
                    .client
                    .send(Method::DELETE, Some(key.as_str()), &[], &[], Vec::new())
                    .await?;
                return match response.status {
                    StatusCode::OK | StatusCode::NO_CONTENT | StatusCode::NOT_FOUND => Ok(1),
                    status => Err(unexpected(status)),
                };
            };
            if versions.is_empty() {
                return Ok(erased);
            }
            for version in &versions {
                self.client
                    .delete_version(key.as_str(), &version.version_id)
                    .await?;
            }
            erased += versions.len();
        }
        Err(StorageError::Backend(BackendFailure::InvalidResponse))
    }
}

impl ObjectStore for S3ObjectStore {
    fn put<'a>(
        &'a self,
        key: &'a ObjectKey,
        bytes: &'a [u8],
        declared: ContentKind,
    ) -> BoxFuture<'a, Result<StoredObject, StorageError>> {
        Box::pin(async move {
            if let Err(err) = validate(bytes, declared, self.max_object_bytes) {
                tracing::info!(key = %key, outcome = err.kind(), "object rejected");
                return Err(err);
            }
            let sha256 = sha256_hex(bytes);
            let response = self
                .client
                .send(
                    Method::PUT,
                    Some(key.as_str()),
                    &[],
                    &[
                        ("content-type", declared.media_type().to_owned()),
                        ("if-none-match", "*".to_owned()),
                        (SHA256_HEADER, sha256.clone()),
                    ],
                    bytes.to_vec(),
                )
                .await?;
            match response.status {
                StatusCode::OK => {
                    tracing::info!(
                        key = %key,
                        kind = declared.as_str(),
                        size_bytes = bytes.len() as u64,
                        "object stored"
                    );
                    Ok(StoredObject {
                        key: key.clone(),
                        content_kind: declared,
                        size_bytes: bytes.len() as u64,
                        sha256,
                    })
                }
                StatusCode::PRECONDITION_FAILED => {
                    tracing::info!(key = %key, outcome = "already_exists", "object rejected");
                    Err(StorageError::AlreadyExists)
                }
                status => {
                    tracing::warn!(key = %key, status = status.as_u16(), "put failed");
                    Err(unexpected(status))
                }
            }
        })
    }

    fn put_stream<'a>(
        &'a self,
        key: &'a ObjectKey,
        kind: ContentKind,
        limit: u64,
        stream: super::ObjectStream<'a>,
    ) -> BoxFuture<'a, Result<StoredObject, StorageError>> {
        Box::pin(multipart::put(
            self.client.clone(),
            key,
            kind,
            limit,
            stream,
        ))
    }

    fn get_range<'a>(
        &'a self,
        key: &'a ObjectKey,
        first: u64,
        last: u64,
    ) -> BoxFuture<'a, Result<Vec<u8>, crate::storage::RangeError>> {
        Box::pin(async move {
            let end = super::streaming::range_end(first, last)?;
            let mut response = self
                .client
                .request(
                    Method::GET,
                    Some(key.as_str()),
                    &[],
                    &[("range", format!("bytes={first}-{end}"))],
                    Vec::new(),
                )
                .await?;
            match response.status() {
                StatusCode::PARTIAL_CONTENT => {}
                StatusCode::NOT_FOUND => return Err(StorageError::NotFound.into()),
                StatusCode::RANGE_NOT_SATISFIABLE => {
                    return Err(crate::storage::RangeError::Unsatisfiable);
                }
                status => return Err(unexpected(status).into()),
            }
            let range = response
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("bytes "))
                .ok_or_else(invalid_response)?;
            let (interval, total) = range.split_once('/').ok_or_else(invalid_response)?;
            let total = total.parse::<u64>().map_err(|_| invalid_response())?;
            if first >= total {
                return Err(invalid_response().into());
            }
            let last = end.min(total - 1);
            if interval != format!("{first}-{last}") {
                return Err(invalid_response().into());
            }
            let len = (last - first + 1) as usize;
            let mut bytes = Vec::with_capacity(len);
            while let Some(chunk) = response.chunk().await.map_err(unreachable)? {
                if chunk.len() > len - bytes.len() {
                    return Err(invalid_response().into());
                }
                bytes.extend_from_slice(&chunk);
            }
            if bytes.len() != len {
                return Err(invalid_response().into());
            }
            Ok(bytes)
        })
    }

    fn get<'a>(&'a self, key: &'a ObjectKey) -> BoxFuture<'a, Result<ObjectContent, StorageError>> {
        self.get_bounded(key, u64::MAX)
    }

    fn get_bounded<'a>(
        &'a self,
        key: &'a ObjectKey,
        limit: u64,
    ) -> BoxFuture<'a, Result<ObjectContent, StorageError>> {
        Box::pin(async move {
            let response = self
                .client
                .send_bounded(Method::GET, Some(key.as_str()), &[], &[], Vec::new(), limit)
                .await?;
            match response.status {
                StatusCode::OK => {
                    let object = describe(key, &response.headers)?;
                    if object.size_bytes != response.body.len() as u64 {
                        return Err(invalid_response());
                    }
                    Ok(ObjectContent {
                        object,
                        bytes: response.body,
                    })
                }
                StatusCode::NOT_FOUND => Err(StorageError::NotFound),
                status => Err(unexpected(status)),
            }
        })
    }

    fn head<'a>(&'a self, key: &'a ObjectKey) -> BoxFuture<'a, Result<StoredObject, StorageError>> {
        Box::pin(async move {
            let response = self
                .client
                .send(Method::HEAD, Some(key.as_str()), &[], &[], Vec::new())
                .await?;
            match response.status {
                StatusCode::OK => describe(key, &response.headers),
                StatusCode::NOT_FOUND => Err(StorageError::NotFound),
                status => Err(unexpected(status)),
            }
        })
    }

    fn signed_download_url<'a>(
        &'a self,
        key: &'a ObjectKey,
        ttl: Duration,
    ) -> BoxFuture<'a, Result<SignedUrl, StorageError>> {
        Box::pin(async move {
            check_ttl(ttl)?;
            let object = self.head(key).await?;
            let now = self.clock.now();
            let ttl_secs = ttl.as_secs();
            let expires_at = now
                .checked_add(jiff::SignedDuration::from_secs(
                    i64::try_from(ttl_secs).map_err(|_| StorageError::InvalidTtl)?,
                ))
                .map_err(|_| StorageError::InvalidTtl)?;
            let url = self.client.presigned_get(
                key.as_str(),
                now,
                ttl_secs,
                &[
                    ("response-content-type", object.content_kind.media_type()),
                    ("response-content-disposition", ATTACHMENT),
                ],
            )?;
            Ok(SignedUrl { url, expires_at })
        })
    }

    fn delete_permanently<'a>(
        &'a self,
        key: &'a ObjectKey,
    ) -> BoxFuture<'a, Result<ErasureReceipt, StorageError>> {
        Box::pin(async move {
            let versions = self.erase(key).await.inspect_err(
                |err| tracing::warn!(key = %key, outcome = err.kind(), "erase failed"),
            )?;
            tracing::info!(key = %key, versions, "object erased");
            Ok(ErasureReceipt {
                key: key.clone(),
                erased_at: self.clock.now(),
            })
        })
    }

    fn check_ready(&self) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            match self.client.bucket_status().await? {
                StatusCode::OK => Ok(()),
                status => Err(unexpected(status)),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(endpoint: &str, force_path_style: bool) -> S3Settings {
        S3Settings {
            endpoint: endpoint.to_owned(),
            region: "us-east-1".to_owned(),
            bucket: "my-bucket".to_owned(),
            access_key_id: Secret::new("AKID".to_owned()),
            secret_access_key: Secret::new("planted-secret".to_owned()),
            force_path_style,
        }
    }

    #[test]
    fn path_style_and_virtual_hosted_urls() {
        let client = S3Client::new(settings("http://127.0.0.1:8333", true)).unwrap();
        assert_eq!(client.host(), "127.0.0.1:8333");
        assert_eq!(client.path(Some("orgs/a/b")), "/my-bucket/orgs/a/b");
        assert_eq!(client.path(None), "/my-bucket");
        assert_eq!(
            client.url(&client.path(Some("a")), "x=1").unwrap().as_str(),
            "http://127.0.0.1:8333/my-bucket/a?x=1"
        );

        let client = S3Client::new(settings("https://s3.example.com", false)).unwrap();
        assert_eq!(client.host(), "my-bucket.s3.example.com");
        assert_eq!(client.path(Some("orgs/a")), "/orgs/a");
        assert_eq!(client.path(None), "/");
        assert_eq!(
            client.url(&client.path(Some("a")), "").unwrap().as_str(),
            "https://my-bucket.s3.example.com/a"
        );
    }

    #[test]
    fn debug_shows_no_endpoint_bucket_or_credential() {
        let store = S3ObjectStore::new(
            settings("http://s3.internal.example:9000", true),
            10,
            Arc::new(crate::ai::SystemClock),
        )
        .unwrap();
        let debug = format!("{store:?}");
        for leak in ["internal.example", "my-bucket", "AKID", "planted-secret"] {
            assert!(!debug.contains(leak), "{leak} in {debug}");
        }
    }
}
