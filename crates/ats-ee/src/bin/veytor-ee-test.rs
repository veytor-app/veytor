//! `veytor-ee` for tests: it trusts only the committed test license key and is never shipped.

use std::process::ExitCode;

use ats_ee::license::PublicKey;
use ats_ee::license::issue::public_key_from_text;

const TEST_KEY: &str = include_str!("../../tests/fixtures/test-license-key.pub");

fn main() -> ExitCode {
    let Some(key) = public_key_from_text(TEST_KEY) else {
        eprintln!("veytor-ee-test: the test public key cannot be read");
        return ExitCode::from(2);
    };
    match ats_ee::extensions(&[PublicKey::test(key)]) {
        Ok(extensions) => ats_api::cli::main(extensions),
        Err(error) => {
            eprintln!("veytor-ee-test: {error}");
            ExitCode::from(2)
        }
    }
}
