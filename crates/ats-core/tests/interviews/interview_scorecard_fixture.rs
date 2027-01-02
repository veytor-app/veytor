//! Interview tests exercise the public panel writers and watch decision tables for changes.

use ats_core::ids::{JobId, OrganizationId};
use ats_core::interviews::transcripts::{Access, Upload};
use ats_core::jobs::{self, JobStatus, drafts::AttributeInput};
use ats_core::repo::candidates::CreatedBy;
use ats_core::scorecards::{PanelChange, panel, templates};
use ats_core::tenancy::TenantTx;
use ats_core::testing;
use jiff::Timestamp;
use sqlx::PgPool;

pub fn decision_digest() -> testing::TenantDigest {
    let mut watched = vec![
        "applications".into(),
        "stage_transitions".into(),
        "application_fit_evaluations".into(),
    ];
    watched.extend(
        ats_core::privacy::registry::PROVIDERS
            .iter()
            .flat_map(|provider| provider.tables())
            .filter(|table| table.starts_with("scorecard_"))
            .map(|table| table.to_string()),
    );
    assert!(watched.len() > 3);
    testing::TenantDigest::for_tables(watched)
}

pub async fn request(
    pool: &PgPool,
    org: OrganizationId,
    job: JobId,
    access: Access,
    upload: &Upload,
    now: Timestamp,
) -> TenantTx {
    jobs::testing::set_job_status(pool, job, JobStatus::Open, now).await;
    let mut tx = testing::tenant_tx(pool, org).await;
    templates::put(
        &mut tx,
        access.unit,
        job,
        upload.stage,
        vec![AttributeInput {
            id: Some(uuid::Uuid::new_v4()),
            name: "Communication".into(),
            description: String::new(),
            criterion_id: None,
        }],
        now,
    )
    .await
    .unwrap();
    panel::set(
        &mut tx,
        access.unit,
        change(access, upload, now, vec![access.user]),
    )
    .await
    .unwrap();
    tx
}

pub async fn remove(tx: &mut TenantTx, access: Access, upload: &Upload, now: Timestamp) {
    panel::set(tx, access.unit, change(access, upload, now, Vec::new()))
        .await
        .unwrap();
}

fn change(
    access: Access,
    upload: &Upload,
    now: Timestamp,
    user_ids: Vec<ats_core::ids::UserId>,
) -> PanelChange {
    PanelChange {
        application: upload.application,
        stage: upload.stage,
        user_ids,
        requested_by: CreatedBy::User(access.user),
        at: now,
        trace_id: None,
    }
}
