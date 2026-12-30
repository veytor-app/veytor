//! The jobs of the synthetic detector (analytics and spam spec §§8.1 and 8.3): the detection of
//! one application, and the hourly sweep of network marks.

use std::sync::Arc;
use std::time::Duration;

use ats_core::ai::Clock;
use ats_core::candidates::identity::DigestKeys;
use ats_core::spam::detect::{self, DETECT_QUEUE, DetectInput};
use ats_core::spam::network::{self, SWEEP_QUEUE};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use underway::{Job, To};

use crate::{WorkerError, supervisor::Supervisor};

/// The detections one server runs at a time. Those of one unit take turns in the database.
pub const DETECT_CONCURRENCY: usize = 2;

/// How long a detection waits for a lock before its run is retried.
const LOCK_TIMEOUT: Duration = Duration::from_secs(5);

const SWEEP_SCHEDULE: &str = "0 15 * * * *[UTC]";

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Tick {}

pub(crate) async fn add(
    supervisor: &mut Supervisor,
    pool: PgPool,
    clock: Arc<dyn Clock>,
    keys: DigestKeys,
) -> Result<(), WorkerError> {
    let (detect_pool, detect_clock) = (pool.clone(), clock.clone());
    let job = Job::builder()
        .step(move |_, input: DetectInput| {
            let (pool, clock) = (detect_pool.clone(), detect_clock.clone());
            let keys = keys.clone();
            async move {
                detect::run(&pool, &keys, input, clock.now(), LOCK_TIMEOUT)
                    .await
                    .map_err(|_| {
                        underway::task::Error::Retryable("detecting spam failed".into())
                    })?;
                To::done()
            }
        })
        .name(DETECT_QUEUE)
        .pool(pool.clone())
        .build()
        .await?;
    supervisor.add_capped(DETECT_QUEUE, &job, DETECT_CONCURRENCY);

    let sweep_pool = pool.clone();
    let sweep = Job::builder()
        .step(move |_, Tick {}| {
            let (pool, clock) = (sweep_pool.clone(), clock.clone());
            async move {
                network::sweep(&pool, clock.now()).await.map_err(|_| {
                    underway::task::Error::Retryable("sweeping network marks failed".into())
                })?;
                To::done()
            }
        })
        .name(SWEEP_QUEUE)
        .pool(pool)
        .build()
        .await?;
    let schedule = SWEEP_SCHEDULE.parse().map_err(|_| WorkerError::Schedule)?;
    sweep.schedule(&schedule, &Tick {}).await?;
    supervisor.add(SWEEP_QUEUE, &sweep);
    Ok(())
}
