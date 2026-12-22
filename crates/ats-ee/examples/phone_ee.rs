//! Playwright-only Enterprise server.
#[path = "../../ats-api/examples/phone/mod.rs"]
mod phone;

#[tokio::main]
async fn main() -> std::process::ExitCode {
    let Ok(extensions) = ats_ee::extensions() else {
        eprintln!("Enterprise extension setup failed");
        return std::process::ExitCode::FAILURE;
    };
    if phone::serve(extensions).await.is_ok() {
        return std::process::ExitCode::SUCCESS;
    }
    eprintln!("Enterprise phone test server failed");
    std::process::ExitCode::FAILURE
}
