//! Referral links and source attribution (career-site-and-fast-apply §§7.7, 7.10; S3 criteria
//! 5 to 7).

use ats_core::auth::{OrgRole, UserStatus};
use ats_core::jobs::JobStatus;
use ats_core::jobs::public::{self, PublicError};
use ats_core::referrals::{self, CreateError, Created, OwnLink};
use proptest::test_runner::{Config, TestRunner};
use serde_json::{Value, json};

use super::*;

async fn referrer(fixture: &Fixture, email: &str) -> UserId {
    testing::insert_user(&fixture.pool, fixture.org, email, OrgRole::Member, None).await
}

async fn link(fixture: &Fixture, job: JobId, user: UserId) -> Result<Created, CreateError> {
    let mut tx = testing::tenant_tx(&fixture.pool, fixture.org).await;
    let created = referrals::create(&mut tx, fixture.unit, job, user, fixture.clock_now()).await?;
    tx.commit().await.unwrap();
    Ok(created)
}

async fn links(fixture: &Fixture, user: UserId) -> Vec<OwnLink> {
    let mut tx = testing::tenant_tx(&fixture.pool, fixture.org).await;
    referrals::list(&mut tx, fixture.unit, user, None, 50)
        .await
        .unwrap()
        .items
}

async fn count(fixture: &Fixture, user: UserId) -> u64 {
    links(fixture, user).await[0].applications
}

/// Another job of the fixture's unit, open.
async fn second_job(fixture: &Fixture) -> JobId {
    let candidate = testing::insert_candidate(
        &fixture.pool,
        fixture.org,
        fixture.unit,
        fixture.actor,
        "Other Person",
        "other@example.test",
        now(),
    )
    .await;
    let job = insert_application(
        &fixture.pool,
        fixture.org,
        fixture.unit,
        candidate,
        fixture.actor,
        now(),
    )
    .await
    .job_id;
    fixture
        .run(&format!(
            "UPDATE jobs SET status = 'open', opened_at = now() WHERE id = '{job}'"
        ))
        .await;
    JobId::from_uuid(job)
}

async fn submit(
    fixture: &Fixture,
    email: &str,
    file: char,
    code: Option<&str>,
    utm: Option<&str>,
) -> ApplicationSubmissionId {
    fixture
        .store_attributed(
            Key::Email(email),
            "New Person",
            file,
            &[],
            Vec::new(),
            (code, utm),
        )
        .await
        .0
}

async fn confirm(fixture: &Fixture, submission: ApplicationSubmissionId) {
    let proof = fixture.session(submission).await;
    fixture.confirm(&proof, submission).await.unwrap();
}

/// The source, its detail, and the link of one row of `table`.
async fn attribution(fixture: &Fixture, table: &str, filter: &str) -> Value {
    fixture
        .scalar(&format!(
            "SELECT jsonb_build_array(source, source_detail, referral_link_id) FROM {table}
             WHERE {filter}"
        ))
        .await
}

async fn submission_attribution(fixture: &Fixture, id: ApplicationSubmissionId) -> Value {
    let filter = format!("id = '{}'", id.as_uuid());
    attribution(fixture, "application_submissions", &filter).await
}

/// The application of the submissions made by this file's tests.
async fn application_attribution(fixture: &Fixture) -> Value {
    let filter = format!(
        "candidate_id = (SELECT id FROM candidates WHERE email = '{EMAIL}') AND job_id = '{}'",
        fixture.job.as_uuid()
    );
    attribution(fixture, "applications", &filter).await
}

/// The `details` of each confirmation's audit row, oldest first.
async fn confirmations(fixture: &Fixture) -> Vec<Value> {
    let rows: Value = fixture
        .scalar(
            "SELECT coalesce(jsonb_agg(details ORDER BY occurred_at, id), '[]') FROM audit_logs
             WHERE action = 'application.submission_confirmed'",
        )
        .await;
    rows.as_array().unwrap().clone()
}

#[tokio::test]
async fn one_link_per_job_and_referrer_and_only_to_an_open_job() {
    let fixture = fixture().await;
    let user = referrer(&fixture, "referrer@example.test").await;

    let (one, other) = tokio::join!(
        link(&fixture, fixture.job, user),
        link(&fixture, fixture.job, user)
    );
    let (one, other) = (one.unwrap(), other.unwrap());

    assert_eq!(one.id, other.id);
    assert_eq!(one.code, other.code);
    assert_ne!(one.created, other.created);
    assert_eq!(fixture.count("referral_links").await, 1);

    let job = second_job(&fixture).await;
    let listed = {
        fixture.clock.advance(Duration::from_secs(60));
        link(&fixture, job, user).await.unwrap();
        links(&fixture, user).await
    };
    let jobs: Vec<_> = listed.iter().map(|item| item.job_id).collect();
    assert_eq!(jobs, [job, fixture.job]);

    let mut tx = testing::tenant_tx(&fixture.pool, fixture.org).await;
    let first = referrals::list(&mut tx, fixture.unit, user, None, 1)
        .await
        .unwrap();
    let rest = referrals::list(&mut tx, fixture.unit, user, first.next_cursor, 1)
        .await
        .unwrap();
    assert_eq!(rest.items[0].job_id, fixture.job);
    assert!(rest.next_cursor.is_none());
    drop(tx);

    fixture
        .run(&format!(
            "UPDATE jobs SET status = 'closed', closed_at = now() WHERE id = '{}'",
            fixture.job.as_uuid()
        ))
        .await;
    let closed = link(&fixture, fixture.job, user).await;
    assert!(matches!(
        closed,
        Err(CreateError::JobState(JobStatus::Closed))
    ));
}

#[tokio::test]
async fn a_submission_is_attributed_by_a_working_code_else_by_the_utm_source() {
    let fixture = fixture().await;
    let user = referrer(&fixture, "referrer@example.test").await;
    let gone = referrer(&fixture, "gone@example.test").await;
    let job = second_job(&fixture).await;
    let working = link(&fixture, fixture.job, user).await.unwrap();
    let elsewhere = link(&fixture, job, user).await.unwrap();
    let deactivated = link(&fixture, fixture.job, gone).await.unwrap();
    testing::set_user_status(&fixture.pool, gone, UserStatus::Deactivated).await;

    let referred = submit(&fixture, EMAIL, 'a', Some(&working.code), Some("board")).await;
    assert_eq!(
        submission_attribution(&fixture, referred).await,
        json!(["referral", null, working.id.as_uuid()])
    );
    let unknown = "0".repeat(22);
    for (index, code) in [
        unknown.as_str(),
        "mistyped",
        "nul\0",
        &elsewhere.code,
        &deactivated.code,
    ]
    .into_iter()
    .enumerate()
    {
        let email = format!("p{index}@example.test");
        let tagged = submit(&fixture, &email, 'b', Some(code), Some("board")).await;
        assert_eq!(
            submission_attribution(&fixture, tagged).await,
            json!(["job_board", "board", null])
        );
        let email = format!("q{index}@example.test");
        let plain = submit(&fixture, &email, 'c', Some(code), None).await;
        assert_eq!(
            submission_attribution(&fixture, plain).await,
            json!(["career_site", null, null])
        );
    }
}

#[tokio::test]
async fn the_confirmation_that_creates_the_application_credits_its_own_submission() {
    for second_is_referred in [true, false] {
        let fixture = fixture().await;
        let x = referrer(&fixture, "x@example.test").await;
        let y = referrer(&fixture, "y@example.test").await;
        let x_link = link(&fixture, fixture.job, x).await.unwrap();
        let y_link = link(&fixture, fixture.job, y).await.unwrap();
        let first = submit(&fixture, EMAIL, 'a', Some(&x_link.code), None).await;
        fixture.clock.advance(Duration::from_secs(60));
        let code = second_is_referred.then_some(y_link.code.as_str());
        let second = submit(&fixture, EMAIL, 'b', code, None).await;
        assert_eq!(count(&fixture, x).await + count(&fixture, y).await, 0);

        confirm(&fixture, second).await;

        let (source, link_id) = if second_is_referred {
            ("referral", json!(y_link.id.as_uuid()))
        } else {
            ("career_site", Value::Null)
        };
        let expected = json!([source, null, link_id]);
        assert_eq!(application_attribution(&fixture).await, expected);
        assert_eq!(count(&fixture, y).await, u64::from(second_is_referred));

        fixture.clock.advance(Duration::from_secs(60));
        confirm(&fixture, first).await;

        assert_eq!(application_attribution(&fixture).await, expected);
        assert_eq!(count(&fixture, x).await, 0);
        assert_eq!(count(&fixture, y).await, u64::from(second_is_referred));
        let audited = confirmations(&fixture).await;
        assert_eq!(audited.len(), 2);
        assert_eq!(audited[0]["source"], json!(source));
        assert_eq!(audited[0]["referral_link_id"], link_id);
        let mut keys: Vec<_> = audited[0].as_object().unwrap().keys().collect();
        keys.sort();
        assert_eq!(
            keys,
            [
                "application_id",
                "confirmed_via",
                "job_id",
                "referral_link_id",
                "source"
            ]
        );
        assert!(audited[1].get("source").is_none());
        assert!(audited[1].get("referral_link_id").is_none());

        let application: Uuid = fixture
            .scalar(&format!(
                "SELECT application_id FROM application_submissions WHERE id = '{}'",
                second.as_uuid()
            ))
            .await;
        let mut tx = testing::tenant_tx(&fixture.pool, fixture.org).await;
        let intake =
            ats_core::fast_apply::staff::application_intakes(&mut tx, fixture.unit, &[application])
                .await
                .unwrap()
                .remove(&application)
                .unwrap();
        assert_eq!(
            intake.referrer.map(|referrer| referrer.id),
            second_is_referred.then_some(y)
        );
        drop(tx);

        let candidate = CandidateId::from_uuid(
            fixture
                .scalar(&format!(
                    "SELECT candidate_id FROM applications WHERE id = '{application}'"
                ))
                .await,
        );
        fixture.erase(candidate).await;

        assert_eq!(confirmations(&fixture).await, audited);
    }
}

#[tokio::test]
async fn a_staff_application_confirmed_against_with_a_code_keeps_its_source() {
    let fixture = fixture().await;
    let user = referrer(&fixture, "referrer@example.test").await;
    let made = link(&fixture, fixture.job, user).await.unwrap();
    let submission = submit(
        &fixture,
        "existing@example.test",
        'a',
        Some(&made.code),
        None,
    )
    .await;

    confirm(&fixture, submission).await;

    let source: String = fixture.scalar("SELECT source FROM applications").await;
    assert_eq!(source, "staff");
    assert_eq!(count(&fixture, user).await, 0);
    let audited = confirmations(&fixture).await;
    assert!(audited[0].get("source").is_none());
    assert!(audited[0].get("referral_link_id").is_none());
}

/// One organization's open job, referrer, and link.
struct Tenant {
    fixture: Fixture,
    user: UserId,
    link: Created,
    slug: String,
}

async fn tenant(fixture: Fixture) -> Tenant {
    let user = referrer(&fixture, "referrer@example.test").await;
    let link = link(&fixture, fixture.job, user).await.unwrap();
    let slug: String = fixture
        .scalar(&format!(
            "SELECT slug FROM organizations WHERE id = '{}'",
            fixture.org.as_uuid()
        ))
        .await;
    // The unit's career site, published.
    fixture
        .run(&format!(
            "UPDATE business_units SET career_site_slug = '{slug}-site' WHERE id = '{}'",
            fixture.unit.as_uuid()
        ))
        .await;
    fixture
        .run(&format!(
            "INSERT INTO career_site_revisions (id, organization_id, business_unit_id, status,
                 language, career_site_schema_json, created_by, published_at, created_at)
             VALUES (gen_random_uuid(), '{}', '{}', 'published', 'en-US', '{{}}', '{}',
                 now(), now())",
            fixture.org.as_uuid(),
            fixture.unit.as_uuid(),
            user.as_uuid()
        ))
        .await;
    Tenant {
        fixture,
        user,
        link,
        slug,
    }
}

#[test]
fn no_organization_reaches_another_organizations_links_or_feed() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let tenants = runtime.block_on(async {
        let one = fixture().await;
        let other = one.neighbor().await;
        [tenant(one).await, tenant(other).await]
    });
    let mut runner = TestRunner::new(Config {
        cases: 24,
        failure_persistence: None,
        ..Config::default()
    });

    runner
        .run(&(0..2usize, 0..4usize), |(victim, probe)| {
            let (mine, theirs) = (&tenants[victim], &tenants[1 - victim]);
            let fixture = &mine.fixture;
            runtime.block_on(async {
                let mut tx = testing::tenant_tx(&fixture.pool, fixture.org).await;
                match probe {
                    0 => {
                        // Their job, under my unit or theirs.
                        for unit in [fixture.unit, theirs.fixture.unit] {
                            let made = referrals::create(
                                &mut tx,
                                unit,
                                theirs.fixture.job,
                                mine.user,
                                now(),
                            )
                            .await;
                            assert!(matches!(made, Err(CreateError::NotFound)));
                        }
                    }
                    1 => {
                        for unit in [fixture.unit, theirs.fixture.unit] {
                            let listed = referrals::list(&mut tx, unit, theirs.user, None, 50)
                                .await
                                .unwrap();
                            assert!(listed.items.is_empty());
                        }
                    }
                    2 => {
                        drop(tx);
                        let email = format!("{}@example.test", Uuid::new_v4().simple());
                        let code = Some(theirs.link.code.as_str());
                        let submitted = submit(fixture, &email, 'a', code, None).await;
                        assert_eq!(
                            submission_attribution(fixture, submitted).await,
                            json!(["career_site", null, null])
                        );
                    }
                    _ => {
                        let their_site = format!("{}-site", theirs.slug);
                        let crossed = public::feed(
                            &fixture.pool,
                            &mine.slug,
                            Some(&their_site),
                            jiff::Timestamp::now(),
                        )
                        .await;
                        assert!(matches!(crossed, Err(PublicError::NotFound)));
                        let own =
                            public::feed(&fixture.pool, &mine.slug, None, jiff::Timestamp::now())
                                .await
                                .unwrap();
                        assert!(own.jobs.iter().all(|job| job.summary.id == fixture.job));
                        assert_eq!(own.jobs.len(), 1);
                    }
                }
            });
            Ok(())
        })
        .unwrap();
}
