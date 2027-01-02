//! The AI interview room: the link check that runs before any room data is read.
mod link;

use crate::{db::DbError, extensions::interviewer::Error};
pub use link::{KEY_VARIABLE, RoomKey, RoomLink, admit, authenticate};

impl From<DbError> for Error {
    fn from(_: DbError) -> Self {
        Self::Unavailable
    }
}
impl From<sqlx::Error> for Error {
    fn from(_: sqlx::Error) -> Self {
        Self::Unavailable
    }
}
