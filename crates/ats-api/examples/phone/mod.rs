use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;

use ats_api::app::{ApiConfig, PreparedApi, StartupError};
use ats_api::background::BackgroundTasks;
use ats_core::country_packs::NoticeLocale;
use ats_core::email::BoxFuture;
use ats_core::extensions::Extensions;
use ats_core::identity::{CodeChannel, CodeMessage, CodeSendError, RecordingCodeChannel, Sent};
use ats_core::ids::OrganizationId;
use ats_core::testing::TestDatabase;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, UnixListener};
use tokio::signal::unix::{SignalKind, signal};

// Only organizations bootstrapped for the phone projects have a configured channel.
// The ordinary journeys still exercise the unavailable provider.
#[derive(Debug)]
struct ProjectChannel {
    directory: PathBuf,
    recorder: RecordingCodeChannel,
}

impl CodeChannel for ProjectChannel {
    fn is_configured(&self, organization: OrganizationId) -> bool {
        self.directory.join(organization.to_string()).is_file()
    }

    fn send_code(
        &self,
        organization: OrganizationId,
        destination: &str,
        locale: NoticeLocale,
        message: &CodeMessage,
        challenge_id: uuid::Uuid,
    ) -> BoxFuture<'_, Result<Sent, CodeSendError>> {
        if !self.is_configured(organization) {
            return Box::pin(async { Err(CodeSendError::Unavailable) });
        }
        self.recorder
            .send_code(organization, destination, locale, message, challenge_id)
    }
}

async fn inspect(
    listener: UnixListener,
    tasks: BackgroundTasks,
    channel: Arc<ProjectChannel>,
) -> io::Result<()> {
    // One writer serializes concurrent drains. The handlers register their jobs before the 202.
    let mut published = 0;
    loop {
        let (mut client, _) = listener.accept().await?;
        tasks.idle().await;
        if tasks.delivery_failed() {
            return Err(io::Error::other("phone delivery failed"));
        }
        let messages = channel.recorder.sent();
        for message in &messages[published..] {
            publish(&channel.directory, message)?;
        }
        published = messages.len();
        client.write_all(b"ok").await?;
    }
}

/// `finish` adds what only one edition's server has, given the phone directory.
pub async fn serve(
    mut extensions: Extensions,
    finish: impl FnOnce(PreparedApi, &ApiConfig, &std::path::Path) -> Result<PreparedApi, StartupError>,
) -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter("info")
        .with_writer(std::io::stderr)
        .init();
    ats_api::error::install_panic_hook();
    extensions.log_startup_warnings();
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut config = ApiConfig::from_env()?;
    if !config.listen_addr.ip().is_loopback() {
        return Err("phone tests require loopback".into());
    }
    let path =
        PathBuf::from(std::env::var_os("VEYTOR_E2E_PHONE_DIR").ok_or("missing phone directory")?);
    let dir = tempfile::Builder::new()
        .prefix(path.file_name().ok_or("invalid phone directory")?)
        .rand_bytes(0)
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(path.parent().ok_or("missing parent")?)?;
    let inspector = UnixListener::bind(dir.path().join("drain.sock"))?;
    let db = TestDatabase::create().await;
    config.database = db.settings();
    std::fs::write(dir.path().join("database"), db.name())?;
    let channel = Arc::new(ProjectChannel {
        directory: dir.path().to_owned(),
        recorder: RecordingCodeChannel::new(),
    });
    extensions.code_channel = channel.clone();
    let api = PreparedApi::prepare(&config)
        .await?
        .with_extensions(extensions);
    let api = finish(api, &config, dir.path())?;
    let tasks = api.background();
    let listener = TcpListener::bind(config.listen_addr).await?;
    let shutdown = async move {
        tokio::select! {
            _ = terminate.recv() => (),
            _ = interrupt.recv() => (),
        }
    };
    tokio::select! {
        served = api.serve(listener, shutdown) => served?,
        result = inspect(inspector, tasks, channel) => result?,
    }
    dir.close()?;
    Ok(())
}

/// Publish complete records only. A second accepted delivery for the same challenge
/// is a worker error, never an overwrite that hides a duplicate from the reader.
pub fn publish(dir: &std::path::Path, record: &ats_core::identity::RecordedCode) -> io::Result<()> {
    let (code, link) = match &record.message {
        CodeMessage::Notice { .. } => return Ok(()),
        CodeMessage::Code { code, .. } => (code, None),
        CodeMessage::Recovery { code, link } => (code, Some(link)),
    };
    let file = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(
        file.as_file(),
        &serde_json::json!({
            "challenge_id": record.challenge_id,
            "organization_id": record.organization,
            "destination": record.destination,
            "kind": record.message.kind(),
            "code": code,
            "link": link,
        }),
    )?;
    file.persist_noclobber(dir.join(format!("{}.json", record.challenge_id)))?;
    Ok(())
}
