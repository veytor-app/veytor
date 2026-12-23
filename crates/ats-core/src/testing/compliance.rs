//! A seeded organization for the compliance export packs (consent and privacy spec §7.9):
//! candidates in two units, consent ledger rows, AI evaluations of the test feature, privacy
//! requests, erasure rows of the compliance audit trail, and a retention setting. Every time is
//! fixed, so a pack over it is the same on every run once the IDs and hashes are normalized.

use std::sync::Arc;

use jiff::Timestamp;
use sqlx::PgPool;
use uuid::Uuid;

use crate::ai::{FakeProvider, ManualClock};
use crate::auth::OrgRole;
use crate::country_packs::Purpose;
use crate::ids::{AiAuditEntryId, BusinessUnitId, CandidateId, OrganizationId, UserId};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject};
use crate::privacy::consents::ConsentAction;
use crate::privacy::requests::{
    PrivacyRequest, RequestKind, RequestStatus, RequestedBy, Resolution,
};
use crate::repo;
use crate::tenancy::TenantTx;
use crate::testing::ai_feature::{
    self, ScoreOutcome, ScoringFeature, append_consent, fake_gateway,
};
use crate::testing::{create_business_unit, create_organization, insert_candidate, insert_user};

/// A time of the seeded world: `day` December 2026 at `hour` UTC.
pub fn at(day: u32, hour: u32) -> Timestamp {
    format!("2026-12-{day:02}T{hour:02}:00:00Z")
        .parse()
        .expect("a valid timestamp")
}

/// The organization the seed built.
#[derive(Debug, Clone)]
pub struct ComplianceSeed {
    pub organization: OrganizationId,
    /// A US unit with a retention setting of its own.
    pub unit_a: BusinessUnitId,
    /// A DE unit.
    pub unit_b: BusinessUnitId,
    pub owner: UserId,
    /// Candidates of `unit_a`.
    pub ana: CandidateId,
    pub bo: CandidateId,
    pub cy: CandidateId,
    /// A candidate of `unit_b`.
    pub dee: CandidateId,
    /// The AI audit entries in chain order: ana, ana, bo, dee.
    pub entries: Vec<AiAuditEntryId>,
}

impl ComplianceSeed {
    /// Every candidate of the seed.
    pub fn candidates(&self) -> [CandidateId; 4] {
        [self.ana, self.bo, self.cy, self.dee]
    }
}

/// The PII of the seeded candidates, which no pack may hold.
pub const PII: [&str; 8] = [
    "Ana Souza",
    "ana@",
    "Bo Lima",
    "bo@",
    "Cy Dahl",
    "cy@",
    "Dee Weiss",
    "dee@",
];

#[allow(clippy::too_many_arguments)]
fn request(
    unit: BusinessUnitId,
    candidate: CandidateId,
    kind: RequestKind,
    status: RequestStatus,
    entry: Option<AiAuditEntryId>,
    resolution: Option<Resolution>,
    created: Timestamp,
    due: Timestamp,
    completed: Option<Timestamp>,
) -> PrivacyRequest {
    PrivacyRequest {
        id: Uuid::new_v4(),
        business_unit_id: unit,
        candidate_id: candidate,
        kind,
        status,
        ai_audit_entry_id: entry,
        message: Some("a private message".to_owned()),
        resolution,
        response: resolution.map(|_| "a private response".to_owned()),
        resolved_by: None,
        requested_by: RequestedBy::Candidate,
        due_at: due,
        execute_after: None,
        created_at: created,
        completed_at: completed,
        intake: crate::privacy::requests::Intake::default(),
        completeness: None,
    }
}

/// Seeds a new organization named `slug`, see [`seed_in`].
pub async fn seed(pool: &PgPool, slug: &str) -> ComplianceSeed {
    let (organization, unit_a) = create_organization(pool, slug).await;
    let owner = insert_user(
        pool,
        organization,
        &format!("owner@{slug}.test"),
        OrgRole::Owner,
        None,
    )
    .await;
    seed_in(pool, organization, unit_a, owner, slug).await
}

/// Seeds `organization`, whose first unit is `unit_a` (a US unit) and whose owner is `owner`,
/// with a second unit. The candidates' emails end in `@{slug}.test`; their PII is [`PII`]; the
/// requests carry a private message and response that no pack may hold.
pub async fn seed_in(
    pool: &PgPool,
    organization: OrganizationId,
    unit_a: BusinessUnitId,
    owner: UserId,
    slug: &str,
) -> ComplianceSeed {
    let unit_b = create_business_unit(pool, organization, "Berlin").await;
    let t0 = at(1, 0);
    let make = |unit, name: &str, email: &str| {
        let email = format!("{email}{slug}.test");
        let name = name.to_owned();
        async move { insert_candidate(pool, organization, unit, owner, &name, &email, t0).await }
    };
    let ana = make(unit_a, "Ana Souza", "ana@").await;
    let bo = make(unit_a, "Bo Lima", "bo@").await;
    let cy = make(unit_a, "Cy Dahl", "cy@").await;
    let dee = make(unit_b, "Dee Weiss", "dee@").await;

    let grant = |unit, candidate, purpose, version, when| {
        append_consent(
            pool,
            organization,
            unit,
            candidate,
            purpose,
            ConsentAction::Granted,
            version,
            // A talent pool grant has a validity period (spec §6.1).
            (purpose == Purpose::TalentPool).then(|| at(27, 9)),
            when,
        )
    };
    grant(unit_a, ana, Purpose::AiScoring, 1, at(2, 9)).await;
    grant(unit_a, ana, Purpose::InterviewRecording, 1, at(2, 9)).await;
    grant(unit_a, bo, Purpose::AiScoring, 2, at(2, 10)).await;
    grant(unit_a, cy, Purpose::TalentPool, 1, at(2, 11)).await;
    grant(unit_b, dee, Purpose::AiScoring, 1, at(2, 12)).await;

    // The AI evaluations, in chain order.
    let clock = Arc::new(ManualClock::new(at(3, 9)));
    let fake = Arc::new(FakeProvider::new());
    fake.respond_for(
        ai_feature::LLM_PURPOSE,
        serde_json::json!({ "score": 70, "citations": ["private quote"] }),
    );
    let feature = ScoringFeature::new(
        pool.clone(),
        fake_gateway(fake, clock.clone()),
        clock.clone(),
    );
    let mut entries = Vec::new();
    for (when, unit, candidate) in [
        (at(3, 9), unit_a, ana),
        (at(4, 9), unit_a, ana),
        (at(5, 9), unit_a, bo),
        (at(6, 9), unit_b, dee),
    ] {
        clock.set(when);
        match feature
            .score(organization, unit, candidate, Actor::System)
            .await
            .expect("score")
        {
            ScoreOutcome::Stored(id) => entries.push(id),
            other => panic!("{other:?}"),
        }
    }

    // After the evaluations: a withdrawal and an expiry.
    append_consent(
        pool,
        organization,
        unit_a,
        bo,
        Purpose::AiScoring,
        ConsentAction::Withdrawn,
        2,
        None,
        at(20, 9),
    )
    .await;
    append_consent(
        pool,
        organization,
        unit_a,
        cy,
        Purpose::TalentPool,
        ConsentAction::Expired,
        1,
        None,
        at(28, 9),
    )
    .await;

    let mut tx = TenantTx::begin(pool, &crate::tenancy::TenantScope::new(organization))
        .await
        .expect("begin");
    let requests = [
        // Resolved on time.
        request(
            unit_a,
            ana,
            RequestKind::Export,
            RequestStatus::Completed,
            None,
            None,
            at(7, 9),
            at(17, 9),
            Some(at(8, 9)),
        ),
        // Resolved late.
        request(
            unit_a,
            cy,
            RequestKind::Erasure,
            RequestStatus::Completed,
            None,
            None,
            at(10, 9),
            at(17, 9),
            Some(at(20, 9)),
        ),
        // A review of an evaluation, changed.
        request(
            unit_a,
            ana,
            RequestKind::HumanReview,
            RequestStatus::Completed,
            Some(entries[0]),
            Some(Resolution::Changed),
            at(8, 9),
            at(22, 9),
            Some(at(9, 9)),
        ),
        // A review that is still open after its deadline.
        request(
            unit_a,
            bo,
            RequestKind::HumanReview,
            RequestStatus::Open,
            Some(entries[2]),
            None,
            at(11, 9),
            at(25, 9),
            None,
        ),
        // A review in unit B, rejected within its deadline.
        request(
            unit_b,
            dee,
            RequestKind::HumanReview,
            RequestStatus::Rejected,
            Some(entries[3]),
            None,
            at(12, 9),
            at(26, 9),
            Some(at(13, 9)),
        ),
        // A dispute that is open within its deadline.
        request(
            unit_a,
            ana,
            RequestKind::Dispute,
            RequestStatus::Open,
            None,
            None,
            at(28, 9),
            Timestamp::from_second(at(28, 9).as_second() + 30 * 86_400).expect("time"),
            None,
        ),
    ];
    for request in &requests {
        repo::privacy_requests::insert(&mut tx, request)
            .await
            .expect("insert request");
    }
    for (event, unit, candidate, when) in [
        (
            AuditEvent::ErasureScheduled {
                request_id: Uuid::new_v4(),
                execute_after: at(15, 9),
                previous_execute_after: None,
            },
            unit_a,
            cy,
            at(10, 10),
        ),
        (
            AuditEvent::ErasureCompleted {
                request_id: Uuid::new_v4(),
                objects: 2,
            },
            unit_a,
            cy,
            at(20, 10),
        ),
        (
            AuditEvent::RetentionAnonymized {
                request_id: Uuid::new_v4(),
                objects: 0,
            },
            unit_b,
            dee,
            at(22, 10),
        ),
    ] {
        repo::audit_logs::append(
            &mut tx,
            &NewAuditEntry {
                business_unit_id: Some(unit),
                actor: Actor::System,
                subject: Subject::Candidate(candidate),
                event,
                trace_id: None,
                occurred_at: when,
            },
        )
        .await
        .expect("append audit row");
    }
    // Unit A keeps candidates for 500 days.
    crate::testing::execute_plain(
        &mut tx,
        "UPDATE business_units SET retention_days = 500 WHERE country_code = 'US'",
    )
    .await;
    tx.commit().await.expect("commit");

    ComplianceSeed {
        organization,
        unit_a,
        unit_b,
        owner,
        ana,
        bo,
        cy,
        dee,
        entries,
    }
}
