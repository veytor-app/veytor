//! The keyset position of a page of clusters or of members.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jiff::Timestamp;
use uuid::Uuid;

/// The last row of a page: its time and its ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageCursor {
    pub at: Timestamp,
    pub id: Uuid,
}

impl PageCursor {
    /// The opaque text a client passes back: URL-safe Base64 of the position.
    pub fn encode(self) -> String {
        URL_SAFE_NO_PAD.encode(format!("{}:{}", self.at.as_microsecond(), self.id))
    }

    /// The position `text` names, or `None` when [`PageCursor::encode`] did not write it.
    pub fn decode(text: &str) -> Option<Self> {
        let text = String::from_utf8(URL_SAFE_NO_PAD.decode(text).ok()?).ok()?;
        let (at, id) = text.split_once(':')?;
        Some(Self {
            at: Timestamp::from_microsecond(at.parse().ok()?).ok()?,
            id: Uuid::try_parse(id).ok()?,
        })
    }
}
