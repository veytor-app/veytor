//! The loggable form of an error cause, without PII or secrets (spec §5.3, REL-08).
//!
//! A driver or client error message can echo request data: PostgreSQL repeats the offending
//! value (`Key (email)=(ana@example.com) already exists`), and HTTP client errors print URLs with
//! their query strings. [`SafeCause`] therefore never formats a foreign error. It keeps:
//!
//! - the `Display` of our own error types, whose messages are fixed and carry no request data;
//! - for `sqlx` errors, value-free fields only: the variant, the SQLSTATE code, the error kind,
//!   the constraint and table names, and the I/O error kind;
//! - `<redacted>` for any other foreign error, which ends the chain.

use std::error::Error;
use std::fmt::Write as _;

use uuid::Uuid;

use crate::ai::LlmError;
use crate::db::DbError;

/// What may be logged about an error and its `source()` chain.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SafeCause {
    /// Our own messages, joined with `: `, ending with the class of the first foreign error.
    pub summary: String,
    /// The `sqlx::Error` variant, for example `database` or `pool_timed_out`.
    pub db_error: Option<&'static str>,
    /// For a database error: `unique_violation`, `foreign_key_violation`, `not_null_violation`,
    /// `check_violation`, or `other`.
    pub db_error_kind: Option<&'static str>,
    /// For a database error: the SQLSTATE code, for example `23505`.
    pub sqlstate: Option<String>,
    /// For a database error: the violated constraint, when the server names one.
    pub constraint: Option<String>,
    /// For a database error: the table, when the server names one.
    pub table: Option<String>,
    /// For an I/O error: its `std::io::ErrorKind`, for example `ConnectionRefused`.
    pub io_kind: Option<String>,
}

impl SafeCause {
    pub fn of(error: &(dyn Error + 'static)) -> Self {
        Self::with(error, |_| false)
    }

    /// [`Self::of`], for a caller with error types of its own: `own` says which messages are
    /// fixed text that carries no request data.
    pub fn with(error: &(dyn Error + 'static), own: fn(&(dyn Error + 'static)) -> bool) -> Self {
        let mut cause = Self::default();
        let mut next = Some(error);
        while let Some(err) = next {
            if !cause.summary.is_empty() {
                cause.summary.push_str(": ");
            }
            if is_own(err) || own(err) {
                let _ = write!(cause.summary, "{err}");
                next = err.source();
            } else if let Some(sqlx_err) = err.downcast_ref::<sqlx::Error>() {
                cause.record_sqlx(sqlx_err);
                break;
            } else if let Some(io_err) = err.downcast_ref::<std::io::Error>() {
                cause.summary.push_str("i/o error");
                cause.io_kind = Some(format!("{:?}", io_err.kind()));
                break;
            } else {
                cause.summary.push_str("<redacted>");
                break;
            }
        }
        cause
    }

    fn record_sqlx(&mut self, err: &sqlx::Error) {
        let variant = sqlx_variant(err);
        self.db_error = Some(variant);
        self.summary.push_str(&variant.replace('_', " "));
        self.summary.push_str(" error");
        match err {
            sqlx::Error::Database(db) => {
                self.db_error_kind = Some(match db.kind() {
                    sqlx::error::ErrorKind::UniqueViolation => "unique_violation",
                    sqlx::error::ErrorKind::ForeignKeyViolation => "foreign_key_violation",
                    sqlx::error::ErrorKind::NotNullViolation => "not_null_violation",
                    sqlx::error::ErrorKind::CheckViolation => "check_violation",
                    _ => "other",
                });
                self.sqlstate = db.code().map(|code| code.into_owned());
                self.constraint = db.constraint().map(str::to_owned);
                self.table = db.table().map(str::to_owned);
            }
            sqlx::Error::Io(io_err) => self.io_kind = Some(format!("{:?}", io_err.kind())),
            _ => {}
        }
    }
}

/// Our error types. Their messages are fixed text plus numbers, never request data.
fn is_own(err: &(dyn Error + 'static)) -> bool {
    err.is::<DbError>() || err.is::<LlmError>()
}

fn sqlx_variant(err: &sqlx::Error) -> &'static str {
    match err {
        sqlx::Error::Configuration(_) => "configuration",
        sqlx::Error::InvalidArgument(_) => "invalid_argument",
        sqlx::Error::Database(_) => "database",
        sqlx::Error::Io(_) => "io",
        sqlx::Error::Tls(_) => "tls",
        sqlx::Error::Protocol(_) => "protocol",
        sqlx::Error::RowNotFound => "row_not_found",
        sqlx::Error::TypeNotFound { .. } => "type_not_found",
        sqlx::Error::ColumnIndexOutOfBounds { .. } => "column_index_out_of_bounds",
        sqlx::Error::ColumnNotFound(_) => "column_not_found",
        sqlx::Error::ColumnDecode { .. } => "column_decode",
        sqlx::Error::Encode(_) => "encode",
        sqlx::Error::Decode(_) => "decode",
        sqlx::Error::AnyDriverError(_) => "driver",
        sqlx::Error::PoolTimedOut => "pool_timed_out",
        sqlx::Error::PoolClosed => "pool_closed",
        sqlx::Error::WorkerCrashed => "worker_crashed",
        sqlx::Error::Migrate(_) => "migrate",
        sqlx::Error::InvalidSavePointStatement => "invalid_savepoint_statement",
        sqlx::Error::BeginFailed => "begin_failed",
        _ => "other",
    }
}

/// One warning for a purge that failed, where it failed: which purge, whose rows, and a cause
/// without driver text.
pub(crate) fn purge_failed(
    purge: &'static str,
    organization: Option<Uuid>,
    submission: Option<Uuid>,
    error: &DbError,
) {
    let cause = SafeCause::of(error);
    tracing::warn!(
        purge,
        organization_id = organization.map(tracing::field::display),
        submission_id = submission.map(tracing::field::display),
        cause = %cause.summary,
        sqlstate = cause.sqlstate.as_deref(),
        "a purge failed"
    );
}
