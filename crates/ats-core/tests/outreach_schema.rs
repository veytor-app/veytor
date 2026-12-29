use ats_core::{db, testing::TestDatabase};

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
                             'outreach_sequences', 'outreach_link_key_revocations')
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
        ]
    );
}
