//! The standalone mock for end-to-end tests. It binds a loopback port
//! (`CALENDAR_MOCK_PORT`, or a free one) and prints one readiness line of JSON.

use ats_calendar_mock::{CLIENT_SECRET, CalendarMock};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let port = match std::env::var("CALENDAR_MOCK_PORT") {
        Ok(value) => value.parse()?,
        Err(_) => 0,
    };
    let mock = CalendarMock::start_on(port).await?;
    println!(
        "{}",
        serde_json::json!({ "url": mock.url(), "client_secret": CLIENT_SECRET })
    );
    tokio::signal::ctrl_c().await?;
    Ok(())
}
