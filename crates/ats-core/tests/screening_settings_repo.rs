//! ATS-008 S1a AC 1 on a real PostgreSQL 17 database, as a role that cannot bypass row-level
//! security: `messaging_channel_accounts` and `screening_question_sets` (async screening spec
//! §5.1, §5.2; ADR 0018 A1).
//!
//! - REL-01: every query of `repo::messaging_accounts` and `repo::screening_question_sets`
//!   filters on the organization (and the unit and job for a question set). Proven through the
//!   repository API in a transaction where row-level security lets every row through, so only
//!   the queries' own filters keep other organizations out; the test checks it ran every query.
//! - The schema: the closed sets, the shape of an account per kind, at most one active account
//!   per organization and kind, the ownership of a provider account and of a webhook secret
//!   across organizations, the fixed columns, a disabled account staying disabled, and a
//!   question set that belongs to a job of its own unit.

use ats_core::db;
use ats_core::ids::{BusinessUnitId, ChannelAccountId, JobId, OrganizationId, UserId};
use ats_core::jobs::testing as jobs_testing;
use ats_core::messaging::ChannelKind;
use ats_core::messaging::accounts::Templates;
use ats_core::messaging::screening::{self, CriterionInput, QuestionInput, ScreeningQuestion};
use ats_core::repo;
use ats_core::repo::messaging_accounts::{AccountChanges, AccountWriteError, NewStoredAccount};
use ats_core::testing::{self, TestDatabase};
use jiff::Timestamp;
use sqlx::PgPool;

fn now() -> Timestamp {
    "2026-12-16T10:00:00Z".parse().unwrap()
}

async fn migrated(test_db: &TestDatabase) -> PgPool {
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    let (superuser, bypass): (bool, bool) =
        sqlx::query_as("SELECT rolsuper, rolbypassrls FROM pg_roles WHERE rolname = current_user")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        !superuser && !bypass,
        "run as a role that cannot bypass RLS"
    );
    pool
}

struct World {
    a: OrganizationId,
    a1: BusinessUnitId,
    a2: BusinessUnitId,
    b: OrganizationId,
    b1: BusinessUnitId,
    job_a1: JobId,
    job_a2: JobId,
    job_b: JobId,
}

async fn world(pool: &PgPool) -> World {
    let (a, a1) = testing::create_organization(pool, "org-a").await;
    let a2 = testing::create_business_unit(pool, a, "second").await;
    let (b, b1) = testing::create_organization(pool, "org-b").await;
    let user = |org, email: &'static str| async move {
        testing::insert_user(pool, org, email, ats_core::auth::OrgRole::Owner, None).await
    };
    let (ua, ub): (UserId, UserId) = (
        user(a, "a@example.com").await,
        user(b, "b@example.com").await,
    );
    let (job_a1, _) = jobs_testing::insert_job(pool, a, a1, ua, "Cook", now()).await;
    let (job_a2, _) = jobs_testing::insert_job(pool, a, a2, ua, "Baker", now()).await;
    let (job_b, _) = jobs_testing::insert_job(pool, b, b1, ub, "Driver", now()).await;
    World {
        a,
        a1,
        a2,
        b,
        b1,
        job_a1,
        job_a2,
        job_b,
    }
}

fn whatsapp(id: ChannelAccountId, waba: &str, digest: u8) -> NewStoredAccount {
    NewStoredAccount {
        id,
        kind: ChannelKind::Whatsapp,
        display_name: "Main".to_owned(),
        sender_id: "109876543210".to_owned(),
        provider_account_id: waba.to_owned(),
        access_secret: vec![1; 40],
        webhook_secret: Some(vec![2; 40]),
        webhook_secret_digest: Some([digest; 32]),
        verify_token: Some(vec![3; 40]),
        templates: Templates::default(),
    }
}

fn sms(id: ChannelAccountId, sid: &str) -> NewStoredAccount {
    NewStoredAccount {
        id,
        kind: ChannelKind::Sms,
        display_name: "SMS".to_owned(),
        sender_id: "+15551230000".to_owned(),
        provider_account_id: sid.to_owned(),
        access_secret: vec![1; 40],
        webhook_secret: None,
        webhook_secret_digest: None,
        verify_token: None,
        templates: Templates::default(),
    }
}

fn questions() -> Vec<ScreeningQuestion> {
    screening::validate(vec![QuestionInput {
        text: "Why this role?".to_owned(),
        criteria: vec![CriterionInput {
            id: None,
            text: "Gives a reason".to_owned(),
        }],
        ..Default::default()
    }])
    .unwrap()
}

#[tokio::test]
async fn every_query_filters_on_the_organization_and_every_one_ran() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let w = world(&pool).await;
    let (own, theirs) = (ChannelAccountId::new(), ChannelAccountId::new());

    // Row-level security lets every row through: only the queries' own filters separate the
    // organizations.
    let mut tx = testing::tenant_tx(&pool, w.b).await;
    repo::messaging_accounts::insert(&mut tx, &whatsapp(theirs, "1001", 1), now())
        .await
        .unwrap();
    let foreign_questions = questions();
    let foreign_set =
        repo::screening_question_sets::save(&mut tx, w.b1, w.job_b, &foreign_questions, now())
            .await
            .unwrap()
            .unwrap();
    tx.commit().await.unwrap();
    let mut tx = testing::tenant_tx_without_row_level_security(&pool, w.a).await;
    repo::messaging_accounts::insert(
        &mut tx,
        &sms(own, concat!("AC", "00000000000000000000000000000001")),
        now(),
    )
    .await
    .unwrap();
    assert_eq!(
        repo::messaging_accounts::list(&mut tx).await.unwrap().len(),
        1
    );
    assert!(
        repo::messaging_accounts::get(&mut tx, own)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        repo::messaging_accounts::get(&mut tx, theirs)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        repo::messaging_accounts::get_for_update(&mut tx, theirs)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        repo::messaging_accounts::get_for_update(&mut tx, own)
            .await
            .unwrap()
            .is_some()
    );
    let changes = AccountChanges {
        display_name: Some("Taken over".to_owned()),
        bump_revision: true,
        ..Default::default()
    };
    assert!(
        repo::messaging_accounts::update(&mut tx, theirs, &changes, now())
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        repo::messaging_accounts::disable(&mut tx, theirs, now())
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        !repo::messaging_accounts::has_open_session(&mut tx, theirs)
            .await
            .unwrap()
    );
    // A question set of another organization's job is neither read nor written.
    assert!(
        repo::screening_question_sets::get(&mut tx, w.b1, w.job_b)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        repo::screening_question_sets::save(&mut tx, w.a1, w.job_a1, &questions(), now())
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        repo::screening_question_sets::get(&mut tx, w.a1, w.job_a1)
            .await
            .unwrap()
            .is_some()
    );
    // The foreign job already has a set. Its global job-ID constraint invokes the
    // conflict arm; the organization predicate must prevent updating it.
    assert!(
        repo::screening_question_sets::save(&mut tx, w.b1, w.job_b, &questions(), now())
            .await
            .unwrap()
            .is_none()
    );
    // The same job named under another unit of the same organization is not found either.
    assert!(
        repo::screening_question_sets::get(&mut tx, w.a2, w.job_a1)
            .await
            .unwrap()
            .is_none()
    );
    tx.commit().await.unwrap();

    let mut tx = testing::tenant_tx(&pool, w.b).await;
    assert_eq!(
        repo::screening_question_sets::get(&mut tx, w.b1, w.job_b)
            .await
            .unwrap(),
        Some(foreign_set)
    );
    tx.commit().await.unwrap();

    // The other organization's account is untouched.
    let other = testing::snapshot(&pool, "messaging_channel_accounts").await;
    assert_eq!(other.len(), 2);
    assert!(
        other
            .iter()
            .any(|row| row.contains(&theirs.to_string())
                && row.contains("\"display_name\":\"Main\""))
    );

    let ran = testing::recorded_queries();
    for query in repo::messaging_accounts::QUERIES
        .into_iter()
        .chain(repo::screening_question_sets::QUERIES)
    {
        assert!(ran.contains(query), "not exercised by this test:\n{query}");
    }
}

#[tokio::test]
async fn the_schema_checks_the_shape_of_an_account() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let w = world(&pool).await;
    let attempt = |sql: &'static str| {
        let pool = pool.clone();
        async move {
            let mut tx = testing::tenant_tx(&pool, w.a).await;
            let result =
                testing::try_execute(&mut tx, sql, w.a.as_uuid(), uuid::Uuid::new_v4()).await;
            drop(tx);
            result
        }
    };
    let insert = |columns: &'static str, values: &'static str| -> String {
        format!(
            "INSERT INTO messaging_channel_accounts (id, organization_id, display_name, sender_id,
                provider_account_id, access_secret, created_at, updated_at, {columns})
             SELECT $2, $1, 'x', '1', '2', decode(repeat('01', 40), 'hex'), now(), now(), {values}"
        )
    };
    for (what, sql) in [
        (
            "an unknown kind",
            insert("kind, adapter", "'telegram', 'whatsapp_cloud'"),
        ),
        (
            "the wrong adapter",
            insert("kind, adapter", "'sms', 'whatsapp_cloud'"),
        ),
        (
            "a WhatsApp account without a webhook secret",
            insert("kind, adapter", "'whatsapp', 'whatsapp_cloud'"),
        ),
        (
            "an SMS account with a verify token",
            insert(
                "kind, adapter, verify_token",
                "'sms', 'twilio', decode(repeat('01', 40), 'hex')",
            ),
        ),
        (
            "an SMS account with templates",
            insert(
                "kind, adapter, templates",
                "'sms', 'twilio', '{\"opening\":{}}'::jsonb",
            ),
        ),
        (
            "an unknown status",
            insert("kind, adapter, status", "'sms', 'twilio', 'paused'"),
        ),
        (
            "a plaintext-sized secret",
            insert(
                "kind, adapter, webhook_secret",
                "'sms', 'twilio', decode('0102', 'hex')",
            ),
        ),
        (
            "a templates value that is not an object",
            insert("kind, adapter, templates", "'sms', 'twilio', '[]'::jsonb"),
        ),
    ] {
        let sql: &'static str = Box::leak(sql.into_boxed_str());
        let err = attempt(sql).await.unwrap_err();
        assert!(err.starts_with("23514: "), "{what}: {err}");
    }
}

#[tokio::test]
async fn ownership_and_the_one_active_account_per_kind_are_unique_indexes() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let w = world(&pool).await;
    let insert = |org: OrganizationId, account: NewStoredAccount| {
        let pool = pool.clone();
        async move {
            let mut tx = testing::tenant_tx(&pool, org).await;
            let result = repo::messaging_accounts::insert(&mut tx, &account, now()).await;
            if result.is_ok() {
                tx.commit().await.unwrap();
            }
            result.map(|_| ())
        }
    };
    insert(w.a, whatsapp(ChannelAccountId::new(), "ABCD1", 1))
        .await
        .unwrap();
    // A second active account of the kind in the organization.
    assert!(matches!(
        insert(w.a, whatsapp(ChannelAccountId::new(), "ZZZ2", 9)).await,
        Err(AccountWriteError::ActiveExists)
    ));
    // Another organization: the same business account (in another case) or the same secret.
    assert!(matches!(
        insert(w.b, whatsapp(ChannelAccountId::new(), "abcd1", 5)).await,
        Err(AccountWriteError::ProviderAccountTaken)
    ));
    assert!(matches!(
        insert(w.b, whatsapp(ChannelAccountId::new(), "OTHER", 1)).await,
        Err(AccountWriteError::WebhookSecretTaken)
    ));
    insert(w.b, whatsapp(ChannelAccountId::new(), "OTHER", 5))
        .await
        .unwrap();
    // The same ID of another kind is another account.
    insert(w.b, sms(ChannelAccountId::new(), "ABCD1"))
        .await
        .unwrap();

    // A disabled account keeps its provider account: nobody else can take it, and the kind is
    // free for a new one.
    let mut tx = testing::tenant_tx(&pool, w.a).await;
    let first = repo::messaging_accounts::list(&mut tx)
        .await
        .unwrap()
        .remove(0);
    let disabled = repo::messaging_accounts::disable(&mut tx, first.id, now())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        disabled.verification_revision,
        first.verification_revision + 1
    );
    tx.commit().await.unwrap();
    let (c, _) = testing::create_organization(&pool, "org-c").await;
    assert!(matches!(
        insert(c, whatsapp(ChannelAccountId::new(), "abcd1", 7)).await,
        Err(AccountWriteError::ProviderAccountTaken)
    ));
    insert(w.a, whatsapp(ChannelAccountId::new(), "FRESH", 8))
        .await
        .unwrap();
}

#[tokio::test]
async fn the_kind_the_revision_and_a_disabled_status_never_go_back() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let w = world(&pool).await;
    let id = ChannelAccountId::new();
    let mut tx = testing::tenant_tx(&pool, w.a).await;
    repo::messaging_accounts::insert(&mut tx, &whatsapp(id, "ABCD1", 1), now())
        .await
        .unwrap();
    repo::messaging_accounts::disable(&mut tx, id, now())
        .await
        .unwrap()
        .unwrap();
    // Disabling twice changes nothing and bumps nothing.
    assert!(
        repo::messaging_accounts::disable(&mut tx, id, now())
            .await
            .unwrap()
            .is_none()
    );
    tx.commit().await.unwrap();
    let attempt = |sql: &'static str| {
        let pool = pool.clone();
        async move {
            let mut tx = testing::tenant_tx(&pool, w.a).await;
            let result = testing::try_execute(&mut tx, sql, id.as_uuid(), w.b.as_uuid()).await;
            drop(tx);
            result
        }
    };
    for sql in [
        "UPDATE messaging_channel_accounts SET kind = 'sms', adapter = 'twilio' WHERE id = $1 AND $2::uuid IS NOT NULL",
        "UPDATE messaging_channel_accounts SET organization_id = $2 WHERE id = $1",
        "UPDATE messaging_channel_accounts SET verification_revision = 1 WHERE id = $1 AND $2::uuid IS NOT NULL",
        "UPDATE messaging_channel_accounts SET status = 'active' WHERE id = $1 AND $2::uuid IS NOT NULL",
    ] {
        let err = attempt(sql).await.unwrap_err();
        assert!(
            err.starts_with("23000: ") || err.starts_with("42501: ") || err.starts_with("23514: "),
            "{sql}: {err}"
        );
    }
}

#[tokio::test]
async fn a_question_set_belongs_to_a_job_of_its_own_unit_and_is_unique_per_job() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let w = world(&pool).await;
    let mut tx = testing::tenant_tx(&pool, w.a).await;
    let first = repo::screening_question_sets::save(&mut tx, w.a1, w.job_a1, &questions(), now())
        .await
        .unwrap()
        .unwrap();
    let second = repo::screening_question_sets::save(&mut tx, w.a1, w.job_a1, &questions(), now())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.id, second.id, "one set per job, replaced in place");
    tx.commit().await.unwrap();
    assert_eq!(
        testing::snapshot(&pool, "screening_question_sets")
            .await
            .len(),
        1
    );

    let attempt = |sql: &'static str, first: uuid::Uuid, second: uuid::Uuid| {
        let pool = pool.clone();
        async move {
            let mut tx = testing::tenant_tx_without_row_level_security(&pool, w.a).await;
            let result = testing::try_execute(&mut tx, sql, first, second).await;
            drop(tx);
            result
        }
    };
    // The job's unit is another unit of the organization, or the job is another organization's.
    let err = attempt(
        "INSERT INTO screening_question_sets (id, organization_id, business_unit_id, job_id, questions, created_at, updated_at)
         SELECT gen_random_uuid(), j.organization_id, $2, j.id, '[{}]'::jsonb, now(), now()
         FROM jobs j WHERE j.id = $1",
        w.job_a2.as_uuid(),
        w.a1.as_uuid(),
    )
    .await
    .unwrap_err();
    assert!(err.starts_with("23503: "), "{err}");
    let err = attempt(
        "INSERT INTO screening_question_sets (id, organization_id, business_unit_id, job_id, questions, created_at, updated_at)
         SELECT gen_random_uuid(), $2, j.business_unit_id, j.id, '[{}]'::jsonb, now(), now()
         FROM jobs j WHERE j.id = $1",
        w.job_b.as_uuid(),
        w.a.as_uuid(),
    )
    .await
    .unwrap_err();
    assert!(err.starts_with("23503: "), "{err}");
    // Zero or eleven questions, a value that is not an array, and a moved job.
    for (questions, job) in [("'[]'", w.job_a2), ("'{}'", w.job_a2)] {
        let sql: &'static str = Box::leak(
            format!(
                "INSERT INTO screening_question_sets (id, organization_id, business_unit_id, job_id, questions, created_at, updated_at)
                 SELECT gen_random_uuid(), j.organization_id, j.business_unit_id, j.id, {questions}::jsonb, now(), now()
                 FROM jobs j WHERE j.id = $1 AND $2::uuid IS NOT NULL"
            )
            .into_boxed_str(),
        );
        let err = attempt(sql, job.as_uuid(), w.a.as_uuid())
            .await
            .unwrap_err();
        assert!(err.starts_with("23514: "), "{questions}: {err}");
    }
    let err = attempt(
        "INSERT INTO screening_question_sets (id, organization_id, business_unit_id, job_id, questions, created_at, updated_at)
         SELECT gen_random_uuid(), j.organization_id, j.business_unit_id, j.id,
                (SELECT jsonb_agg('{}'::jsonb) FROM generate_series(1, 11)), now(), now()
         FROM jobs j WHERE j.id = $1 AND $2::uuid IS NOT NULL",
        w.job_a2.as_uuid(),
        w.a.as_uuid(),
    )
    .await
    .unwrap_err();
    assert!(err.starts_with("23514: "), "{err}");
    let err = attempt(
        "UPDATE screening_question_sets SET job_id = $2 WHERE job_id = $1",
        w.job_a1.as_uuid(),
        w.job_a2.as_uuid(),
    )
    .await
    .unwrap_err();
    assert!(
        err.starts_with("23000: ") || err.starts_with("23503: "),
        "{err}"
    );
}
