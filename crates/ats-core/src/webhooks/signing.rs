//! The signature of a delivery attempt (MCP and webhooks spec §6.5) and the retry schedule
//! (§6.7).

use std::time::Duration;

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

/// The most attempts one delivery has.
pub const MAX_ATTEMPTS: i32 = 8;

const MAX_DELAY: Duration = Duration::from_secs(6 * 60 * 60);

/// `t=<unix seconds>,v1=<hex HMAC-SHA256 of "<t>.<body>">`, keyed with the whole secret string.
pub fn signature(secret: &[u8], unix_seconds: i64, body: &[u8]) -> String {
    let mut mac =
        <Hmac<Sha256> as KeyInit>::new_from_slice(secret).expect("HMAC accepts any key length");
    mac.update(unix_seconds.to_string().as_bytes());
    mac.update(b".");
    mac.update(body);
    format!(
        "t={unix_seconds},v1={}",
        hex::encode(mac.finalize().into_bytes())
    )
}

/// The wait after the numbered attempt failed: `min(6 h, 1 min × 4^(n − 1))`, plus up to 20%
/// jitter (`jitter` picks the share), and at least `retry_after`, never past 6 hours plus jitter.
pub fn retry_delay(attempt: i32, jitter: u16, retry_after: Option<Duration>) -> Duration {
    let exponent = u32::try_from(attempt.saturating_sub(1)).unwrap_or(0);
    let base =
        Duration::from_secs(60u64.saturating_mul(4u64.saturating_pow(exponent))).min(MAX_DELAY);
    let jittered = base + base / 5 * u32::from(jitter) / u32::from(u16::MAX);
    match retry_after {
        Some(wait) => jittered.max(wait.min(MAX_DELAY)),
        None => jittered,
    }
}
