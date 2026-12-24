//! The standalone inspector for end-to-end tests. It reads one synthetic WhatsApp account and the
//! Veytor origin from the environment, binds loopback port zero, and prints one readiness line of
//! JSON with its addresses.

use ats_channel_inspector::{CERTIFICATE_PEM, Inspector, WhatsappAccount};
use serde_json::json;

fn variable(name: &str) -> Result<String, String> {
    std::env::var(name).map_err(|_| format!("{name} is not set"))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let account = WhatsappAccount::new(
        &variable("INSPECTOR_PHONE_NUMBER_ID")?,
        &variable("INSPECTOR_BUSINESS_ACCOUNT_ID")?,
        &variable("INSPECTOR_ACCESS_TOKEN")?,
        &variable("INSPECTOR_APP_SECRET")?,
    );
    let inspector = Inspector::start(vec![account]).await?;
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
