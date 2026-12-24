//! Liveness (`/healthz`) and readiness (`/readyz`).

use std::future::Future;
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use serde::Serialize;
use utoipa::ToSchema;

use crate::app::AppState;
use crate::error::{ApiError, ProblemDetails};
use crate::safe_cause::SafeCause;

/// Per-check timeouts. The checks run concurrently, so `/readyz` answers within the largest one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadinessConfig {
    pub database_timeout: Duration,
    pub migrations_timeout: Duration,
    pub storage_timeout: Duration,
}

impl Default for ReadinessConfig {
    fn default() -> Self {
        Self {
            database_timeout: Duration::from_secs(2),
            migrations_timeout: Duration::from_secs(2),
            storage_timeout: Duration::from_secs(2),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum CheckStatus {
    Pass,
    Fail,
}

/// One readiness check result. It never carries the failure's cause.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct Check {
    /// The dependency checked: `database`, `migrations`, or `storage` (when configured).
    pub name: &'static str,
    pub status: CheckStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum LiveStatus {
    Ok,
}

/// The `/healthz` body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct Liveness {
    pub status: LiveStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum ReadyStatus {
    Ready,
}

/// The `/readyz` body when every check passes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct Readiness {
    pub status: ReadyStatus,
    pub checks: Vec<Check>,
}

/// Liveness: the process is up.
///
/// Checks no dependency.
#[utoipa::path(
    get,
    path = "/healthz",
    tag = "health",
    operation_id = "getLiveness",
    responses(
        (status = 200, description = "The process is up. No dependency is checked.", body = Liveness),
    ),
)]
pub async fn healthz() -> Json<Liveness> {
    Json(Liveness {
        status: LiveStatus::Ok,
    })
}

/// Readiness: the database, the migrations, and the object store are ready.
///
/// The checks run concurrently, each with its own timeout. `storage` runs when configured.
#[utoipa::path(
    get,
    path = "/readyz",
    tag = "health",
    operation_id = "getReadiness",
    responses(
        (status = 200, description = "The database answers, every embedded migration is applied, and the object store (when configured) is reachable.", body = Readiness),
        (status = 503, description = "Not Ready: a check failed. `checks` lists each check's result, never its cause.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn readyz(State(state): State<AppState>) -> Result<Json<Readiness>, ApiError> {
    let config = state.readiness;
    let pool = &state.pool;
    let storage = async {
        match &state.storage {
            Some(storage) => Some(
                run_check("storage", config.storage_timeout, async {
                    storage.store().check_ready().await.map(|()| true)
                })
                .await,
            ),
            None => None,
        }
    };
    let (database, migrations, storage) = tokio::join!(
        run_check("database", config.database_timeout, async {
            sqlx::query("SELECT 1").execute(pool).await.map(|_| true)
        }),
        run_check("migrations", config.migrations_timeout, async {
            // Every embedded migration, and none newer than this binary knows.
            let newest = ats_core::db::latest_applied_version(pool).await?;
            let unapplied = ats_core::db::first_unapplied_version(pool).await?;
            Ok::<_, ats_core::db::DbError>(
                unapplied.is_none() && newest == Some(ats_core::db::latest_embedded_version()),
            )
        }),
        storage,
    );
    let mut checks = vec![database, migrations];
    checks.extend(storage);
    if checks.iter().all(|c| c.status == CheckStatus::Pass) {
        Ok(Json(Readiness {
            status: ReadyStatus::Ready,
            checks,
        }))
    } else {
        Err(ApiError::NotReady { checks })
    }
}

async fn run_check<E: std::error::Error + 'static>(
    name: &'static str,
    timeout: Duration,
    check: impl Future<Output = Result<bool, E>>,
) -> Check {
    let status = match tokio::time::timeout(timeout, check).await {
        Ok(Ok(true)) => CheckStatus::Pass,
        Ok(Ok(false)) => {
            tracing::warn!(check = name, "readiness check failed");
            CheckStatus::Fail
        }
        Ok(Err(err)) => {
            let cause = SafeCause::of(&err);
            tracing::warn!(
                check = name,
                cause = %cause.summary,
                db_error = cause.db_error,
                db_error_kind = cause.db_error_kind,
                sqlstate = cause.sqlstate.as_deref(),
                io_kind = cause.io_kind.as_deref(),
                "readiness check failed"
            );
            CheckStatus::Fail
        }
        Err(_) => {
            tracing::warn!(
                check = name,
                timeout_ms = timeout.as_millis() as u64,
                "readiness check timed out"
            );
            CheckStatus::Fail
        }
    };
    Check { name, status }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Default)]
    struct Logs(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Logs {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("lock").extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_failed_check_logs_the_classification_and_never_the_driver_text() {
        let logs = Logs::default();
        let writer = logs.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        let driver_error =
            sqlx::Error::Protocol("unexpected reply from db.internal for admin".into());

        let check = run_check("database", Duration::from_secs(1), async {
            Err::<bool, _>(ats_core::db::DbError::from(driver_error))
        })
        .await;

        assert_eq!(check.status, CheckStatus::Fail);
        let logs = String::from_utf8(logs.0.lock().expect("lock").clone()).expect("utf-8");
        assert!(logs.contains("readiness check failed"), "{logs}");
        assert!(logs.contains("check=\"database\""), "{logs}");
        assert!(
            logs.contains("cause=a database operation failed: protocol error"),
            "{logs}"
        );
        assert!(logs.contains("db_error=\"protocol\""), "{logs}");
        assert!(!logs.contains("db.internal"), "{logs}");
        assert!(!logs.contains("admin"), "{logs}");
    }

    #[test]
    fn default_timeouts_keep_readyz_under_three_seconds() {
        let config = ReadinessConfig::default();
        assert!(
            config
                .database_timeout
                .max(config.migrations_timeout)
                .max(config.storage_timeout)
                < Duration::from_secs(3)
        );
    }
}
