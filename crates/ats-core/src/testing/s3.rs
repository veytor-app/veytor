//! The S3 test bucket.
//!
//! Tests use exactly the bucket in `S3_BUCKET`, on the loopback endpoint in `S3_ENDPOINT`, and
//! never any other bucket. Each test takes an [`S3TestPrefix`]: a fresh organization ID, so
//! every key it creates lives under its own `orgs/<id>/` prefix.
//!
//! Every new prefix creates the bucket, if it is missing, and enables versioning. Each prefix
//! erases every version and delete marker under itself when it is dropped, also while a failed
//! assertion unwinds, and nothing else: with one process per test, many processes share the
//! bucket, and no process can tell whether another one still has a live prefix in it. So no
//! prefix ever deletes the bucket or touches a key outside its own prefix; the bucket stays,
//! empty once every test has finished.

use reqwest::{Method, StatusCode, Url};
use uuid::Uuid;

use crate::config::parse_base_url;
use crate::secret::Secret;
use crate::storage::{ObjectKey, S3Client, S3Settings, StorageError};

const VERSIONING_ENABLED: &str = "<VersioningConfiguration \
     xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><Status>Enabled</Status>\
     </VersioningConfiguration>";

fn required(name: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| {
            panic!(
                "{name} is not set: the S3 storage tests need the loopback S3 test server \
                 (S3_ENDPOINT, S3_REGION, S3_BUCKET, AWS_ACCESS_KEY_ID, AWS_SECRET_ACCESS_KEY)"
            )
        })
}

/// The test S3 settings from the environment. Panics, naming the variable, when one is
/// missing, and when the endpoint is not a loopback address: no test talks to a real bucket.
pub fn settings_from_env() -> S3Settings {
    let endpoint = parse_base_url(required("S3_ENDPOINT").trim(), "S3_ENDPOINT")
        .unwrap_or_else(|err| panic!("{err}"));
    let host = Url::parse(&endpoint)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_default();
    assert!(
        matches!(host.as_str(), "127.0.0.1" | "localhost" | "[::1]"),
        "S3_ENDPOINT must be a loopback address: the tests never use a real bucket"
    );
    S3Settings {
        endpoint,
        region: required("S3_REGION").trim().to_owned(),
        bucket: required("S3_BUCKET").trim().to_owned(),
        access_key_id: Secret::new(required("AWS_ACCESS_KEY_ID")),
        secret_access_key: Secret::new(required("AWS_SECRET_ACCESS_KEY")),
        force_path_style: true,
    }
}

/// One test's slice of the test bucket. See the module documentation.
pub struct S3TestPrefix {
    settings: S3Settings,
    organization_id: Uuid,
}

impl S3TestPrefix {
    /// Takes a fresh prefix, creating the bucket (with versioning) if it is missing.
    pub fn new() -> Self {
        let settings = settings_from_env();
        let setup = settings.clone();
        run_blocking(async move { create_bucket(&setup).await })
            .expect("create the S3 test bucket with versioning");
        Self {
            settings,
            organization_id: Uuid::new_v4(),
        }
    }

    /// The settings of the test bucket.
    pub fn settings(&self) -> S3Settings {
        self.settings.clone()
    }

    /// The organization every key of this prefix belongs to.
    pub fn organization_id(&self) -> Uuid {
        self.organization_id
    }

    /// `orgs/<organization_id>/<namespace>/<id>`.
    pub fn key(&self, namespace: &str, id: &str) -> ObjectKey {
        ObjectKey::for_organization(self.organization_id, namespace, id).expect("valid test key")
    }

    /// The `/`-terminated prefix every key of this test starts with.
    pub fn prefix(&self) -> String {
        format!("orgs/{}/", self.organization_id.hyphenated())
    }

    /// Every version and delete marker under this prefix, as `(key, version_id)`.
    pub async fn versions(&self) -> Vec<(String, String)> {
        self.versions_under(&self.prefix()).await
    }

    /// Every version and delete marker under any prefix of the test bucket.
    pub async fn versions_under(&self, prefix: &str) -> Vec<(String, String)> {
        list_versions(&self.settings, prefix)
            .await
            .expect("list the versions in the test bucket")
    }

    /// Check for incomplete uploads under this test's organization only.
    pub async fn has_open_uploads(&self) -> bool {
        let response = self
            .client()
            .send(
                Method::GET,
                None,
                &[("uploads", ""), ("prefix", &self.prefix())],
                &[],
                Vec::new(),
            )
            .await
            .expect("list multipart uploads");
        assert_eq!(response.status, StatusCode::OK);
        let xml = std::str::from_utf8(&response.body).expect("multipart listing");
        assert!(xml.contains("<ListMultipartUploadsResult"));
        xml.contains("<Upload>")
    }

    /// A plain, unconditional `PUT` that bypasses the store: on the versioned test bucket it
    /// adds a version. Returns the HTTP status.
    pub async fn put_raw(&self, key: &ObjectKey, bytes: &[u8]) -> u16 {
        self.client()
            .send(Method::PUT, Some(key.as_str()), &[], &[], bytes.to_vec())
            .await
            .expect("raw PUT")
            .status
            .as_u16()
    }

    /// A plain `DELETE` without a version ID: on the versioned test bucket it adds a delete
    /// marker and keeps every version. Returns the HTTP status.
    pub async fn delete_raw(&self, key: &ObjectKey) -> u16 {
        self.client()
            .send(Method::DELETE, Some(key.as_str()), &[], &[], Vec::new())
            .await
            .expect("raw DELETE")
            .status
            .as_u16()
    }

    fn client(&self) -> S3Client {
        S3Client::new(self.settings.clone()).expect("S3 test client")
    }
}

impl Default for S3TestPrefix {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for S3TestPrefix {
    fn drop(&mut self) {
        // Never panic here: this also runs while a failed assertion unwinds.
        let settings = self.settings.clone();
        let prefix = self.prefix();
        if let Err(err) = run_blocking(async move { erase_prefix(&settings, &prefix).await }) {
            eprintln!("S3 test teardown: cannot erase the test prefix: {err}");
        }
    }
}

/// Runs `work` to completion on a fresh runtime in its own thread, so it can be called from
/// synchronous code (`Drop`) and from inside any async test runtime.
fn run_blocking<T: Send + 'static>(
    work: impl Future<Output = Result<T, StorageError>> + Send + 'static,
) -> Result<T, StorageError> {
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a test runtime")
            .block_on(work)
    })
    .join()
    .unwrap_or(Err(StorageError::Backend(
        crate::storage::BackendFailure::InvalidResponse,
    )))
}

fn status_error(status: StatusCode) -> StorageError {
    StorageError::Backend(crate::storage::BackendFailure::Status(status.as_u16()))
}

async fn create_bucket(settings: &S3Settings) -> Result<(), StorageError> {
    let client = S3Client::new(settings.clone())?;
    let created = client
        .send(Method::PUT, None, &[], &[], Vec::new())
        .await?
        .status;
    // 409: another test, or an earlier run, already created it (BucketAlreadyOwnedByYou).
    if !(created.is_success() || created == StatusCode::CONFLICT) {
        return Err(status_error(created));
    }
    let versioning = client
        .send(
            Method::PUT,
            None,
            &[("versioning", "")],
            &[("content-type", "application/xml".to_owned())],
            VERSIONING_ENABLED.as_bytes().to_vec(),
        )
        .await?
        .status;
    if versioning.is_success() {
        Ok(())
    } else {
        Err(status_error(versioning))
    }
}

async fn list_versions(
    settings: &S3Settings,
    prefix: &str,
) -> Result<Vec<(String, String)>, StorageError> {
    let client = S3Client::new(settings.clone())?;
    let entries = client
        .versions_of(prefix, false)
        .await?
        .ok_or(StorageError::Backend(
            crate::storage::BackendFailure::Status(501),
        ))?;
    Ok(entries
        .into_iter()
        .map(|entry| (entry.key, entry.version_id))
        .collect())
}

async fn erase_prefix(settings: &S3Settings, prefix: &str) -> Result<(), StorageError> {
    let client = S3Client::new(settings.clone())?;
    for (key, version_id) in list_versions(settings, prefix).await? {
        client.delete_version(&key, &version_id).await?;
    }
    Ok(())
}
