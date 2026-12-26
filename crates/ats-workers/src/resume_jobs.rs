//! The resume and scoring jobs on the queue (resume matching spec §§6.1, 7.6, 7.11): the parse of
//! one resume, the purge of AI-derived resume data, and the evaluation of applications. The job
//! logic is [`ats_core::resumes::job`] and [`ats_core::fit::job`]; here are the queues and the
//! sandboxed extraction behind them. Every input holds IDs only.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

use ats_core::ai::{BoxFuture, Clock, ImageFailure, ImageFormat, ImageSanitizer, LlmGateway};
use ats_core::db::DbError;
use ats_core::fit::job::{ExplanationTurns, FitJobs};
use ats_core::queue::{
    EVALUATE_FIT_QUEUE, EXPLAIN_FIT_QUEUE, Enqueued, EnqueuedIfAbsent, EnqueuedOfMany,
    EvaluateFitInput, ExplainFitInput, Liveness, PARSE_RESUME_QUEUE, PURGE_AI_DERIVED_QUEUE,
    ParseResumeInput, PurgeAiDerivedInput, RECOVER_RESCORE_QUEUE, RECOVER_RESUMES_QUEUE,
    REEVALUATE_FIT_QUEUE, RESCORE_APPLICATION_QUEUE, RESCORE_JOB_QUEUE, RESCORE_ORGANIZATION_QUEUE,
    RecoverResumesInput, ReevaluateFitInput, RescoreJobInput, RescoreOrganizationInput,
    ResumeQueue, purge_retry_policy,
};
use ats_core::resumes::job::{Extracted, ExtractionFailure, ResumeJobs, TextExtractor};
use ats_core::resumes::{Extractor, ParseFailureCode};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool};
use underway::task::RetryPolicy;
use underway::{Job, To};

use crate::extraction::{ChildError, ExtractError, Launcher};
use crate::supervisor::Supervisor;

/// The argument that makes the server binary an extraction child, followed by the format.
pub const EXTRACT_COMMAND: &str = "extract";

/// The parses one server runs at a time. Underway holds a connection of the workers' pool for
/// the whole task, the provider call included, and the job needs a second one to claim,
/// authorize, and finalize. So this stays well below the connections the pool has to spare,
/// whatever the number of CPUs.
pub const PARSE_CONCURRENCY: usize = 3;

/// The purges one server runs at a time, for the same reason.
pub const PURGE_CONCURRENCY: usize = 1;

/// When `resumes.recover` runs: daily, after the privacy sweep has expired the grants.
pub const RECOVER_RESUMES_SCHEDULE: &str = "0 0 4 * * *[UTC]";

/// The daily recovery. One run is a chain of tasks, one batch each.
pub type RecoverResumesJob = Job<RecoverResumesInput, ()>;

/// What the resume jobs need besides what every worker has.
#[derive(Clone)]
pub struct ResumeSettings {
    pub gateway: LlmGateway,
    pub extractor: Arc<dyn TextExtractor>,
    /// Re-encodes a photo before the OCR call reads it.
    pub images: Arc<dyn ImageSanitizer>,
    pub lock_timeout: Duration,
}

/// The evaluations a process runs at once. Like a parse, each holds two connections of the
/// workers' pool across its provider call, and the two limits share the pool's spare ones.
pub const EVALUATION_CONCURRENCY: usize = 2;

/// The explanations a process runs at once. Two tasks of one application still make one call:
/// they take turns (`ExplanationTurns`).
pub const EXPLANATION_CONCURRENCY: usize = 3;

/// The re-evaluations of a job a process runs at once.
pub const REEVALUATION_CONCURRENCY: usize = 1;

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
    evaluate: Job<EvaluateFitInput, ()>,
    reevaluate: Job<ReevaluateFitInput, ()>,
    explain: Job<ExplainFitInput, ()>,
    rescore_job: Job<RescoreJobInput, ()>,
    rescore_application: Job<EvaluateFitInput, ()>,
    recover: Job<RescoreJobInput, ()>,
    organization: Job<RescoreOrganizationInput, ()>,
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

fn fit_retry_policy() -> RetryPolicy {
    RetryPolicy::builder()
        .max_attempts(8)
        .initial_interval_ms(30_000)
        .max_interval_ms(900_000)
        .backoff_coefficient(3.0)
        .build()
}

/// One attempt: each failed pass is counted, and the sweep spaces the next one.
fn recover_retry_policy() -> RetryPolicy {
    RetryPolicy::builder().max_attempts(1).build()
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
            .pool(pool.clone())
            .build()
            .await?;
        let evaluate = Job::builder()
            .step(|_, _: EvaluateFitInput| async move { To::done() })
            .retry_policy(fit_retry_policy())
            .name(EVALUATE_FIT_QUEUE)
            .pool(pool.clone())
            .build()
            .await?;
        let reevaluate = Job::builder()
            .step(|_, _: ReevaluateFitInput| async move { To::done() })
            .retry_policy(fit_retry_policy())
            .name(REEVALUATE_FIT_QUEUE)
            .pool(pool.clone())
            .build()
            .await?;
        let explain = Job::builder()
            .step(|_, _: ExplainFitInput| async move { To::done() })
            .retry_policy(fit_retry_policy())
            .name(EXPLAIN_FIT_QUEUE)
            .pool(pool.clone())
            .build()
            .await?;
        let rescore_job = Job::builder()
            .step(|_, _: RescoreJobInput| async move { To::done() })
            .retry_policy(fit_retry_policy())
            .name(RESCORE_JOB_QUEUE)
            .pool(pool.clone())
            .build()
            .await?;
        let rescore_application = Job::builder()
            .step(|_, _: EvaluateFitInput| async move { To::done() })
            .retry_policy(fit_retry_policy())
            .name(RESCORE_APPLICATION_QUEUE)
            .pool(pool.clone())
            .build()
            .await?;
        let recover = Job::builder()
            .step(|_, _: RescoreJobInput| async move { To::done() })
            .retry_policy(recover_retry_policy())
            .name(RECOVER_RESCORE_QUEUE)
            .pool(pool.clone())
            .build()
            .await?;
        let organization = Job::builder()
            .step(|_, _: RescoreOrganizationInput| async move { To::done() })
            .retry_policy(fit_retry_policy())
            .name(RESCORE_ORGANIZATION_QUEUE)
            .pool(pool)
            .build()
            .await?;
        Ok(Self {
            organization,
            recover,
            parse,
            purge,
            evaluate,
            reevaluate,
            explain,
            rescore_job,
            rescore_application,
        })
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

    fn parse_is_live<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a ParseResumeInput,
    ) -> Liveness<'a> {
        Box::pin(async move {
            Ok(sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM underway.task
                 WHERE task_queue_name = $1 AND state IN ('pending', 'in_progress')
                   AND input -> 'step_input' ->> 'organization_id' = $2::uuid::text
                   AND input -> 'step_input' ->> 'parse_id' = $3::uuid::text)",
            )
            .bind(PARSE_RESUME_QUEUE)
            .bind(input.organization_id)
            .bind(input.parse_id)
            .fetch_one(connection)
            .await?)
        })
    }

    fn evaluate_fit<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a EvaluateFitInput,
    ) -> Enqueued<'a> {
        Box::pin(async move {
            self.evaluate
                .enqueue_using(connection, input)
                .await
                .map_err(queue_error)?;
            Ok(())
        })
    }

    fn reevaluate_fit<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a ReevaluateFitInput,
    ) -> Enqueued<'a> {
        Box::pin(async move {
            self.reevaluate
                .enqueue_using(connection, input)
                .await
                .map_err(queue_error)?;
            Ok(())
        })
    }

    fn explain_fit<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a ExplainFitInput,
    ) -> Enqueued<'a> {
        Box::pin(async move {
            self.explain
                .enqueue_using(connection, input)
                .await
                .map_err(queue_error)?;
            Ok(())
        })
    }

    fn rescore_job<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a RescoreJobInput,
        key: &'a str,
    ) -> Enqueued<'a> {
        Box::pin(async move {
            self.rescore_job
                .enqueue_if_absent_using(connection, input, key)
                .await
                .map_err(queue_error)?;
            Ok(())
        })
    }

    fn recover_rescore_run<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a RescoreJobInput,
        key: &'a str,
    ) -> Enqueued<'a> {
        Box::pin(async move {
            self.recover
                .enqueue_if_absent_using(connection, input, key)
                .await
                .map_err(queue_error)?;
            Ok(())
        })
    }

    fn rescore_organization<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a RescoreOrganizationInput,
        key: Option<&'a str>,
    ) -> Enqueued<'a> {
        Box::pin(async move {
            match key {
                Some(key) => {
                    self.organization
                        .enqueue_if_absent_using(connection, input, key)
                        .await
                        .map_err(queue_error)?;
                }
                None => {
                    self.organization
                        .enqueue_using(connection, input)
                        .await
                        .map_err(queue_error)?;
                }
            }
            Ok(())
        })
    }

    fn evaluate_fit_if_absent<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a EvaluateFitInput,
        key: &'a str,
    ) -> EnqueuedIfAbsent<'a> {
        Box::pin(async move {
            self.evaluate
                .enqueue_if_absent_using(connection, input, key)
                .await
                .map_err(queue_error)
        })
    }

    fn evaluate_fits_if_absent<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        tasks: &'a [(EvaluateFitInput, String)],
    ) -> EnqueuedOfMany<'a> {
        Box::pin(async move {
            let written = self
                .evaluate
                .enqueue_if_absent_multi_using(&mut *connection, tasks)
                .await
                .map_err(queue_error)?;
            if usize::try_from(written) == Ok(tasks.len()) {
                return Ok(tasks.iter().map(|(task, _)| task.application_id).collect());
            }
            // A live task held some keys. The statement only counts, so read back the rows this
            // transaction wrote.
            let keys: Vec<&str> = tasks.iter().map(|(_, key)| key.as_str()).collect();
            let found: Vec<String> = sqlx::query_scalar(
                "SELECT input -> 'step_input' ->> 'application_id' FROM underway.task
                 WHERE task_queue_name = $1 AND state = 'pending' AND concurrency_key = ANY($2)
                   AND xmin = pg_current_xact_id()::xid",
            )
            .bind(EVALUATE_FIT_QUEUE)
            .bind(&keys)
            .fetch_all(connection)
            .await?;
            Ok(found.iter().filter_map(|id| id.parse().ok()).collect())
        })
    }

    fn rescore_applications<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        children: &'a [(EvaluateFitInput, String)],
    ) -> Enqueued<'a> {
        Box::pin(async move {
            self.rescore_application
                .enqueue_unless_unstarted_multi_using(connection, children)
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

const RESCORE_SWEEP_JOB: &str = "fit.reconcile_rescore_runs";
const RESCORE_SWEEP_SCHEDULE: &str = "0 * * * * *[UTC]";

#[derive(Clone, Serialize, Deserialize)]
struct ReconcileRescoreRuns {}

const DIGEST_SWEEP_JOB: &str = "fit.reconcile_embedding_digests";
const DIGEST_SWEEP_SCHEDULE: &str = "0 17 * * * *[UTC]";

#[derive(Clone, Serialize, Deserialize)]
struct ReconcileEmbeddingDigests {}

/// Adds the hourly look for scores of another embedding configuration.
pub(crate) async fn add_digest_sweep(
    supervisor: &mut Supervisor,
    pool: PgPool,
    queues: ResumeQueues,
) -> Result<(), crate::WorkerError> {
    let sweep_pool = pool.clone();
    let job = Job::builder()
        .step(move |_, ReconcileEmbeddingDigests {}| {
            let pool = sweep_pool.clone();
            let queues = queues.clone();
            async move {
                ats_core::calibration::configuration::reconcile_embedding_digests(&pool, &queues)
                    .await
                    .map_err(|_| {
                        underway::task::Error::Retryable("the digest sweep needs a retry".into())
                    })?;
                To::done()
            }
        })
        .name(DIGEST_SWEEP_JOB)
        .pool(pool)
        .build()
        .await?;
    let schedule = DIGEST_SWEEP_SCHEDULE
        .parse()
        .map_err(|_| crate::WorkerError::Schedule)?;
    job.schedule(&schedule, &ReconcileEmbeddingDigests {})
        .await?;
    supervisor.add(DIGEST_SWEEP_JOB, &job);
    Ok(())
}

/// Adds `reconcile_rescore_runs` with its schedule.
pub(crate) async fn add_rescore_sweep(
    supervisor: &mut Supervisor,
    pool: PgPool,
    queues: ResumeQueues,
    clock: Arc<dyn Clock>,
) -> Result<(), crate::WorkerError> {
    let sweep_pool = pool.clone();
    let job = Job::builder()
        .step(move |_, ReconcileRescoreRuns {}| {
            let pool = sweep_pool.clone();
            let queues = queues.clone();
            let clock = clock.clone();
            async move {
                ats_core::calibration::recovery::reconcile_rescore_runs(
                    &pool,
                    &queues,
                    clock.as_ref(),
                )
                .await
                .map_err(|_| {
                    underway::task::Error::Retryable("the re-score sweep needs a retry".into())
                })?;
                To::done()
            }
        })
        .name(RESCORE_SWEEP_JOB)
        .pool(pool)
        .build()
        .await?;
    let schedule = RESCORE_SWEEP_SCHEDULE
        .parse()
        .map_err(|_| crate::WorkerError::Schedule)?;
    job.schedule(&schedule, &ReconcileRescoreRuns {}).await?;
    supervisor.add(RESCORE_SWEEP_JOB, &job);
    Ok(())
}

/// The running resume jobs.
pub struct ResumeWorkers {
    queues: ResumeQueues,
    parse: Job<ParseResumeInput, ()>,
    purge: Job<PurgeAiDerivedInput, ()>,
    evaluate: Job<EvaluateFitInput, ()>,
    reevaluate: Job<ReevaluateFitInput, ()>,
    explain: Job<ExplainFitInput, ()>,
    rescore_job: Job<RescoreJobInput, ()>,
    rescore_application: Job<EvaluateFitInput, ()>,
    recover: Job<RescoreJobInput, ()>,
    organization: Job<RescoreOrganizationInput, ()>,
    recover_resumes: Arc<RecoverResumesJob>,
}

/// Builds `resumes.recover`. A task enqueues its continuation on this same job; the weak
/// reference avoids a cycle.
async fn recover_job(
    pool: PgPool,
    jobs: Arc<ResumeJobs>,
) -> Result<Arc<RecoverResumesJob>, underway::job::Error> {
    let job_ref = Arc::new(OnceLock::<Weak<RecoverResumesJob>>::new());
    let continuation = job_ref.clone();
    let job = Arc::new(
        Job::builder()
            .step(move |_, input: RecoverResumesInput| {
                let (jobs, continuation) = (jobs.clone(), continuation.clone());
                async move {
                    if let Some(next) = jobs.recover(input).await.map_err(retry)? {
                        let failed = || retry(ats_core::resumes::job::Retry);
                        let job = continuation
                            .get()
                            .and_then(Weak::upgrade)
                            .ok_or_else(failed)?;
                        job.enqueue(&next).await.map_err(|_| failed())?;
                    }
                    To::done()
                }
            })
            .name(RECOVER_RESUMES_QUEUE)
            .pool(pool)
            .build()
            .await?,
    );
    job_ref
        .set(Arc::downgrade(&job))
        .expect("new job reference");
    Ok(job)
}

impl ResumeWorkers {
    pub(crate) async fn build(
        pool: PgPool,
        jobs: impl FnOnce(Arc<dyn ResumeQueue>) -> (ResumeJobs, FitJobs),
    ) -> Result<Self, crate::WorkerError> {
        let queues = ResumeQueues::build(pool.clone()).await?;
        let (jobs, fit) = jobs(Arc::new(queues.clone()));
        let (jobs, fit) = (Arc::new(jobs), Arc::new(fit));
        let recover_resumes = recover_job(pool.clone(), jobs.clone()).await?;
        let schedule = RECOVER_RESUMES_SCHEDULE
            .parse()
            .map_err(|_| crate::WorkerError::Schedule)?;
        recover_resumes
            .schedule(&schedule, &RecoverResumesInput::default())
            .await?;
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
            .pool(pool.clone())
            .build()
            .await?;
        let step = fit.clone();
        let evaluate = Job::builder()
            .step(move |_, input: EvaluateFitInput| {
                let fit = step.clone();
                async move {
                    fit.evaluate(input)
                        .await
                        .map_err(|error| underway::task::Error::Retryable(error.to_string()))?;
                    To::done()
                }
            })
            .retry_policy(fit_retry_policy())
            .name(EVALUATE_FIT_QUEUE)
            .pool(pool.clone())
            .build()
            .await?;
        let step = fit.clone();
        let turns = Arc::new(ExplanationTurns::default());
        let explain = Job::builder()
            .step(move |_, input: ExplainFitInput| {
                let (fit, turns) = (step.clone(), turns.clone());
                async move {
                    fit.explain_in_turn(&turns, input)
                        .await
                        .map_err(|error| underway::task::Error::Retryable(error.to_string()))?;
                    To::done()
                }
            })
            .retry_policy(fit_retry_policy())
            .name(EXPLAIN_FIT_QUEUE)
            .pool(pool.clone())
            .build()
            .await?;
        let step = fit.clone();
        let rescore_job = Job::builder()
            .step(move |_, input: RescoreJobInput| {
                let fit = step.clone();
                async move {
                    ats_core::calibration::rescore::enqueue_fanout(&fit, input)
                        .await
                        .map_err(|error| underway::task::Error::Retryable(error.to_string()))?;
                    To::done()
                }
            })
            .retry_policy(fit_retry_policy())
            .name(RESCORE_JOB_QUEUE)
            .pool(pool.clone())
            .build()
            .await?;
        let step = fit.clone();
        let organization = Job::builder()
            .step(move |_, input: RescoreOrganizationInput| {
                let fit = step.clone();
                async move {
                    ats_core::calibration::configuration::rescore_organization(&fit, input)
                        .await
                        .map_err(|error| underway::task::Error::Retryable(error.to_string()))?;
                    To::done()
                }
            })
            .retry_policy(fit_retry_policy())
            .name(RESCORE_ORGANIZATION_QUEUE)
            .pool(pool.clone())
            .build()
            .await?;
        let step = fit.clone();
        let recover = Job::builder()
            .step(move |_, input: RescoreJobInput| {
                let fit = step.clone();
                async move {
                    ats_core::calibration::recovery::recover(&fit, input)
                        .await
                        .map_err(|error| underway::task::Error::Retryable(error.to_string()))?;
                    To::done()
                }
            })
            .retry_policy(recover_retry_policy())
            .name(RECOVER_RESCORE_QUEUE)
            .pool(pool.clone())
            .build()
            .await?;
        let step = fit.clone();
        let rescore_application = Job::builder()
            .step(move |_, input: EvaluateFitInput| {
                let fit = step.clone();
                async move {
                    fit.rescore(input)
                        .await
                        .map_err(|error| underway::task::Error::Retryable(error.to_string()))?;
                    To::done()
                }
            })
            .retry_policy(fit_retry_policy())
            .name(RESCORE_APPLICATION_QUEUE)
            .pool(pool.clone())
            .build()
            .await?;
        let reevaluate = Job::builder()
            .step(move |_, input: ReevaluateFitInput| {
                let fit = fit.clone();
                async move {
                    fit.reevaluate(input)
                        .await
                        .map_err(|error| underway::task::Error::Retryable(error.to_string()))?;
                    To::done()
                }
            })
            .retry_policy(fit_retry_policy())
            .name(REEVALUATE_FIT_QUEUE)
            .pool(pool)
            .build()
            .await?;
        Ok(Self {
            queues,
            organization,
            recover,
            parse,
            purge,
            evaluate,
            reevaluate,
            explain,
            rescore_job,
            rescore_application,
            recover_resumes,
        })
    }

    /// The `resumes.recover` job, for enqueueing a run outside its schedule.
    pub fn recover(&self) -> &RecoverResumesJob {
        &self.recover_resumes
    }

    /// Hands the jobs to `supervisor`, each with its concurrency limit.
    pub(crate) fn supervise(&self, supervisor: &mut Supervisor) {
        supervisor.add_capped(PARSE_RESUME_QUEUE, &self.parse, PARSE_CONCURRENCY);
        supervisor.add_capped(PURGE_AI_DERIVED_QUEUE, &self.purge, PURGE_CONCURRENCY);
        supervisor.add_capped(EVALUATE_FIT_QUEUE, &self.evaluate, EVALUATION_CONCURRENCY);
        supervisor.add_capped(EXPLAIN_FIT_QUEUE, &self.explain, EXPLANATION_CONCURRENCY);
        supervisor.add_capped(
            REEVALUATE_FIT_QUEUE,
            &self.reevaluate,
            REEVALUATION_CONCURRENCY,
        );
        supervisor.add_capped(
            RESCORE_JOB_QUEUE,
            &self.rescore_job,
            REEVALUATION_CONCURRENCY,
        );
        supervisor.add_capped(
            RESCORE_APPLICATION_QUEUE,
            &self.rescore_application,
            EVALUATION_CONCURRENCY,
        );
        supervisor.add_capped(
            RECOVER_RESCORE_QUEUE,
            &self.recover,
            REEVALUATION_CONCURRENCY,
        );
        supervisor.add_capped(
            RESCORE_ORGANIZATION_QUEUE,
            &self.organization,
            REEVALUATION_CONCURRENCY,
        );
        supervisor.add(RECOVER_RESUMES_QUEUE, &self.recover_resumes);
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
