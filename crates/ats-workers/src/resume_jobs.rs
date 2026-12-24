//! The resume jobs on the queue (resume matching spec §§6.1, 7.11): the parse of one resume and
//! the purge of AI-derived resume data. The job logic is [`ats_core::resumes::job`]; here are the
//! queues and the sandboxed extraction behind it. Every input holds IDs only.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ats_core::ai::{BoxFuture, ImageFailure, ImageFormat, ImageSanitizer, LlmGateway};
use ats_core::db::DbError;
use ats_core::queue::{
    Enqueued, PARSE_RESUME_QUEUE, PURGE_AI_DERIVED_QUEUE, ParseResumeInput, PurgeAiDerivedInput,
    ResumeQueue,
};
use ats_core::resumes::job::{Extracted, ExtractionFailure, ResumeJobs, TextExtractor};
use ats_core::resumes::{Extractor, ParseFailureCode};
use sqlx::{PgConnection, PgPool};
use underway::task::RetryPolicy;
use underway::task::Task;
use underway::{Job, To, Worker};

use crate::extraction::{ChildError, ExtractError, Launcher};

/// The argument that makes the server binary an extraction child, followed by the format.
pub const EXTRACT_COMMAND: &str = "extract";

/// The parses one server runs at a time. Underway holds a connection of the workers' pool for
/// the whole task, the provider call included, and the job needs a second one to claim,
/// authorize, and finalize. So this stays well below the connections the pool has to spare,
/// whatever the number of CPUs.
pub const PARSE_CONCURRENCY: usize = 3;

/// The purges one server runs at a time, for the same reason.
pub const PURGE_CONCURRENCY: usize = 1;

/// What the resume jobs need besides what every worker has.
#[derive(Clone)]
pub struct ResumeSettings {
    pub gateway: LlmGateway,
    pub extractor: Arc<dyn TextExtractor>,
    /// Re-encodes a photo before the OCR call reads it.
    pub images: Arc<dyn ImageSanitizer>,
    pub lock_timeout: Duration,
}

/// Extraction in a child process of `program`, started as `program [extract] <format>`.
pub struct SandboxExtractor {
    pdf: Launcher,
    docx: Launcher,
    jpeg: Launcher,
    png: Launcher,
}

impl SandboxExtractor {
    /// Children of the running server binary.
    pub fn of_server(program: impl Into<PathBuf>) -> Self {
        let program = program.into();
        Self::with(Launcher::new(program).arg(EXTRACT_COMMAND))
    }

    /// `launcher` followed by the format's name.
    pub fn with(launcher: Launcher) -> Self {
        Self {
            pdf: launcher.clone().arg("pdf"),
            docx: launcher.clone().arg("docx"),
            jpeg: launcher.clone().arg("jpeg"),
            png: launcher.arg("png"),
        }
    }
}

impl TextExtractor for SandboxExtractor {
    fn extract<'a>(
        &'a self,
        extractor: Extractor,
        document: &'a [u8],
    ) -> BoxFuture<'a, Result<Extracted, ExtractionFailure>> {
        Box::pin(async move {
            let launcher = match extractor {
                Extractor::PdfText => &self.pdf,
                Extractor::DocxText => &self.docx,
                Extractor::VisionOcr => return Err(ExtractionFailure::Operator),
            };
            let code = match launcher.extract(document).await {
                Ok(Ok(extraction)) => {
                    let warnings = extraction.warnings();
                    return Ok(Extracted {
                        hidden_text_removed: u32::try_from(extraction.hidden_text_removed)
                            .unwrap_or(u32::MAX),
                        source_text: extraction.source_text,
                        page_map: extraction.page_map,
                        warnings,
                    });
                }
                Ok(Err(ExtractError::Unreadable)) => ParseFailureCode::Unreadable,
                Ok(Err(ExtractError::TooLarge)) => ParseFailureCode::TooLarge,
                Ok(Err(ExtractError::NoTextLayer)) => ParseFailureCode::NoTextLayer,
                Ok(Err(ExtractError::NoText)) => ParseFailureCode::NoText,
                Err(error) => child_failure(&error)?,
            };
            Err(ExtractionFailure::Document(code))
        })
    }
}

impl ImageSanitizer for SandboxExtractor {
    fn sanitize<'a>(
        &'a self,
        format: ImageFormat,
        image: &'a [u8],
    ) -> BoxFuture<'a, Result<Vec<u8>, ImageFailure>> {
        Box::pin(async move {
            let launcher = match format {
                ImageFormat::Jpeg => &self.jpeg,
                ImageFormat::Png => &self.png,
            };
            match launcher.sanitize_image(image).await {
                Ok(outcome) => outcome,
                Err(error) => Err(match child_failure(&error) {
                    Ok(ParseFailureCode::TooLarge) => ImageFailure::TooLarge,
                    Ok(_) => ImageFailure::Unreadable,
                    Err(_) => ImageFailure::Operator,
                }),
            }
        })
    }
}

/// What a child that gave no result means: a code when the document is the cause, and a job
/// error, which is retried, when the host is. No log line carries document content.
fn child_failure(error: &ChildError) -> Result<ParseFailureCode, ExtractionFailure> {
    match error {
        ChildError::TimedOut
        | ChildError::Aborted
        | ChildError::InputTooLarge
        | ChildError::OutputTooLarge => Ok(ParseFailureCode::TooLarge),
        ChildError::Failed(_) | ChildError::InvalidAnswer => Ok(ParseFailureCode::Unreadable),
        ChildError::NotIsolated | ChildError::Start(_) => {
            tracing::error!(%error, "the extraction process cannot run on this host");
            Err(ExtractionFailure::Operator)
        }
    }
}

/// The producer side of the resume queues, on the caller's transaction. Its jobs are never
/// started: they only give each task its queue and retry policy.
#[derive(Clone)]
pub struct ResumeQueues {
    parse: Job<ParseResumeInput, ()>,
    purge: Job<PurgeAiDerivedInput, ()>,
}

/// The queue never gives up on a parse: a host or storage outage lasts as long as it lasts, and
/// the job itself bounds the claims of a provider call.
fn parse_retry_policy() -> RetryPolicy {
    RetryPolicy::builder()
        .max_attempts(i32::MAX)
        .initial_interval_ms(30_000)
        .max_interval_ms(900_000)
        .backoff_coefficient(3.0)
        .build()
}

fn purge_retry_policy() -> RetryPolicy {
    RetryPolicy::builder()
        .max_attempts(5)
        .initial_interval_ms(30_000)
        .max_interval_ms(900_000)
        .backoff_coefficient(3.0)
        .build()
}

impl ResumeQueues {
    pub async fn build(pool: PgPool) -> Result<Self, underway::job::Error> {
        let parse = Job::builder()
            .step(|_, _: ParseResumeInput| async move { To::done() })
            .retry_policy(parse_retry_policy())
            .name(PARSE_RESUME_QUEUE)
            .pool(pool.clone())
            .build()
            .await?;
        let purge = Job::builder()
            .step(|_, _: PurgeAiDerivedInput| async move { To::done() })
            .retry_policy(purge_retry_policy())
            .name(PURGE_AI_DERIVED_QUEUE)
            .pool(pool)
            .build()
            .await?;
        Ok(Self { parse, purge })
    }
}

fn queue_error(error: underway::job::Error) -> DbError {
    DbError::Query(Box::new(error))
}

impl ResumeQueue for ResumeQueues {
    fn parse<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a ParseResumeInput,
    ) -> Enqueued<'a> {
        Box::pin(async move {
            self.parse
                .enqueue_using(connection, input)
                .await
                .map_err(queue_error)?;
            Ok(())
        })
    }

    fn purge<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a PurgeAiDerivedInput,
    ) -> Enqueued<'a> {
        Box::pin(async move {
            self.purge
                .enqueue_using(connection, input)
                .await
                .map_err(queue_error)?;
            Ok(())
        })
    }
}

/// The step error is logged, so it is fixed text.
fn retry(error: ats_core::resumes::job::Retry) -> underway::task::Error {
    underway::task::Error::Retryable(error.to_string())
}

/// A job's worker with a concurrency limit, which [`Job::start`] cannot set: its own limit is
/// the number of CPUs. The resume jobs have no schedule, so they need no scheduler.
pub(crate) struct CappedWorker {
    stop: Box<dyn FnOnce() + Send + Sync>,
    run: tokio::task::JoinHandle<Result<(), underway::job::Error>>,
}

impl CappedWorker {
    fn start<T>(mut worker: Worker<T>, limit: usize) -> Self
    where
        T: Task + Sync + 'static,
    {
        worker.set_concurrency_limit(limit);
        let stopping = worker.clone();
        Self {
            stop: Box::new(move || stopping.shutdown()),
            run: tokio::spawn(async move { worker.run().await.map_err(Into::into) }),
        }
    }

    /// Finishes the running tasks, then returns.
    pub(crate) async fn shutdown(self) -> Result<(), underway::job::Error> {
        (self.stop)();
        self.run.await?
    }
}

/// The running resume jobs.
pub struct ResumeWorkers {
    queues: ResumeQueues,
    parse: Job<ParseResumeInput, ()>,
    purge: Job<PurgeAiDerivedInput, ()>,
}

impl ResumeWorkers {
    pub(crate) async fn build(
        pool: PgPool,
        jobs: impl FnOnce(Arc<dyn ResumeQueue>) -> ResumeJobs,
    ) -> Result<Self, crate::WorkerError> {
        let queues = ResumeQueues::build(pool.clone()).await?;
        let jobs = Arc::new(jobs(Arc::new(queues.clone())));
        let step = jobs.clone();
        let parse = Job::builder()
            .step(move |_, input: ParseResumeInput| {
                let jobs = step.clone();
                async move {
                    jobs.parse(input).await.map_err(retry)?;
                    To::done()
                }
            })
            .retry_policy(parse_retry_policy())
            .name(PARSE_RESUME_QUEUE)
            .pool(pool.clone())
            .build()
            .await?;
        let purge = Job::builder()
            .step(move |_, input: PurgeAiDerivedInput| {
                let jobs = jobs.clone();
                async move {
                    jobs.purge(input).await.map_err(retry)?;
                    To::done()
                }
            })
            .retry_policy(purge_retry_policy())
            .name(PURGE_AI_DERIVED_QUEUE)
            .pool(pool)
            .build()
            .await?;
        Ok(Self {
            queues,
            parse,
            purge,
        })
    }

    pub(crate) fn start(&self) -> [CappedWorker; 2] {
        [
            CappedWorker::start(self.parse.worker(), PARSE_CONCURRENCY),
            CappedWorker::start(self.purge.worker(), PURGE_CONCURRENCY),
        ]
    }

    /// The producers, for the request handlers.
    pub fn queues(&self) -> &ResumeQueues {
        &self.queues
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_child_error_has_an_outcome() {
        let too_large = Ok(ParseFailureCode::TooLarge);
        let unreadable = Ok(ParseFailureCode::Unreadable);
        let host = Err(ExtractionFailure::Operator);
        for (error, outcome) in [
            (ChildError::TimedOut, too_large),
            (ChildError::Aborted, too_large),
            (ChildError::InputTooLarge, too_large),
            (ChildError::OutputTooLarge, too_large),
            (
                ChildError::Failed(std::process::ExitStatus::default()),
                unreadable,
            ),
            (ChildError::InvalidAnswer, unreadable),
            (ChildError::NotIsolated, host),
            (ChildError::Start(std::io::Error::other("test")), host),
        ] {
            assert_eq!(child_failure(&error), outcome, "{error}");
        }
    }
}
