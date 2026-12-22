//! A second Community API for cross-process live-board writes. The primary launcher
//! owns the database, live subscribers and queue workers (including phone delivery).
use ats_api::app::{ApiConfig, PreparedApi};
use ats_core::config::DatabaseSettings;
use sqlx::postgres::PgConnectOptions;
use std::net::SocketAddr;
use std::path::PathBuf;
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut config = ApiConfig::from_env()?;
    if !config.listen_addr.ip().is_loopback() {
        return Err("board tests require loopback".into());
    }
    let directory =
        PathBuf::from(std::env::var_os("VEYTOR_E2E_PHONE_DIR").ok_or("missing CE directory")?);
    let name = std::fs::read_to_string(directory.join("database"))?;
    let suffix = name
        .strip_prefix("talvoro_t_")
        .ok_or("expected a test database")?;
    if suffix.len() != 32 || !suffix.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid test database name".into());
    }
    let server = std::env::var("TEST_DATABASE_URL").or_else(|_| std::env::var("DATABASE_URL"))?;
    config.database = DatabaseSettings::new(server.parse::<PgConnectOptions>()?.database(&name));
    let api = PreparedApi::prepare(&config).await?;
    let listener = TcpListener::bind(config.listen_addr).await?;
    let mut terminate = signal(SignalKind::terminate())?;
    axum::serve(
        listener,
        api.router()
            .into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        terminate.recv().await;
    })
    .await?;
    Ok(())
}
