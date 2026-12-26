//! The parent's side of the extraction boundary.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use ats_core::ai::ImageFailure;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use super::{EXIT_NOT_ISOLATED, ExtractError, Extraction};

/// The child's wall-clock limit (ADR 0016 A1).
pub const TIME_LIMIT: Duration = Duration::from_secs(30);
/// The most a child is given. Stored documents are smaller.
pub const MAX_INPUT_BYTES: usize = 25 * 1024 * 1024;
/// The most a child may answer: room for the 200,000 characters of A1, escaped, with the page
/// map and the warnings.
pub const MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;

/// Why a child gave no result. No variant carries document content.
#[derive(Debug, thiserror::Error)]
pub enum ChildError {
    /// The child could not isolate itself, so it parsed nothing.
    #[error("the extraction process could not be isolated")]
    NotIsolated,
    #[error("the extraction process could not be started")]
    Start(#[source] std::io::Error),
    #[error("the input is too large for the extraction process")]
    InputTooLarge,
    #[error("the extraction process passed its time limit")]
    TimedOut,
    /// It aborted: a failed allocation under the address-space limit and a stack overflow both
    /// end this way, and the exit status cannot tell them apart.
    #[error("the extraction process aborted: out of memory or stack overflow")]
    Aborted,
    #[error("the extraction process answered more than it may")]
    OutputTooLarge,
    /// It ended without success: a crash, or a system call it may not make.
    #[error("the extraction process failed: {0}")]
    Failed(ExitStatus),
    #[error("the extraction process gave an answer that could not be read")]
    InvalidAnswer,
}

/// Starts extraction children. The program's `main` must hand over to
/// [`child_main`](super::child_main) when started with these arguments.
#[derive(Debug, Clone)]
pub struct Launcher {
    program: PathBuf,
    args: Vec<OsString>,
    time_limit: Duration,
}

impl Launcher {
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            time_limit: TIME_LIMIT,
        }
    }

    #[must_use]
    pub fn arg(mut self, arg: impl Into<OsString>) -> Self {
        self.args.push(arg.into());
        self
    }

    /// A shorter wall-clock limit; never a longer one.
    #[must_use]
    pub fn time_limit(mut self, limit: Duration) -> Self {
        self.time_limit = limit.min(TIME_LIMIT);
        self
    }

    /// Runs one extraction child, whose `handle` is [`answer`](super::answer), over `document`.
    pub async fn extract(
        &self,
        document: &[u8],
    ) -> Result<Result<Extraction, ExtractError>, ChildError> {
        let output = self.run(document).await?;
        // The parser's error could quote the document, so it is dropped.
        serde_json::from_slice(&output).map_err(|_| ChildError::InvalidAnswer)
    }

    /// Runs one child over `input` and returns what it wrote. A child that does not succeed
    /// gives nothing: partial output is discarded. The child is killed when the time limit
    /// passes and when this future is dropped.
    pub async fn run(&self, input: &[u8]) -> Result<Vec<u8>, ChildError> {
        self.run_bounded(input, MAX_OUTPUT_BYTES).await
    }

    /// Runs one child whose `handle` is [`answer`](super::answer) for an image format, and
    /// returns the re-encoded image.
    pub async fn sanitize_image(
        &self,
        image: &[u8],
    ) -> Result<Result<Vec<u8>, ImageFailure>, ChildError> {
        let output = self
            .run_bounded(image, super::image::MAX_ANSWER_BYTES)
            .await?;
        super::image::read_answer(output).ok_or(ChildError::InvalidAnswer)
    }

    async fn run_bounded(&self, input: &[u8], max_output: usize) -> Result<Vec<u8>, ChildError> {
        if input.len() > MAX_INPUT_BYTES {
            return Err(ChildError::InputTooLarge);
        }
        let mut child = Command::new(&self.program)
            .args(&self.args)
            .env_clear()
            .current_dir("/")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(ChildError::Start)?;
        let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(ChildError::Start(std::io::Error::other("no pipes")));
        };

        let exchange = async {
            let write = async move {
                // A child that ends early closes the pipe; its exit status says why.
                let _ = stdin.write_all(input).await;
                drop(stdin);
            };
            let read = async move {
                let mut output = Vec::new();
                let read = stdout
                    .take(max_output as u64 + 1)
                    .read_to_end(&mut output)
                    .await;
                // Dropping the pipe here ends a child that writes past the bound.
                read.map(|_| output)
            };
            let ((), output) = tokio::join!(write, read);
            (output, child.wait().await)
        };
        let finished = tokio::time::timeout(self.time_limit, exchange).await;
        let Ok((output, status)) = finished else {
            // Kills and reaps.
            let _ = child.kill().await;
            return Err(ChildError::TimedOut);
        };
        let output = output.map_err(ChildError::Start)?;
        let status = status.map_err(ChildError::Start)?;
        if output.len() > max_output {
            return Err(ChildError::OutputTooLarge);
        }
        match status.code() {
            Some(0) => Ok(output),
            Some(EXIT_NOT_ISOLATED) => Err(ChildError::NotIsolated),
            _ if aborted(status) => Err(ChildError::Aborted),
            _ => Err(ChildError::Failed(status)),
        }
    }
}

#[cfg(unix)]
fn aborted(status: ExitStatus) -> bool {
    use std::os::unix::process::ExitStatusExt;
    // SIGABRT is 6 on every Unix.
    status.signal() == Some(6)
}

#[cfg(not(unix))]
fn aborted(_: ExitStatus) -> bool {
    false
}
