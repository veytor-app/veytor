use ats_core::{db, testing::TestDatabase};

#[tokio::test]
async fn outreach_whatsapp_steps_require_a_readable_template() {
    use serde_json::json;

    let db = TestDatabase::create().await;
    let pool = db::connect(&db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let valid = json!({"name":"intro","language":"en_US","parameters":["{first_name}"]});
    for (template, expected) in [
        (json!({}), false),
        (json!({"name":"intro","language":"en_US"}), false),
        (
            json!({"name":"intro","language":"en_US","parameters":[42]}),
            false,
        ),
        (json!({"name":"","language":"en_US","parameters":[]}), false),
        (
            json!({"name":"intro","language":"en_US","parameters":[],"extra":true}),
            false,
        ),
        (valid, true),
    ] {
        let steps = json!([{"id":uuid::Uuid::new_v4(),"wait_days":0,"channel":"whatsapp",
            "whatsapp_template":template}]);
        let accepted: bool = sqlx::query_scalar("SELECT outreach_steps_valid($1)")
            .bind(&steps)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(accepted, expected, "{template}");
    }
}

#[tokio::test]
async fn outreach_tables_force_tenant_isolation() {
    let db = TestDatabase::create().await;
    let pool = db::connect(&db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let tables = sqlx::query_scalar::<_, String>(
        "SELECT c.relname::text FROM pg_class c
         JOIN pg_policy p ON p.polrelid = c.oid
         WHERE c.relnamespace = 'public'::regnamespace
           AND c.relrowsecurity AND c.relforcerowsecurity
           AND p.polname = 'tenant_isolation'
           AND c.relname IN ('candidate_sourcing_profiles', 'job_prospects',
                             'outreach_sequences', 'outreach_link_key_revocations',
                             'outreach_template_checks')
         ORDER BY c.relname",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        tables,
        [
            "candidate_sourcing_profiles",
            "job_prospects",
            "outreach_link_key_revocations",
            "outreach_sequences",
            "outreach_template_checks",
        ]
    );
}
