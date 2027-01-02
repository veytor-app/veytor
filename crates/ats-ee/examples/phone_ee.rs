//! Playwright-only Enterprise server. Like `veytor-ee-test`, it trusts only the committed test
//! license key, and it adds the recording phone channel
//! and, for marked organizations, the fake AI provider.
mod llm_stand_in;
#[path = "../../ats-api/examples/phone/mod.rs"]
mod phone;

use ats_ee::license::PublicKey;
use ats_ee::license::issue::public_key_from_text;

const TEST_KEY: &str = include_str!("../tests/fixtures/test-license-key.pub");

fn main() -> std::process::ExitCode {
    // The server starts itself again, with arguments, to read a resume (ADR 0016 A1). That child
    // must run before anything starts a thread.
    if std::env::args_os().len() > 1 {
        return ats_api::cli::main(ats_core::extensions::Extensions::community());
    }
    run()
}

#[tokio::main]
async fn run() -> std::process::ExitCode {
    let Some(key) = public_key_from_text(TEST_KEY) else {
        eprintln!("The test license key cannot be read");
        return std::process::ExitCode::FAILURE;
    };
    let Ok(extensions) = ats_ee::extensions(&[PublicKey::test(key)]) else {
        eprintln!("Enterprise extension setup failed");
        return std::process::ExitCode::FAILURE;
    };
    if phone::serve(extensions, llm_stand_in::install)
        .await
        .is_ok()
    {
        return std::process::ExitCode::SUCCESS;
    }
    eprintln!("Enterprise phone test server failed");
    std::process::ExitCode::FAILURE
}
