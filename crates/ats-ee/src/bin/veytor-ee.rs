//! The Enterprise Edition binary: the same commands as `ats-api`, with the Enterprise
//! extensions.

use std::process::ExitCode;

fn main() -> ExitCode {
    ats_api::cli::main(ats_ee::extensions())
}
