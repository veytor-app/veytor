//! What the API process needs for screening (async screening spec §7, ADR 0018): the channel
//! adapters this build can send on, the page-token key, and the turn settings.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use ats_core::config::{ConfigError, parse_var};
use ats_core::messaging::MessagingChannel;
use ats_core::messaging::tokens::PageTokenKey;

const REPLY_DAYS: &str = "SCREENING_REPLY_DAYS";
const DEBOUNCE: &str = "SCREENING_TURN_DEBOUNCE_SECONDS";

#[derive(Clone)]
pub struct ScreeningConfig {
    /// `SCREENING_PAGE_TOKEN_KEY`. Without it screening messaging is not configured.
    pub page_key: PageTokenKey,
    /// `SCREENING_REPLY_DAYS`, 1 to 30.
    pub reply_days: u32,
    /// `SCREENING_TURN_DEBOUNCE_SECONDS`, 0 to 60.
    pub turn_debounce: Duration,
    /// One adapter per kind. The adapters arrive with the later slices of this epic.
    pub channels: Vec<Arc<dyn MessagingChannel>>,
}

impl fmt::Debug for ScreeningConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScreeningConfig")
            .field("reply_days", &self.reply_days)
            .field("turn_debounce", &self.turn_debounce)
            .finish_non_exhaustive()
    }
}

impl ScreeningConfig {
    /// `None` while the page-token key is unset.
    pub fn from_lookup(
        lookup: &impl Fn(&str) -> Option<String>,
    ) -> Result<Option<Self>, ConfigError> {
        let reply_days: u32 = parse_var(lookup, REPLY_DAYS, 7)?;
        if !(1..=30).contains(&reply_days) {
            return Err(ConfigError::Invalid { name: REPLY_DAYS });
        }
        let debounce: u64 = parse_var(lookup, DEBOUNCE, 10)?;
        if debounce > 60 {
            return Err(ConfigError::Invalid { name: DEBOUNCE });
        }
        Ok(PageTokenKey::from_lookup(lookup)?.map(|page_key| Self {
            page_key,
            reply_days,
            turn_debounce: Duration::from_secs(debounce),
            channels: Vec::new(),
        }))
    }
}
