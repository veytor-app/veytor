//! A raised consent notice minimum for tests (ADR 0012 section 5).
//!
//! A minimum is one global row per country and purpose, so tests that raise one must not run
//! together: every test that calls [`raised_min_notice_version`] joins the `consent-minimums`
//! nextest test group (`.config/nextest.toml`), and the returned guard holds a process-wide lock
//! until it drops.

use std::sync::{Mutex, MutexGuard};

use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, PgConnection, PgPool};

use crate::country_packs::{CountryCode, Purpose};
use crate::privacy::notice_minimums::pack_min_notice_version;

/// The serial group of the tests that raise a minimum.
static SERIAL: Mutex<()> = Mutex::new(());

const RAISE: &str = "\
INSERT INTO consent_notice_minimums (country_code, purpose, min_version)
VALUES ($1, $2, $3)
ON CONFLICT (country_code, purpose)
DO UPDATE SET min_version = GREATEST(consent_notice_minimums.min_version, EXCLUDED.min_version)";

const RESTORE: &str = "\
UPDATE consent_notice_minimums SET min_version = $3 WHERE country_code = $1 AND purpose = $2";

/// A raised minimum notice version of `country` and `purpose`, restored to the pack's value
/// when it drops. It holds the serial group until then.
pub struct RaisedMinimum {
    country: CountryCode,
    purpose: Purpose,
    restore: PgConnectOptions,
    // Declared last, so it drops after the restore of `Drop`.
    _serial: MutexGuard<'static, ()>,
}

impl RaisedMinimum {
    /// Raises the row to at least `version` through the same `GREATEST` upsert as startup, so a
    /// second raise of the same test only raises it further.
    pub async fn raise(&self, pool: &PgPool, version: u32) {
        sqlx::query(RAISE)
            .bind(self.country.as_str())
            .bind(self.purpose.as_str())
            .bind(i32::try_from(version).unwrap_or(i32::MAX))
            .execute(pool)
            .await
            .expect("raise the consent notice minimum");
    }
}

impl Drop for RaisedMinimum {
    fn drop(&mut self) {
        // Drop may run inside an async runtime and while a failed assertion unwinds: restore on
        // a fresh connection of a fresh runtime in its own thread, and never panic.
        let options = self.restore.clone();
        let country = self.country;
        let purpose = self.purpose;
        let pack = pack_min_notice_version(country, purpose);
        let restored = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(sqlx::Error::Io)?;
            runtime.block_on(async move {
                let mut conn = PgConnection::connect_with(&options).await?;
                sqlx::query(RESTORE)
                    .bind(country.as_str())
                    .bind(purpose.as_str())
                    .bind(i32::try_from(pack).unwrap_or(i32::MAX))
                    .execute(&mut conn)
                    .await?;
                conn.close().await
            })
        })
        .join();
        if !std::thread::panicking() {
            restored
                .expect("restore thread")
                .expect("restore the consent notice minimum");
        }
    }
}

/// Raises the minimum notice version of `country` and `purpose` to `version`, through the same
/// `GREATEST` upsert as startup, and returns the guard that restores the pack's value when the
/// test ends. It waits while another test of the serial group holds a raise.
pub async fn raised_min_notice_version(
    pool: &PgPool,
    country: CountryCode,
    purpose: Purpose,
    version: u32,
) -> RaisedMinimum {
    let serial = SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let restore = (*pool.connect_options()).clone();
    let raised = RaisedMinimum {
        country,
        purpose,
        restore,
        _serial: serial,
    };
    raised.raise(pool, version).await;
    raised
}
