//! Playwright-only Enterprise server. Like `veytor-ee-test`, it trusts only the committed test
//! license key, and it adds the recording phone channel.
#[path = "../../ats-api/examples/phone/mod.rs"]
mod phone;

use ats_ee::license::PublicKey;
use ats_ee::license::issue::public_key_from_text;

const TEST_KEY: &str = include_str!("../tests/fixtures/test-license-key.pub");

#[tokio::main]
async fn main() -> std::process::ExitCode {
    let Some(key) = public_key_from_text(TEST_KEY) else {
        eprintln!("The test license key cannot be read");
        return std::process::ExitCode::FAILURE;
    };
    let Ok(extensions) = ats_ee::extensions(&[PublicKey::test(key)]) else {
        eprintln!("Enterprise extension setup failed");
        return std::process::ExitCode::FAILURE;
    };
    if phone::serve(extensions).await.is_ok() {
        return std::process::ExitCode::SUCCESS;
    }
    eprintln!("Enterprise phone test server failed");
    std::process::ExitCode::FAILURE
}
