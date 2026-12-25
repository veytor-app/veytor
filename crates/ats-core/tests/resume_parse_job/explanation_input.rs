//! The current input of an explanation, and the approved title of a job (resume matching spec
//! §§7.9, 7.10).

use ats_core::ai::{
    CredentialResolver, EndpointSource, ProviderConfig, ProviderKind, StaticCredentialResolver,
};
use ats_core::fit::current_explanation_input;
use ats_core::secret::Secret;

use super::*;

impl Fixture {
    async fn run(&self, statement: &str) {
        let mut tx = self.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(statement).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }
}

#[tokio::test]
async fn the_current_input_follows_the_resume_and_the_job() {
    let f = fixture().await;
    let document = f.document(RESUME, None).await;
    let owner: Uuid = f.sql("SELECT id FROM users LIMIT 1").await;
    let application = insert_application(
        &f.pool,
        f.org,
        f.unit,
        f.candidate,
        UserId::from_uuid(owner),
        f.now,
    )
    .await
    .application_id;
    f.run(&format!(
        "UPDATE applications SET resume_document_id = '{document}' WHERE id = '{application}'"
    ))
    .await;
    let resolver = StaticCredentialResolver::new(ProviderConfig {
        provider: ProviderKind::Fake,
        base_url: None,
        endpoint_source: EndpointSource::Operator,
        model: "fake-model".to_owned(),
        api_key: Secret::default(),
        embedding_model: Some("fake-embed".to_owned()),
        account_generation: None,
    });
    let input = async || {
        let mut tx = testing::tenant_tx(&f.pool, f.org).await;
        let support = resolver.embedding_support(&mut tx, false).await.unwrap();
        let keys = testing::digest_keys();
        current_explanation_input(&mut tx, &keys, &support, f.unit, application)
            .await
            .unwrap()
    };
    assert_eq!(input().await, None, "no succeeded parse yet");

    f.consent(ConsentAction::Granted).await;
    let parse = f.eligible(document).await[0];
    f.jobs.parse(parse).await.expect("the job");
    let first = input().await.expect("a current input");
    assert_eq!(first.resume_parse_id, parse.parse_id);
    assert_eq!(input().await, Some(first));

    f.run("UPDATE jobs SET description = description || ' and more'")
        .await;
    let changed = input().await.expect("a current input");
    assert_ne!(changed.input_hash, first.input_hash);
}

#[tokio::test]
async fn a_draft_edit_leaves_the_approved_title() {
    let f = fixture().await;
    let owner: Uuid = f.sql("SELECT id FROM users LIMIT 1").await;
    insert_application(
        &f.pool,
        f.org,
        f.unit,
        f.candidate,
        UserId::from_uuid(owner),
        f.now,
    )
    .await;
    f.run("UPDATE jobs SET status = 'open', title = 'Approved title', opened_at = now()")
        .await;
    f.run("UPDATE jobs SET status = 'draft'").await;
    f.run("UPDATE jobs SET title = 'Draft title'").await;
    let approved: String = f.sql("SELECT approved_title FROM jobs").await;
    assert_eq!(approved, "Approved title");
}
