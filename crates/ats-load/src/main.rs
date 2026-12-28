//! `ats-load run <scenario> --api-bin <path> [--database-url <url>] [--report <path>] ...`

use std::process::ExitCode;

use ats_load::run::{Options, run};

const USAGE: &str = "usage: ats-load run <scenario> --api-bin <path> [--database-url <url>] \
[--report <json path>] [--summary <markdown path>] [--operations <n>] [--sessions <n>] \
[--seed <n>] [--listen-addr <host:port>] [--db-connections <n>] \
[--only <operation>] [--hold-tasks on]\n\
scenarios: pipeline-board, match-ranking, analytics, imports\n\
The database must be empty and migratable: the run seeds it, so use a new one for every run.";

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let options = match Options::parse(&args, |name| std::env::var(name).ok()) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("ats-load: {message}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match run(options).await {
        Ok(report) => {
            print!("{}", report.markdown());
            if report.passed {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            }
        }
        Err(message) => {
            eprintln!("ats-load: {message}");
            ExitCode::from(3)
        }
    }
}
