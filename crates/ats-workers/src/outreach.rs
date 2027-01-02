//! Privacy notice delivery and hourly recovery for imported candidates.
use crate::{Supervisor, WorkerError};
use ats_core::outreach::template_check::TemplateCheck;
use ats_core::repo::outreach::notice::{Backstop, Input, QUEUE};
use ats_core::repo::outreach::template_checks;
use underway::{Job, To};

pub const SWEEP: &str = "outreach.privacy_notice_sweep";

pub(crate) async fn start(
    supervisor: &mut Supervisor,
    backstop: Backstop,
) -> Result<(), WorkerError> {
    let delivery = backstop.clone();
    let job = Job::builder()
        .step(move |_, input: Input| {
            let delivery = delivery.clone();
            async move {
                delivery.deliver(input).await.map_err(|_| {
                    underway::task::Error::Retryable("outreach notice delivery failed".into())
                })?;
                To::done()
            }
        })
        .name(QUEUE)
        .pool(backstop.pool.clone())
        .build()
        .await?;
    let pool = backstop.pool.clone();
    let sweep = Job::builder()
        .step(move |_, _: ()| {
            let backstop = backstop.clone();
            async move {
                backstop.sweep().await.map_err(|_| {
                    underway::task::Error::Retryable("outreach notice recovery failed".into())
                })?;
                To::done()
            }
        })
        .name(SWEEP)
        .pool(pool)
        .build()
        .await?;
    sweep
        .schedule(
            &"0 0 * * * *[UTC]"
                .parse()
                .map_err(|_| WorkerError::Schedule)?,
            &(),
        )
        .await?;
    supervisor.add(QUEUE, &job);
    supervisor.add(SWEEP, &sweep);
    Ok(())
}

pub(crate) async fn start_template_check(
    supervisor: &mut Supervisor,
    check: TemplateCheck,
) -> Result<(), WorkerError> {
    let pool = check.pool.clone();
    let job = Job::builder()
        .step(move |_, input: template_checks::Input| {
            let check = check.clone();
            async move {
                check.run(input).await.map_err(|_| {
                    underway::task::Error::Retryable("outreach template check failed".into())
                })?;
                To::done()
            }
        })
        .name(template_checks::QUEUE)
        .pool(pool)
        .build()
        .await?;
    supervisor.add_capped(template_checks::QUEUE, &job, 1);
    Ok(())
}
