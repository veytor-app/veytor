//! The Enterprise Edition binary: the same commands as `ats-api`, with the Enterprise
//! extensions.

use std::process::ExitCode;

fn main() -> ExitCode {
    match ats_ee::extensions(&ats_ee::license::keys::production()) {
        Ok(extensions) => ats_api::cli::main(extensions),
        Err(error) => {
            eprintln!("veytor-ee: {error}");
            ExitCode::from(2)
        }
    }
}
