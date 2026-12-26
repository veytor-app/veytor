//! The loggable form of an error cause ([`ats_core::safe_cause`]), for the errors of this crate
//! too.

use std::error::Error;

pub use ats_core::safe_cause::SafeCause;

use crate::error::{ApiError, BareStatus, HandlerPanicked};

/// The [`SafeCause`] of `error`, which keeps the messages of this crate's own error types.
pub fn of(error: &(dyn Error + 'static)) -> SafeCause {
    SafeCause::with(error, is_own)
}

/// The error types of this crate. Their messages are fixed text plus numbers.
fn is_own(err: &(dyn Error + 'static)) -> bool {
    err.is::<ApiError>() || err.is::<BareStatus>() || err.is::<HandlerPanicked>()
}

#[cfg(test)]
mod tests {
    use ats_core::ai::LlmError;
    use ats_core::db::DbError;

    use super::*;

    const PLANTED: &str = "host db.internal user admin value ana@example.com";

    #[test]
    fn a_foreign_cause_is_redacted() {
        let cause = of(&ApiError::internal(PLANTED));
        assert_eq!(cause.summary, "internal error: <redacted>");
        assert_eq!(cause.db_error, None);
    }

    #[test]
    fn our_messages_are_kept_and_sqlx_text_is_dropped() {
        let err = ApiError::from(DbError::from(sqlx::Error::Protocol(PLANTED.into())));
        let cause = of(&err);
        assert_eq!(
            cause.summary,
            "internal error: a database operation failed: protocol error"
        );
        assert_eq!(cause.db_error, Some("protocol"));
    }

    #[test]
    fn llm_gateway_messages_are_kept() {
        let err = ApiError::from(LlmError::Storage(DbError::from(sqlx::Error::Protocol(
            PLANTED.into(),
        ))));
        let cause = of(&err);
        assert_eq!(
            cause.summary,
            "internal error: the LLM usage store failed: a database operation failed: protocol error"
        );
        let cause = of(&ApiError::from(LlmError::Timeout));
        assert_eq!(
            cause.summary,
            "upstream failed: the LLM provider did not answer in time"
        );
    }

    #[test]
    fn an_io_error_keeps_only_its_kind() {
        let io = std::io::Error::new(std::io::ErrorKind::ConnectionRefused, PLANTED);
        let err = ApiError::from(DbError::Unavailable(sqlx::Error::Io(io)));
        let cause = of(&err);
        assert_eq!(
            cause.summary,
            "service unavailable: the database is unavailable: io error"
        );
        assert_eq!(cause.db_error, Some("io"));
        assert_eq!(cause.io_kind.as_deref(), Some("ConnectionRefused"));
    }

    #[test]
    fn a_pool_timeout_is_named() {
        let err = ApiError::from(DbError::Unavailable(sqlx::Error::PoolTimedOut));
        assert_eq!(of(&err).db_error, Some("pool_timed_out"));
    }

    #[test]
    fn a_bare_io_error_keeps_only_its_kind() {
        let io = std::io::Error::other(PLANTED);
        let cause = of(&ApiError::upstream_failed(io));
        assert_eq!(cause.summary, "upstream failed: i/o error");
        assert_eq!(cause.io_kind.as_deref(), Some("Other"));
    }

    proptest::proptest! {
        #[test]
        fn no_foreign_text_ever_reaches_the_summary(text in "[a-z@. ]{1,40}") {
            let planted = format!("zz{text}zz");
            for err in [
                ApiError::internal(planted.clone()),
                ApiError::upstream_failed(std::io::Error::other(planted.clone())),
                ApiError::from(DbError::from(sqlx::Error::Protocol(planted.clone()))),
                ApiError::from(DbError::from(sqlx::Error::ColumnNotFound(planted.clone()))),
                ApiError::from(DbError::Query(Box::new(std::io::Error::other(planted.clone())))),
            ] {
                let cause = of(&err);
                proptest::prop_assert!(!cause.summary.contains(&planted), "{:?}", cause);
                proptest::prop_assert!(!format!("{cause:?}").contains(&planted), "{:?}", cause);
            }
        }
    }
}
