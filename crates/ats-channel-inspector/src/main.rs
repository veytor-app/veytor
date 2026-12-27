//! The standalone inspector for end-to-end tests. It reads synthetic WhatsApp accounts and the
//! Veytor origin from the environment, binds a loopback port (`INSPECTOR_PORT`, or a free one),
//! and prints one readiness line of JSON with its addresses. `INSPECTOR_ACCOUNTS` above 1 makes
//! that many accounts, each with its index appended to the four account values: a provider
//! account belongs to one organization.

use ats_channel_inspector::{CERTIFICATE_PEM, Inspector, WhatsappAccount};
use serde_json::json;

fn variable(name: &str) -> Result<String, String> {
    std::env::var(name).map_err(|_| format!("{name} is not set"))
}

fn optional<T: std::str::FromStr>(name: &str, default: T) -> Result<T, String> {
    match std::env::var(name) {
        Ok(value) => value.parse().map_err(|_| format!("{name} is not a number")),
        Err(_) => Ok(default),
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let count: usize = optional("INSPECTOR_ACCOUNTS", 1)?;
    let mut accounts = Vec::with_capacity(count);
    for index in 0..count {
        let suffix = if count > 1 {
            index.to_string()
        } else {
            String::new()
        };
        let value = |name| variable(name).map(|value| format!("{value}{suffix}"));
        accounts.push(WhatsappAccount::new(
            &value("INSPECTOR_PHONE_NUMBER_ID")?,
            &value("INSPECTOR_BUSINESS_ACCOUNT_ID")?,
            &value("INSPECTOR_ACCESS_TOKEN")?,
            &value("INSPECTOR_APP_SECRET")?,
        ));
    }
    let inspector = Inspector::start_on(accounts, optional("INSPECTOR_PORT", 0)?).await?;
    inspector.deliver_to(&variable("INSPECTOR_VEYTOR_URL")?);
    println!(
        "{}",
        json!({
            "url": inspector.url(),
            "graph_url": inspector.graph_url(),
            "media_url": inspector.media_url(),
            "media_certificate": CERTIFICATE_PEM,
        })
    );
    tokio::signal::ctrl_c().await?;
    Ok(())
}
