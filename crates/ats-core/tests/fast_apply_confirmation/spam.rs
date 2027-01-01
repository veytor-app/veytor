use super::*;
use ats_core::ai::FakeProvider;
use ats_core::resumes::{fixtures, job::ResumeJobs};
use ats_core::secret::Secret;
use ats_core::spam::detect::{self, DetectInput};
use ats_core::storage::{ContentKind, LocalFsObjectStore, ObjectKey, ObjectStore};
use ats_core::testing::ai_feature::fake_gateway;
use std::time::Duration;

#[path = "../resume_parse_job/extraction.rs"]
mod extraction;

async fn detections(f: &Fixture) -> Vec<DetectInput> {
    let inputs: Vec<sqlx::types::Json<DetectInput>> = sqlx::query_scalar(
        "DELETE FROM underway.task WHERE task_queue_name = 'spam.detect' RETURNING input->'step_input'",
    )
    .fetch_all(&f.pool)
    .await
    .unwrap();
    inputs.into_iter().map(|input| input.0).collect()
}

async fn detect_all(f: &Fixture, inputs: &[DetectInput]) {
    for input in inputs {
        detect::run(&f.pool, &f.keys, *input, now(), Duration::from_secs(5))
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn public_confirmations_cluster_after_text_parses_without_staff_selection() {
    let f = fixture().await;
    let files = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::new(now()).holding(Duration::from_secs(60)));
    let store = Arc::new(LocalFsObjectStore::new(
        files.path().to_owned(),
        Secret::new(vec![7; 32]),
        1 << 20,
        clock.clone(),
    ));
    let fake = Arc::new(FakeProvider::new());
    fixtures::register_fixtures(&fake);
    let jobs = ResumeJobs {
        pool: f.pool.clone(),
        keys: f.keys.clone(),
        gateway: fake_gateway(fake, clock.clone()).with_authorization_pool(f.pool.clone()),
        store: Some(store.clone()),
        extractor: Arc::new(extraction::BytesAsText),
        images: Arc::new(extraction::SameImage),
        queue: Arc::new(f.resumes.clone()),
        clock,
        lock_timeout: Duration::from_secs(5),
    };
    let mut applications = Vec::new();
    for (index, file) in ['a', 'b', 'c', 'd'].into_iter().enumerate() {
        let email = format!("person{index}@example.test");
        let consent = ticked(&f, Purpose::AiScoring).await;
        let id = f
            .submit_with(&email, "New Person", file, &[], vec![consent])
            .await;
        f.confirm(&f.session(id).await, id).await.unwrap();
        let application: Uuid = f
            .scalar(&format!(
                "SELECT application_id FROM application_submissions WHERE id = '{id}'"
            ))
            .await;
        applications.push(application);
        let key: String = f
            .scalar(&format!(
                "SELECT object_key FROM candidate_documents WHERE application_id = '{application}'"
            ))
            .await;
        let subject = if index == 3 { "music" } else { "engineering" };
        let words = (0..100)
            .map(|n| format!("{subject}{n}"))
            .collect::<Vec<_>>()
            .join(" ");
        let text = format!("%PDF-1.4\nVEYTOR-RESUME-FIXTURE 1\n{words}");
        store
            .put(
                &ObjectKey::parse_stored(&key).unwrap(),
                text.as_bytes(),
                ContentKind::Pdf,
            )
            .await
            .unwrap();
    }
    assert_eq!(
        f.count("applications WHERE resume_document_id IS NOT NULL")
            .await,
        0
    );
    assert_eq!(
        f.scalar::<i64>("SELECT count(DISTINCT candidate_id) FROM application_submissions")
            .await,
        4
    );
    let initial = detections(&f).await;
    assert_eq!(initial.len(), 4);
    detect_all(&f, &initial).await;
    assert_eq!(f.count("resume_fingerprints").await, 0);

    let parses = f.resumes.take_parses();
    assert_eq!(parses.len(), 4);
    for parse in parses {
        jobs.parse(parse).await.unwrap();
    }
    assert_eq!(f.count("resume_parses WHERE status = 'succeeded'").await, 4);
    let after_parse = detections(&f).await;
    assert_eq!(after_parse.len(), 4);
    for application in &applications {
        assert!(after_parse.contains(&DetectInput {
            organization_id: f.org.as_uuid(),
            business_unit_id: f.unit.as_uuid(),
            application_id: *application,
        }));
    }
    detect_all(&f, &after_parse).await;
    let mut expected = applications[..3].to_vec();
    expected.sort_unstable();
    assert_eq!(f.count("spam_clusters").await, 1);
    let revision: i32 = f.scalar("SELECT revision FROM spam_clusters").await;
    for _ in 0..2 {
        assert_eq!(f.count("resume_fingerprints").await, 4);
        assert_eq!(f.count("spam_clusters").await, 1);
        assert_eq!(
            f.scalar::<i32>("SELECT revision FROM spam_clusters").await,
            revision
        );
        let members: Vec<Uuid> = f.scalar(
            "SELECT array_agg(application_id ORDER BY application_id) FROM spam_cluster_members"
        ).await;
        assert_eq!(members, expected);
        detect_all(&f, &after_parse).await;
    }
}
