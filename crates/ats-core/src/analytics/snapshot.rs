//! The one way to read analytics (ADR 0021 A1): a read-only transaction with one snapshot.

use std::time::{Duration, Instant};

use jiff::Timestamp;
use sqlx::PgPool;
use sqlx::postgres::PgConnection;
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::{BusinessUnitId, OrganizationId};
use crate::tenancy::{TenantScope, TenantTx};

/// One `REPEATABLE READ, READ ONLY` transaction of one organization. Every statement of a
/// response reads the same committed state, as of [`AnalyticsSnapshot::as_of`].
///
/// It takes no row lock, so it never waits for a move and no move waits for it. It exposes no
/// query executor: only this module reads through it.
#[derive(Debug)]
pub struct AnalyticsSnapshot {
    tx: TenantTx,
    as_of: Timestamp,
    statements: u32,
    widget: &'static str,
    running: Option<StatementTimer>,
}

/// Times one statement: from its start until the next one, the end of the snapshot, or the drop
/// of a snapshot whose statement failed. Logged at `debug`, for the volume run.
#[derive(Debug)]
struct StatementTimer {
    widget: &'static str,
    started: Instant,
}

impl Drop for StatementTimer {
    fn drop(&mut self) {
        tracing::debug!(
            target: "analytics_statement",
            widget = self.widget,
            elapsed_us = u64::try_from(self.started.elapsed().as_micros()).unwrap_or(u64::MAX),
            "ran"
        );
    }
}

impl AnalyticsSnapshot {
    /// Opens the snapshot; `as_of` is its `now()`.
    pub async fn begin(
        pool: &PgPool,
        scope: &TenantScope,
        statement_timeout: Duration,
        lock_timeout: Duration,
    ) -> Result<Self, DbError> {
        let mut tx =
            TenantTx::begin_analytics(pool, scope, statement_timeout, lock_timeout).await?;
        let micros: i64 =
            sqlx::query_scalar("SELECT (extract(epoch FROM now()) * 1000000)::bigint")
                .fetch_one(tx.conn())
                .await?;
        let as_of = Timestamp::from_microsecond(micros)
            .map_err(|error| DbError::from(sqlx::Error::Decode(Box::new(error))))?;
        Ok(Self {
            tx,
            as_of,
            statements: 0,
            widget: "",
            running: None,
        })
    }

    /// Opens the snapshot with a chosen `as_of`, for tests of time-dependent values.
    #[cfg(feature = "test-support")]
    pub async fn begin_at(
        pool: &PgPool,
        scope: &TenantScope,
        as_of: Timestamp,
    ) -> Result<Self, DbError> {
        let mut snapshot =
            Self::begin(pool, scope, Duration::from_secs(5), Duration::from_secs(5)).await?;
        snapshot.as_of = as_of;
        Ok(snapshot)
    }

    /// The database time of the snapshot.
    pub fn as_of(&self) -> Timestamp {
        self.as_of
    }

    /// The statements run for widgets and drill-downs since the snapshot opened.
    pub fn statements(&self) -> u32 {
        self.statements
    }

    /// The key of the widget the last statement ran for, for a log line.
    pub fn last_widget(&self) -> &'static str {
        self.widget
    }

    pub fn organization_id(&self) -> OrganizationId {
        self.tx.organization_id()
    }

    /// Every business unit of the organization, in ID order, each with whether it is archived.
    pub async fn business_units(&mut self) -> Result<Vec<(BusinessUnitId, bool)>, DbError> {
        let units: Vec<(Uuid, bool)> = sqlx::query_as(
            "SELECT id, archived_at IS NOT NULL FROM business_units \
             WHERE /*tenant*/organization_id = $1 ORDER BY id",
        )
        .bind(self.tx.organization_id().as_uuid())
        .fetch_all(self.tx.conn())
        .await?;
        Ok(units
            .into_iter()
            .map(|(id, archived)| (BusinessUnitId::from_uuid(id), archived))
            .collect())
    }

    /// The connection for one statement of this module, run for `widget`.
    pub(super) fn statement(&mut self, widget: &'static str) -> &mut PgConnection {
        self.widget = widget;
        self.statements += 1;
        self.running = Some(StatementTimer {
            widget,
            started: Instant::now(),
        });
        self.tx.conn()
    }

    /// Ends the transaction.
    pub async fn finish(mut self) -> Result<(), DbError> {
        self.running = None;
        self.tx.commit().await
    }

    /// The transaction, for the test that PostgreSQL refuses a write through it.
    #[cfg(feature = "test-support")]
    pub fn connection_for_tests(&mut self) -> &mut PgConnection {
        self.tx.conn()
    }
}
