//! `spam.detect` against PostgreSQL (analytics and spam spec §§8.1, 8.4, 8.9, ADR 0021 A3):
//! one test per rule, the races with a review and with an erasure, and the proof that it changes
//! no application.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ats_core::auth::{OrgRole, sessions};
use ats_core::db;
use ats_core::ids::{BusinessUnitId, CandidateId, OrganizationId, UserId};
use ats_core::privacy::ExportAudience;
use ats_core::privacy::erasure::{Erasure, Requester};
use ats_core::privacy::registry::{CandidateRef, CurrentKeys, PROVIDERS};
use ats_core::spam::detect::{self, DetectInput};
use ats_core::spam::network;
use ats_core::testing::{self, TestDatabase};
use futures_util::FutureExt;
use jiff::{SignedDuration, Timestamp};
use sqlx::PgPool;
use tokio::sync::Barrier;
use uuid::Uuid;

const LOCK_TIMEOUT: Duration = Duration::from_secs(30);

fn now() -> Timestamp {
    "2026-12-01T10:00:00Z".parse().unwrap()
}

fn before(minutes: i64) -> Timestamp {
    now() - SignedDuration::from_mins(minutes)
}

/// A resume of 80 distinct words; two of different `seed`s are far apart.
fn resume(seed: u32) -> String {
    (0..80)
        .map(|i| format!("skill{seed}x{i}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The resume of `seed` under another contact address, as a bot sends it.
fn copy(seed: u32) -> String {
    format!("someone@else.test {}", resume(seed))
}

struct World {
    _database: TestDatabase,
    pool: PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    user: UserId,
}

#[derive(Clone, Copy)]
struct Applied {
    candidate: CandidateId,
    application: Uuid,
}

impl World {
    async fn new() -> Self {
        let database = TestDatabase::create().await;
        let pool = db::connect(&database.settings()).await.unwrap();
        db::migrate(&pool).await.unwrap();
        let (org, _) = testing::create_organization(&pool, "acme").await;
        // A unit without a legal hold, so an erasure runs at once.
        let unit = testing::create_business_unit(&pool, org, "EU unit").await;
        let user = testing::insert_user(&pool, org, "owner@acme.test", OrgRole::Owner, None).await;
        Self {
            _database: database,
            pool,
            org,
            unit,
            user,
        }
    }

    async fn execute(&self, sql: &str) {
        let mut tx = self.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::raw_sql(sql).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }

    async fn text(&self, sql: &str) -> String {
        testing::system_scalar(&self.pool, sql).await.unwrap()
    }

    async fn candidate(&self) -> CandidateId {
        self.candidate_in(self.org, self.unit, self.user).await
    }

    async fn candidate_in(
        &self,
        org: OrganizationId,
        unit: BusinessUnitId,
        user: UserId,
    ) -> CandidateId {
        let email = format!("{}@applicant.test", Uuid::new_v4().simple());
        testing::insert_candidate(&self.pool, org, unit, user, "Ada Example", &email, now()).await
    }

    /// An application of `candidate` to a job of its own, without a resume.
    async fn apply(&self, candidate: CandidateId, at: Timestamp) -> Applied {
        let application = testing::pipeline::insert_application(
            &self.pool, self.org, self.unit, candidate, self.user, at,
        )
        .await
        .application_id;
        Applied {
            candidate,
            application,
        }
    }

    /// A new candidate's application with a parsed resume of `text`.
    async fn applicant(&self, text: &str) -> Applied {
        let candidate = self.candidate().await;
        let applied = self.apply(candidate, before(120)).await;
        self.attach_resume(self.org, self.unit, applied, text).await;
        applied
    }

    async fn attach_resume(
        &self,
        org: OrganizationId,
        unit: BusinessUnitId,
        applied: Applied,
        text: &str,
    ) -> Uuid {
        let (candidate, application) = (applied.candidate, applied.application);
        let document = Uuid::new_v4();
        self.execute(&format!(
            "INSERT INTO candidate_documents (id, organization_id, business_unit_id,
                 candidate_id, kind, object_key, content_kind, size_bytes, sha256, created_at, channel)
             VALUES ('{document}', '{org}', '{unit}', '{candidate}', 'resume',
                 'orgs/{org}/resumes/{document}', 'pdf', 10, repeat('a', 64), now(), 'staff_upload');
             UPDATE applications SET resume_document_id = '{document}'
             WHERE id = '{application}';
             INSERT INTO resume_parses (id, organization_id, business_unit_id, candidate_id,
                 document_id, status, extractor, parser_version, source_text,
                 source_text_sha256, parsed_profile_json, consent_grant_id, received_on,
                 created_at)
             VALUES (gen_random_uuid(), '{org}', '{unit}', '{candidate}', '{document}',
                 'succeeded', 'pdf_text', 'rp1', '{text}',
                 sha256(convert_to('{text}', 'UTF8')), '{{}}', gen_random_uuid(), '2026-12-01',
                 now())"
        ))
        .await;
        document
    }

    async fn fingerprints(&self) -> String {
        self.text(
            "SELECT coalesce(string_agg(document_id::text, ',' ORDER BY document_id), '')
                   FROM resume_fingerprints",
        )
        .await
    }

    /// The confirmed (or still pending) submission of `applied`, with a mark of network
    /// `bucket` written at `at`.
    async fn submitted(&self, applied: Applied, bucket: u8, at: Timestamp, confirmed: bool) {
        self.submitted_in(self.org, self.unit, applied, bucket, at, confirmed)
            .await;
    }

    async fn submitted_in(
        &self,
        org: OrganizationId,
        unit: BusinessUnitId,
        applied: Applied,
        bucket: u8,
        at: Timestamp,
        confirmed: bool,
    ) {
        let submission = Uuid::new_v4();
        let confirmation = if confirmed {
            format!(
                "UPDATE application_submissions s SET confirmed_at = '{at}',
                     confirmed_via = 'email_link', kind = 'initial', candidate_id = a.candidate_id,
                     application_id = a.id, document_id = a.resume_document_id
                 FROM applications a WHERE s.id = '{submission}' AND a.id = '{}';",
                applied.application
            )
        } else {
            String::new()
        };
        let application = applied.application;
        let bucket = format!("{bucket:02x}").repeat(32);
        self.execute(&format!(
            "INSERT INTO application_submissions (id, organization_id, business_unit_id, job_id,
                 reference, contact_key_kind, contact_key_digest, submitted_contact, upload,
                 knockout_answers, knockout_flagged, privacy_notice, form_revision, source,
                 pending_consents, created_at)
             SELECT '{submission}', '{org}', '{unit}', job_id, '0123ABCD', 'email',
                 sha256('key'), '{{}}', '{{}}', '[]', false, '{{}}', 'r1', 'career_site', '[]',
                 '{at}'
             FROM applications WHERE id = '{application}';
             {confirmation}
             INSERT INTO intake_network_marks VALUES
                 ('{submission}', '{org}', '{unit}', '\\x{bucket}', '{at}')"
        ))
        .await;
    }

    fn input(&self, applied: Applied) -> DetectInput {
        DetectInput {
            organization_id: self.org.as_uuid(),
            business_unit_id: self.unit.as_uuid(),
            application_id: applied.application,
        }
    }

    async fn detect(&self, applied: Applied) {
        detect::run(
            &self.pool,
            &testing::digest_keys(),
            self.input(applied),
            now(),
            LOCK_TIMEOUT,
        )
        .await
        .unwrap();
    }

    /// Detects `applied`, running `meanwhile` once between its reads and its locks.
    async fn detect_around(&self, applied: Applied, meanwhile: impl Future<Output = ()>) {
        self.detect_at(applied, detect::ReadPoint::BeforeLocks, meanwhile)
            .await;
    }

    async fn detect_at(
        &self,
        applied: Applied,
        point: detect::ReadPoint,
        meanwhile: impl Future<Output = ()>,
    ) {
        let (barrier, reached) = (Barrier::new(2), AtomicBool::new(false));
        let pause = |at| {
            let (barrier, reached) = (&barrier, &reached);
            async move {
                if at == point && !reached.swap(true, Ordering::SeqCst) {
                    barrier.wait().await;
                    barrier.wait().await;
                }
            }
            .boxed()
        };
        let keys = testing::digest_keys();
        let run = detect::run_with(
            &self.pool,
            &keys,
            self.input(applied),
            now(),
            LOCK_TIMEOUT,
            Some(&pause),
        );
        let (run, ()) = tokio::join!(run, async {
            barrier.wait().await;
            meanwhile.await;
            barrier.wait().await;
        });
        run.unwrap();
    }

    /// `status:members/candidates:revision:reasons` of every cluster, oldest first.
    async fn clusters(&self) -> String {
        self.text(
            "SELECT COALESCE(string_agg(status || ':' || member_count || '/' || candidate_count
                 || ':r' || revision || ':' || array_to_string(reasons, '+'), ' '
                 ORDER BY created_at, status), '')
             FROM spam_clusters",
        )
        .await
    }

    /// Clusters whose stored totals differ from a count of their members.
    async fn wrong_totals(&self) -> String {
        self.text(
            "SELECT count(*)::text FROM spam_clusters c
             CROSS JOIN LATERAL (SELECT count(*)::int AS members,
                     count(DISTINCT candidate_id)::int AS candidates,
                     count(DISTINCT job_id)::int AS jobs
                 FROM spam_cluster_members m WHERE m.cluster_id = c.id) t
             WHERE (c.member_count, c.candidate_count, c.job_count)
                 <> (t.members, t.candidates, t.jobs)",
        )
        .await
    }

    async fn review(&self, status: &str, evidence: &[Applied]) {
        let user = self.user;
        self.execute(&format!(
            "UPDATE spam_clusters SET status = '{status}', is_open = false,
                 reviewed_at = now(), reviewed_by = '{user}', revision = revision + 1
             WHERE status = 'open';
             UPDATE spam_cluster_members SET outcome = 'kept' WHERE NOT cluster_open"
        ))
        .await;
        for applied in evidence {
            self.execute(&format!(
                "UPDATE spam_cluster_members SET confirmed_spam_evidence = true,
                     outcome = 'rejected' WHERE application_id = '{}'",
                applied.application
            ))
            .await;
        }
    }

    fn reference(&self, candidate: CandidateId) -> CandidateRef {
        CandidateRef {
            business_unit_id: self.unit,
            candidate_id: candidate,
            at: now(),
        }
    }

    async fn erase(&self, candidate: CandidateId) {
        let erasure = Erasure::new(self.pool.clone(), testing::digest_keys());
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        erasure
            .erase(
                &mut tx,
                &self.reference(candidate),
                Requester::Staff(self.user),
                None,
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    /// Three candidates with the same resume, in one detected cluster.
    async fn trio(&self, seed: u32) -> [Applied; 3] {
        let text = resume(seed);
        let trio = [
            self.applicant(&format!("a@one.test {text}")).await,
            self.applicant(&format!("b@two.test {text}")).await,
            self.applicant(&format!("c@three.test {text}")).await,
        ];
        for applied in trio {
            self.detect(applied).await;
        }
        trio
    }
}

#[tokio::test]
async fn three_candidates_with_one_resume_form_a_cluster_and_two_do_not() {
    let world = World::new().await;
    let first = world.applicant(&resume(1)).await;
    let second = world.applicant(&resume(1)).await;
    world.detect(first).await;
    world.detect(second).await;
    assert_eq!(world.clusters().await, "");

    let third = world.applicant(&resume(1)).await;
    world.detect(third).await;
    assert_eq!(world.clusters().await, "open:3/3:r1:near_duplicate_resume");
    // A second run of the same job changes nothing.
    world.detect(third).await;
    assert_eq!(world.clusters().await, "open:3/3:r1:near_duplicate_resume");
    assert_eq!(
        world
            .text(
                "SELECT string_agg(similarity::text, ',') || ' ' ||
                     (SELECT count(*) FROM audit_logs WHERE action = 'spam_cluster.detected')
                 FROM spam_cluster_members"
            )
            .await,
        "64,64,64 1"
    );
}

#[tokio::test]
async fn the_resubmissions_of_one_candidate_are_never_near_duplicates() {
    let world = World::new().await;
    let first = world.applicant(&resume(1)).await;
    let second = world.apply(first.candidate, before(90)).await;
    let third = world.applicant(&resume(1)).await;
    for applied in [first, second, third] {
        world.detect(applied).await;
    }
    assert_eq!(world.clusters().await, "");
}

#[tokio::test]
async fn ten_applications_of_one_candidate_in_an_hour_form_a_cluster() {
    let world = World::new().await;
    let candidate = world.candidate().await;
    let mut applied = Vec::new();
    for minute in 0..9 {
        applied.push(world.apply(candidate, before(minute)).await);
    }
    world.detect(applied[0]).await;
    assert_eq!(world.clusters().await, "");
    applied.push(world.apply(candidate, before(9)).await);
    world.detect(applied[0]).await;
    assert_eq!(world.clusters().await, "open:10/1:r1:application_burst");
}

#[tokio::test]
async fn five_candidates_of_one_network_form_a_cluster_once_each_submission_is_confirmed() {
    let world = World::new().await;
    let mut applied = Vec::new();
    for n in 0..5 {
        let one = world.applicant(&resume(n)).await;
        // The fifth is still pending.
        world.submitted(one, 7, before(i64::from(n)), n < 4).await;
        applied.push(one);
    }
    world.detect(applied[0]).await;
    assert_eq!(
        world.clusters().await,
        "",
        "a pending submission's mark is not used"
    );

    let fifth = world.applicant(&resume(9)).await;
    world.submitted(fifth, 7, before(2), true).await;
    world.detect(applied[0]).await;
    assert_eq!(world.clusters().await, "open:5/5:r1:network_burst");
}

#[tokio::test]
async fn the_same_network_in_other_units_and_organizations_cannot_complete_a_burst() {
    let world = World::new().await;
    let other_unit = testing::create_business_unit(&world.pool, world.org, "Other unit").await;
    let (other_org, unit) = testing::create_organization(&world.pool, "other").await;
    let user = testing::insert_user(
        &world.pool,
        other_org,
        "owner@other.test",
        OrgRole::Owner,
        None,
    )
    .await;
    let own = world.applicant(&resume(1)).await;
    world.submitted(own, 7, now(), true).await;
    // Even equal bucket bytes must stay isolated, independent of the key's unit binding.
    for (org, unit, user) in [(world.org, other_unit, world.user), (other_org, unit, user)] {
        for _ in 0..4 {
            let candidate = world.candidate_in(org, unit, user).await;
            let application = testing::pipeline::insert_application(
                &world.pool,
                org,
                unit,
                candidate,
                user,
                now(),
            )
            .await
            .application_id;
            world
                .attach_resume(
                    org,
                    unit,
                    Applied {
                        candidate,
                        application,
                    },
                    "Example",
                )
                .await;
            world
                .submitted_in(
                    org,
                    unit,
                    Applied {
                        candidate,
                        application,
                    },
                    7,
                    now(),
                    true,
                )
                .await;
        }
        world.detect(own).await;
        assert_eq!(world.clusters().await, "");
    }
}

#[tokio::test]
async fn a_mark_is_read_for_72_hours_and_then_swept() {
    let world = World::new().await;
    let old = now() - SignedDuration::from_hours(72);
    let mut applied = Vec::new();
    for n in 0..4 {
        let one = world.applicant(&resume(n)).await;
        world.submitted(one, 7, old, true).await;
        applied.push(one);
    }
    let late = world.applicant(&resume(8)).await;
    world
        .submitted(late, 7, old - SignedDuration::from_secs(1), true)
        .await;
    // The sweep has not run: the older mark is stored and not read.
    world.detect(applied[0]).await;
    assert_eq!(world.clusters().await, "");

    assert_eq!(network::sweep(&world.pool, now()).await.unwrap(), 1);
    assert_eq!(
        world
            .text("SELECT count(*)::text FROM intake_network_marks")
            .await,
        "4"
    );
    let fifth = world.applicant(&resume(9)).await;
    world.submitted(fifth, 7, old, true).await;
    world.detect(applied[0]).await;
    assert_eq!(world.clusters().await, "open:5/5:r1:network_burst");
}

#[tokio::test]
async fn a_dismissed_partner_is_ignored() {
    let world = World::new().await;
    world.trio(1).await;
    world.review("dismissed", &[]).await;
    let next = world.applicant(&copy(1)).await;
    world.detect(next).await;
    assert_eq!(
        world.clusters().await,
        "dismissed:3/3:r2:near_duplicate_resume"
    );
}

#[tokio::test]
async fn only_a_member_the_review_rejected_marks_a_newcomer_as_confirmed_spam() {
    let world = World::new().await;
    world.trio(1).await;
    // Every member kept, or rejected before the review: none is evidence.
    world.review("confirmed_spam", &[]).await;
    let next = world.applicant(&copy(1)).await;
    world.detect(next).await;
    assert_eq!(
        world.clusters().await,
        "confirmed_spam:3/3:r2:near_duplicate_resume"
    );

    let trio = world.trio(2).await;
    world.review("confirmed_spam", &trio[..1]).await;
    let next = world.applicant(&copy(2)).await;
    world.detect(next).await;
    assert_eq!(
        world
            .text(
                "SELECT c.member_count || ' ' || array_to_string(c.reasons, '+')
                 FROM spam_clusters c WHERE c.status = 'open'"
            )
            .await,
        "1 near_duplicate_resume+matches_confirmed_spam"
    );
}

/// Two open clusters of one resume: an earlier one, and one made of copies of another resume
/// that then changes to the first's.
async fn two_open_clusters(world: &World) -> ([Applied; 3], [Applied; 3], Applied) {
    let first = world.trio(1).await;
    let second = world.trio(2).await;
    // The second cluster's fingerprints now match the first's.
    world
        .execute(&format!(
            "UPDATE resume_fingerprints f SET simhash = g.simhash, band_0 = g.band_0,
                 band_1 = g.band_1, band_2 = g.band_2, band_3 = g.band_3
             FROM (SELECT * FROM resume_fingerprints WHERE application_id = '{}') g",
            first[0].application
        ))
        .await;
    let next = world.applicant(&copy(1)).await;
    (first, second, next)
}

#[tokio::test]
async fn an_application_that_links_two_open_clusters_merges_them() {
    let world = World::new().await;
    let (_, _, next) = two_open_clusters(&world).await;
    world.detect(next).await;
    assert_eq!(
        world
            .text(
                "SELECT string_agg(status || ':' || member_count, ' ' ORDER BY member_count)
                 FROM spam_clusters"
            )
            .await,
        "merged:0 open:7"
    );
    assert_eq!(world.wrong_totals().await, "0");
}

/// Add real applications for the same candidate at distinct jobs, outside the burst window.
async fn add_applications(world: &World, original: Applied, count: usize) {
    let id = original.application;
    world
        .execute(&format!(
            "WITH jobs_added AS (
            INSERT INTO jobs (id, organization_id, business_unit_id, title, location_country_code,
                              currency, created_by, created_at, updated_at)
            SELECT gen_random_uuid(), organization_id, business_unit_id, 'Example job', 'US', 'USD',
                   created_by, created_at, updated_at
            FROM applications CROSS JOIN generate_series(1, {count}) WHERE id = '{id}'
            RETURNING *
         ), stages AS (
            INSERT INTO pipeline_stages (id, organization_id, business_unit_id, job_id, category,
                                         default_key, position, created_at, updated_at)
            SELECT gen_random_uuid(), organization_id, business_unit_id, id, 'active', 'applied',
                   'C', created_at, updated_at FROM jobs_added RETURNING *
         )
         INSERT INTO applications (id, organization_id, business_unit_id, job_id, candidate_id,
             current_stage_id, stage_entered_at, source, created_by, created_at, updated_at)
         SELECT gen_random_uuid(), s.organization_id, s.business_unit_id, s.job_id, a.candidate_id,
                s.id, a.created_at, 'staff', a.created_by, a.created_at, a.updated_at
         FROM stages s CROSS JOIN applications a WHERE a.id = '{id}'"
        ))
        .await;
}

#[tokio::test]
async fn a_qualifying_partner_after_500_matches_still_joins_the_overflow() {
    let world = World::new().await;
    let first = world.applicant(&resume(1)).await;
    let second = world.applicant(&resume(1)).await;
    let next = world.applicant(&resume(1)).await;
    world.detect(first).await;
    world.detect(second).await;
    add_applications(&world, first, 499).await;
    world.execute(&format!(
        "UPDATE resume_fingerprints SET created_at = created_at + interval '1 day' WHERE application_id = '{}';
         INSERT INTO resume_fingerprints
         SELECT gen_random_uuid(), a.organization_id, a.business_unit_id, a.id, a.candidate_id,
                f.document_id, f.simhash, f.band_0, f.band_1, f.band_2, f.band_3, f.detector_version, f.created_at
         FROM applications a JOIN resume_fingerprints f ON f.candidate_id = a.candidate_id
         WHERE f.application_id = '{}' AND a.id <> f.application_id",
        second.application, first.application
    )).await;
    world.detect(next).await;
    assert_eq!(world.text("SELECT string_agg(member_count::text, ',' ORDER BY member_count) FROM spam_clusters").await, "2,500");
    assert_eq!(
        world
            .text(&format!(
                "SELECT count(*)::text FROM spam_cluster_members WHERE application_id = '{}'",
                second.application
            ))
            .await,
        "1"
    );
    assert_eq!(world.wrong_totals().await, "0");
}

#[tokio::test]
async fn clusters_that_would_pass_500_members_stay_apart_and_change_revision() {
    let world = World::new().await;
    let (first, second, next) = two_open_clusters(&world).await;
    for original in [first[0], second[0]] {
        add_applications(&world, original, 297).await;
        world
            .execute(&format!(
                "INSERT INTO spam_cluster_members (cluster_id, organization_id, business_unit_id,
                 application_id, candidate_id, job_id, cluster_open, reasons, similarity, added_at)
             SELECT m.cluster_id, a.organization_id, a.business_unit_id, a.id, a.candidate_id,
                    a.job_id, true, m.reasons, m.similarity, m.added_at
             FROM applications a JOIN spam_cluster_members m ON m.candidate_id = a.candidate_id
             WHERE m.application_id = '{}' AND a.id <> m.application_id;
             UPDATE spam_clusters SET member_count = 300, job_count = 300
             WHERE id = (SELECT cluster_id FROM spam_cluster_members WHERE application_id = '{}')",
                original.application, original.application
            ))
            .await;
    }
    let snapshot = "SELECT string_agg(application_id::text || ':' || cluster_id::text, ',' ORDER BY application_id)
                    FROM spam_cluster_members";
    let original = world.text(snapshot).await;
    let oldest = world
        .text("SELECT id::text FROM spam_clusters ORDER BY created_at, id LIMIT 1")
        .await;
    assert_eq!(world.wrong_totals().await, "0");
    world.detect(next).await;
    assert_eq!(
        world
            .text(&format!(
                "{snapshot} WHERE application_id <> '{}'",
                next.application
            ))
            .await,
        original
    );
    assert_eq!(
        world
            .text(&format!(
                "SELECT cluster_id::text FROM spam_cluster_members WHERE application_id = '{}'",
                next.application
            ))
            .await,
        oldest
    );
    assert_eq!(world.text("SELECT string_agg(status || ':' || member_count || ':r' || revision, ' ' ORDER BY created_at, id)
                           FROM spam_clusters").await, "open:301:r2 open:300:r1");
    assert_eq!(world.wrong_totals().await, "0");
}

#[tokio::test]
async fn a_review_between_partner_and_membership_reads_excludes_dismissed_and_kept_members() {
    for status in ["dismissed", "confirmed_spam"] {
        let world = World::new().await;
        world.trio(1).await;
        let next = world.applicant(&copy(1)).await;
        world
            .detect_at(
                next,
                detect::ReadPoint::BeforeMemberships,
                world.review(status, &[]),
            )
            .await;
        assert_eq!(
            world.clusters().await,
            format!("{status}:3/3:r2:near_duplicate_resume")
        );
    }
}

#[tokio::test]
async fn a_review_in_the_same_gap_counts_only_the_rejected_evidence() {
    let world = World::new().await;
    let trio = world.trio(1).await;
    let next = world.applicant(&copy(1)).await;
    world
        .detect_at(
            next,
            detect::ReadPoint::BeforeMemberships,
            world.review("confirmed_spam", &trio[..1]),
        )
        .await;
    assert_eq!(world.text("SELECT count(*)::text FROM spam_cluster_members WHERE cluster_open AND reasons = ARRAY['near_duplicate_resume','matches_confirmed_spam']").await, "1");
    assert_eq!(world.wrong_totals().await, "0");
}

#[tokio::test]
async fn a_dismissal_that_commits_first_is_seen_by_the_run() {
    let world = World::new().await;
    world.trio(1).await;
    let next = world.applicant(&copy(1)).await;
    world
        .detect_around(next, world.review("dismissed", &[]))
        .await;
    assert_eq!(
        world.clusters().await,
        "dismissed:3/3:r2:near_duplicate_resume"
    );
}

#[tokio::test]
async fn an_erasure_that_commits_first_leaves_the_erased_candidate_out() {
    let world = World::new().await;
    let text = resume(1);
    let first = world.applicant(&text).await;
    let second = world.applicant(&text).await;
    let third = world.applicant(&text).await;
    world.detect(first).await;
    world.detect(second).await;
    // The third candidate qualifies the group, and is erased while the run holds no lock.
    world
        .detect_around(third, world.erase(third.candidate))
        .await;
    assert_eq!(world.clusters().await, "");
    assert_eq!(
        world
            .text(&format!(
                "SELECT count(*)::text FROM resume_fingerprints WHERE candidate_id = '{}'",
                third.candidate
            ))
            .await,
        "0"
    );
}

#[tokio::test]
async fn an_erasure_after_the_run_removes_what_it_wrote() {
    let world = World::new().await;
    let trio = world.trio(1).await;
    world.submitted(trio[0], 7, now(), true).await;
    assert_eq!(
        world
            .text("SELECT count(*)::text FROM intake_network_marks")
            .await,
        "1"
    );
    world.erase(trio[0].candidate).await;
    assert_eq!(world.clusters().await, "open:2/2:r2:near_duplicate_resume");
    assert_eq!(world.wrong_totals().await, "0");
    assert_eq!(
        world
            .text("SELECT count(*)::text FROM resume_fingerprints")
            .await,
        "2"
    );
    for applied in &trio[1..] {
        world.erase(applied.candidate).await;
    }
    assert_eq!(world.clusters().await, "open:0/0:r4:near_duplicate_resume");
    assert_eq!(
        world
            .text("SELECT count(*)::text FROM intake_network_marks")
            .await,
        "0"
    );
}

#[tokio::test]
async fn a_merge_and_the_erasure_of_a_moved_member_keep_every_total_in_both_orders() {
    for erasure_first in [true, false] {
        let world = World::new().await;
        let (_, second, next) = two_open_clusters(&world).await;
        let moved = second[0].candidate;
        if erasure_first {
            world.detect_around(next, world.erase(moved)).await;
        } else {
            world.detect(next).await;
            world.erase(moved).await;
        }
        assert_eq!(world.wrong_totals().await, "0", "{erasure_first}");
        assert_eq!(
            world
                .text(
                    "SELECT string_agg(member_count::text, ',' ORDER BY member_count)
                       FROM spam_clusters"
                )
                .await,
            "0,6",
            "{erasure_first}"
        );
    }
}

#[tokio::test]
async fn the_run_changes_no_application() {
    let world = World::new().await;
    let text = format!(
        "canary-private-resume canary@example.test +1-202-555-0198 {}",
        resume(1)
    );
    let applied = [
        world.applicant(&text).await,
        world.applicant(&text).await,
        world.applicant(&text).await,
    ];
    let tables = [
        "applications",
        "stage_transitions",
        "stage_automation_runs",
        "application_fit_evaluations",
        "jobs",
        "candidates",
    ];
    let mut unchanged = Vec::new();
    for table in tables {
        unchanged.push(testing::snapshot(&world.pool, table).await);
    }
    for one in applied {
        world.detect(one).await;
    }
    assert_eq!(world.clusters().await, "open:3/3:r1:near_duplicate_resume");
    for table in [
        "resume_fingerprints",
        "intake_network_marks",
        "spam_clusters",
        "spam_cluster_members",
        "spam_cluster_reviews",
    ] {
        let rows = world
            .text(&format!(
                "SELECT coalesce(string_agg(t::text, ' '), '') FROM {table} t"
            ))
            .await;
        for canary in [
            "canary-private-resume",
            "canary@example.test",
            "202-555-0198",
        ] {
            assert!(!rows.contains(canary), "{table} holds {canary}");
        }
    }
    for (table, before) in tables.into_iter().zip(unchanged) {
        assert_eq!(
            testing::snapshot(&world.pool, table).await,
            before,
            "{table}"
        );
    }
}

#[tokio::test]
async fn the_export_lists_own_entries_and_leaves_out_a_previous_address() {
    let world = World::new().await;
    let trio = world.trio(1).await;
    // Confirmed under `sha256('key')`, which is not the digest of any current address.
    world.submitted(trio[1], 7, before(5), true).await;
    let token = testing::insert_session(&world.pool, world.org, world.user, now()).await;
    let staff = sessions::resolve(&world.pool, &token, now())
        .await
        .unwrap()
        .unwrap()
        .1
        .unwrap();
    let audience = ExportAudience::Staff(staff);
    let export = async |candidate| {
        let provider = PROVIDERS
            .iter()
            .find(|p| p.tables().contains(&"spam_cluster_members"))
            .unwrap();
        let mut tx = testing::tenant_tx(&world.pool, world.org).await;
        provider
            .export(
                &mut tx,
                &world.reference(candidate),
                &audience,
                &CurrentKeys::default(),
            )
            .await
            .unwrap()
    };

    let own = export(trio[0].candidate).await;
    assert_eq!(own["spam_clusters"].as_array().unwrap().len(), 1);
    assert_eq!(own["spam_clusters"][0]["status"], "open");
    assert_eq!(own["omitted"].as_array().unwrap().len(), 0);
    let moved = export(trio[1].candidate).await;
    assert_eq!(moved["spam_clusters"].as_array().unwrap().len(), 0);
    assert_eq!(moved["omitted"][0]["count"], 1);
}

#[tokio::test]
async fn detection_rechecks_selection_and_uses_only_eligible_linked_documents() {
    let world = World::new().await;
    let applied = world.apply(world.candidate().await, now()).await;
    let application = applied.application;
    let selected = world
        .attach_resume(world.org, world.unit, applied, &resume(1))
        .await;
    let linked = world
        .attach_resume(world.org, world.unit, applied, &resume(2))
        .await;
    world
        .execute(&format!(
            "UPDATE candidate_documents SET application_id = '{application}' WHERE id = '{linked}';
         UPDATE applications SET resume_document_id = '{selected}' WHERE id = '{application}'"
        ))
        .await;
    let input = world.input(applied);
    for foreign in [
        DetectInput {
            organization_id: Uuid::new_v4(),
            ..input
        },
        DetectInput {
            business_unit_id: Uuid::new_v4(),
            ..input
        },
    ] {
        detect::run(
            &world.pool,
            &testing::digest_keys(),
            foreign,
            now(),
            LOCK_TIMEOUT,
        )
        .await
        .unwrap();
    }
    assert_eq!(world.fingerprints().await, "");
    world
        .detect_around(
            applied,
            world.execute(&format!(
                "UPDATE applications SET resume_document_id = NULL WHERE id = '{application}'"
            )),
        )
        .await;
    assert_eq!(world.fingerprints().await, linked.to_string());
    world
        .execute(&format!(
            "UPDATE applications SET resume_document_id = '{selected}' WHERE id = '{application}'"
        ))
        .await;
    world.detect(applied).await;
    let mut expected = [selected, linked];
    expected.sort_unstable();
    assert_eq!(
        world.fingerprints().await,
        format!("{},{}", expected[0], expected[1])
    );
}

#[tokio::test]
async fn ineligible_selections_fall_back_to_the_newest_eligible_linked_resume() {
    let world = World::new().await;
    let applied = world.apply(world.candidate().await, now()).await;
    let application = applied.application;
    let selected = world
        .attach_resume(world.org, world.unit, applied, &resume(1))
        .await;
    let first = world
        .attach_resume(world.org, world.unit, applied, &resume(2))
        .await;
    let second = world
        .attach_resume(world.org, world.unit, applied, &resume(3))
        .await;
    world
        .execute(&format!(
            "UPDATE candidate_documents SET application_id = '{application}', created_at = now()
         WHERE id IN ('{first}', '{second}');
         UPDATE applications SET resume_document_id = '{selected}' WHERE id = '{application}';
         UPDATE candidate_documents SET channel = 'fast_apply' WHERE id = '{selected}'"
        ))
        .await;
    let expected = first.max(second).to_string();
    world.detect(applied).await;
    assert_eq!(world.fingerprints().await, expected);
    world.execute(&format!(
        "UPDATE candidate_documents SET review_status = 'pending_review'
         WHERE application_id = '{application}';
         UPDATE candidate_documents SET channel = 'inbound_email', sender_key_digest = decode(repeat('f', 64), 'hex')
         WHERE id = '{selected}'"
    )).await;
    world.detect(applied).await;
    assert_eq!(world.fingerprints().await, expected);
}
