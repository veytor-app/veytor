//! Stage order is preserved through inserts, reorders, archival, and rebalancing.

use ats_core::db;
use ats_core::ids::{BusinessUnitId, JobId, OrganizationId, PipelineStageId};
use ats_core::pipeline::stages::{self, StagePatch};
use ats_core::repo::pipeline::list_stages;
use ats_core::testing::{self, TestDatabase};
use jiff::Timestamp;
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use sqlx::PgPool;
use uuid::Uuid;

async fn world() -> (TestDatabase, PgPool, OrganizationId, BusinessUnitId, JobId) {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, unit) = testing::create_organization(&pool, "stage-order").await;
    let job = JobId::from_uuid(testing::pipeline::insert_job(&pool, org, unit).await);
    (database, pool, org, unit, job)
}

fn after(model: &[Uuid], index: usize) -> Option<PipelineStageId> {
    index
        .checked_sub(1)
        .map(|before| PipelineStageId::from_uuid(model[before]))
}

#[test]
fn stage_write_sequences_follow_a_reference_list() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (_database, pool, org, unit, job) = runtime.block_on(world());
    let input = prop::collection::vec((0_u8..3, any::<usize>(), any::<usize>()), 1..=200);
    let mut runner = TestRunner::new(Config::with_cases(32));
    runner
        .run(&input, |operations| {
            runtime.block_on(async {
                let now = Timestamp::UNIX_EPOCH;
                let mut tx = testing::tenant_tx(&pool, org).await;
                let mut model = Vec::new();
                for (operation, index, destination) in operations {
                    match operation {
                        0 if model.len() < 20 => {
                            let index = index % (model.len() + 1);
                            let stage = stages::create(
                                &mut tx,
                                unit,
                                job,
                                "Review",
                                after(&model, index),
                                now,
                            )
                            .await
                            .unwrap();
                            model.insert(index, stage.id);
                        }
                        1 if !model.is_empty() => {
                            let stage = model.remove(index % model.len());
                            let destination = destination % (model.len() + 1);
                            stages::update(
                                &mut tx,
                                unit,
                                job,
                                PipelineStageId::from_uuid(stage),
                                StagePatch {
                                    name: None,
                                    after_stage_id: Some(after(&model, destination)),
                                    entry_automations: None,
                                    expected_entry_automations: None,
                                },
                                now,
                            )
                            .await
                            .unwrap();
                            model.insert(destination, stage);
                        }
                        2 if model.len() > 1 => {
                            let stage = model.remove(index % model.len());
                            stages::archive(
                                &mut tx,
                                unit,
                                job,
                                PipelineStageId::from_uuid(stage),
                                now,
                            )
                            .await
                            .unwrap();
                        }
                        _ => {}
                    }
                    let stored = list_stages(&mut tx, unit, job, false).await.unwrap();
                    prop_assert_eq!(
                        stored.iter().map(|stage| stage.id).collect::<Vec<_>>(),
                        &model[..]
                    );
                    prop_assert!(
                        stored.iter().all(|stage| {
                            !stage.position.is_empty()
                                && stage.position.len() <= 32
                                && stage
                                    .position
                                    .bytes()
                                    .all(|byte| byte.is_ascii_alphanumeric())
                                && !stage.position.ends_with('0')
                        }),
                        "each active position must be a bounded fractional key"
                    );
                    prop_assert!(
                        stored
                            .windows(2)
                            .all(|pair| pair[0].position < pair[1].position)
                    );
                }
                Ok(())
            })
        })
        .unwrap();
    runtime.block_on(pool.close());
}

#[tokio::test]
async fn inserting_at_the_same_position_one_thousand_times_preserves_order() {
    let (_database, pool, org, unit, job) = world().await;
    let mut tx = testing::tenant_tx(&pool, org).await;
    let now = Timestamp::UNIX_EPOCH;
    let anchor = stages::create(&mut tx, unit, job, "Anchor", None, now)
        .await
        .unwrap();
    let mut previous = stages::create(
        &mut tx,
        unit,
        job,
        "Review",
        Some(PipelineStageId::from_uuid(anchor.id)),
        now,
    )
    .await
    .unwrap();
    let mut rebalanced = false;
    for _ in 0..1000 {
        let next = stages::create(
            &mut tx,
            unit,
            job,
            "Review",
            Some(PipelineStageId::from_uuid(anchor.id)),
            now,
        )
        .await
        .unwrap();
        let current = list_stages(&mut tx, unit, job, false).await.unwrap();
        assert_eq!(
            current.iter().map(|stage| stage.id).collect::<Vec<_>>(),
            [anchor.id, next.id, previous.id]
        );
        assert!(current.iter().all(|stage| stage.position.len() <= 32));
        rebalanced |= current[0].position != anchor.position;
        stages::archive(
            &mut tx,
            unit,
            job,
            PipelineStageId::from_uuid(previous.id),
            now,
        )
        .await
        .unwrap();
        previous = next;
    }
    assert!(rebalanced, "the repeated inserts must exercise rebalancing");
    tx.commit().await.unwrap();
}
