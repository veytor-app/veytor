//! Tenant test fixtures. S1 has no API that creates users or changes their status, so tests use
//! these system-scope helpers; they exist only in the `test-support` build.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use sqlx::PgPool;

use crate::auth::password::{HashingFailed, PasswordHasher, Verification};
use crate::auth::permissions::BusinessUnitRole;
use crate::auth::sessions::SessionToken;
use crate::auth::{OrgRole, SessionSettings, UserStatus};
use crate::ids::{BusinessUnitId, OrganizationId, UserId};
use crate::repo::micros;
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

static EXPLICIT_TENANT_FILTER_REMOVED: AtomicBool = AtomicBool::new(false);

/// Removes the explicit `organization_id` filter from every repository query in this process,
/// so that only row-level security separates tenants. Use it in a test binary of its own: it
/// affects every test in the process and cannot be undone.
pub fn remove_explicit_tenant_filter() {
    EXPLICIT_TENANT_FILTER_REMOVED.store(true, Ordering::SeqCst);
}

/// Whether [`remove_explicit_tenant_filter`] was called in this process.
pub fn explicit_tenant_filter_removed() -> bool {
    EXPLICIT_TENANT_FILTER_REMOVED.load(Ordering::SeqCst)
}

static RECORDED_QUERIES: Mutex<BTreeSet<&'static str>> = Mutex::new(BTreeSet::new());

#[cfg(test)]
tokio::task_local! {
    static QUERY_TRACE: std::cell::RefCell<Vec<&'static str>>;
}

/// Counts repeated statements as well as distinct ones in the current test task.
#[cfg(test)]
pub(crate) async fn with_query_trace<T>(
    operation: impl Future<Output = T>,
) -> (T, Vec<&'static str>) {
    QUERY_TRACE
        .scope(std::cell::RefCell::default(), async {
            let result = operation.await;
            let queries = QUERY_TRACE.with(|trace| trace.take());
            (result, queries)
        })
        .await
}

pub(crate) fn record_query(query: &'static str) {
    #[cfg(test)]
    let _ = QUERY_TRACE.try_with(|trace| trace.borrow_mut().push(query));
    RECORDED_QUERIES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(query);
}

/// Every repository query text that ran in this process so far.
pub fn recorded_queries() -> BTreeSet<&'static str> {
    RECORDED_QUERIES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// Creates an organization with `slug` and one business unit (`US`). Returns both IDs.
pub async fn create_organization(pool: &PgPool, slug: &str) -> (OrganizationId, BusinessUnitId) {
    let organization_id = OrganizationId::new();
    let business_unit_id = create_organization_with_id(pool, organization_id, slug).await;
    (organization_id, business_unit_id)
}

/// Creates the organization `organization_id` with `slug` and one business unit (`US`), such as
/// the organization of an S3 test prefix. Returns the unit's ID.
pub async fn create_organization_with_id(
    pool: &PgPool,
    organization_id: OrganizationId,
    slug: &str,
) -> BusinessUnitId {
    let business_unit_id = BusinessUnitId::new();
    let mut tx = SystemTx::begin(pool).await.expect("begin");
    sqlx::query(
        "INSERT INTO organizations (id, slug, name, created_at) VALUES ($1, $2, $2, now())",
    )
    .bind(organization_id.as_uuid())
    .bind(slug)
    .execute(tx.conn())
    .await
    .expect("insert organization");
    sqlx::query(
        "INSERT INTO business_units (id, organization_id, name, country_code, currency_code,
             distance_unit, created_at)
         VALUES ($1, $2, $3, 'US', 'USD', 'mi', now())",
    )
    .bind(business_unit_id.as_uuid())
    .bind(organization_id.as_uuid())
    .bind(format!("{slug} unit"))
    .execute(tx.conn())
    .await
    .expect("insert business unit");
    tx.commit().await.expect("commit");
    business_unit_id
}

/// Adds a business unit (`DE`) named `name` to an organization.
pub async fn create_business_unit(
    pool: &PgPool,
    organization_id: OrganizationId,
    name: &str,
) -> BusinessUnitId {
    let business_unit_id = BusinessUnitId::new();
    let mut tx = SystemTx::begin(pool).await.expect("begin");
    sqlx::query(
        "INSERT INTO business_units (id, organization_id, name, country_code, currency_code,
             distance_unit, created_at)
         VALUES ($1, $2, $3, 'DE', 'EUR', 'km', now())",
    )
    .bind(business_unit_id.as_uuid())
    .bind(organization_id.as_uuid())
    .bind(name)
    .execute(tx.conn())
    .await
    .expect("insert business unit");
    tx.commit().await.expect("commit");
    business_unit_id
}

/// Creates an organization with a random slug, for tests that only need its ID.
pub async fn any_organization(pool: &PgPool) -> OrganizationId {
    let slug = format!("org-{}", uuid::Uuid::new_v4().simple());
    create_organization(pool, &slug).await.0
}

/// Inserts a user. `email` is stored as given: pass it normalized.
pub async fn insert_user(
    pool: &PgPool,
    organization_id: OrganizationId,
    email: &str,
    role: OrgRole,
    password_hash: Option<&str>,
) -> UserId {
    let user_id = UserId::new();
    let mut tx = SystemTx::begin(pool).await.expect("begin");
    sqlx::query(
        "INSERT INTO users (id, organization_id, email, display_name, password_hash, org_role,
             status, created_at)
         VALUES ($1, $2, $3, 'Test User', $4, $5, 'active', now())",
    )
    .bind(user_id.as_uuid())
    .bind(organization_id.as_uuid())
    .bind(email)
    .bind(password_hash)
    .bind(role.as_str())
    .execute(tx.conn())
    .await
    .expect("insert user");
    tx.commit().await.expect("commit");
    user_id
}

/// Sets a user's status directly (S1 has no deactivation API).
pub async fn set_user_status(pool: &PgPool, user_id: UserId, status: UserStatus) {
    let mut tx = SystemTx::begin(pool).await.expect("begin");
    sqlx::query("UPDATE users SET status = $2 WHERE id = $1")
        .bind(user_id.as_uuid())
        .bind(status.as_str())
        .execute(tx.conn())
        .await
        .expect("update status");
    tx.commit().await.expect("commit");
}

/// A user's stored password hash, read in system scope.
pub async fn password_hash(pool: &PgPool, user_id: UserId) -> Option<String> {
    let mut tx = SystemTx::begin(pool).await.expect("begin");
    let hash = sqlx::query_scalar("SELECT password_hash FROM users WHERE id = $1")
        .bind(user_id.as_uuid())
        .fetch_one(tx.conn())
        .await
        .expect("read hash");
    tx.commit().await.expect("commit");
    hash
}

/// Every row of `table` as JSON text, read in system scope, sorted. Lets a test compare a
/// table before and after an operation.
pub async fn snapshot(pool: &PgPool, table: &str) -> Vec<String> {
    assert!(
        table.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'),
        "a plain table name"
    );
    let mut tx = SystemTx::begin(pool).await.expect("begin");
    let rows = sqlx::query_scalar(&format!(
        "SELECT row_to_json(t)::text FROM {table} t ORDER BY 1"
    ))
    .fetch_all(tx.conn())
    .await
    .expect("snapshot");
    tx.commit().await.expect("commit");
    rows
}

/// Gives a member user a role in a business unit, as the team API will. Fails (panics) when the
/// database rejects it, for example a user and unit of different organizations.
pub async fn insert_membership(
    pool: &PgPool,
    organization_id: OrganizationId,
    user_id: UserId,
    business_unit_id: BusinessUnitId,
    role: BusinessUnitRole,
) {
    try_insert_membership(pool, organization_id, user_id, business_unit_id, role)
        .await
        .expect("insert membership");
}

/// [`insert_membership`], returning the database's answer.
pub async fn try_insert_membership(
    pool: &PgPool,
    organization_id: OrganizationId,
    user_id: UserId,
    business_unit_id: BusinessUnitId,
    role: BusinessUnitRole,
) -> Result<(), sqlx::Error> {
    let mut tx = SystemTx::begin(pool).await.expect("begin");
    sqlx::query(
        "INSERT INTO business_unit_memberships
             (organization_id, user_id, business_unit_id, role, created_at)
         VALUES ($1, $2, $3, $4, now())",
    )
    .bind(organization_id.as_uuid())
    .bind(user_id.as_uuid())
    .bind(business_unit_id.as_uuid())
    .bind(role.as_str())
    .execute(tx.conn())
    .await?;
    tx.commit().await.expect("commit");
    Ok(())
}

/// Sets a business unit's `archived_at` (now) or clears it, and its `is_external_client`.
pub async fn set_business_unit_state(
    pool: &PgPool,
    business_unit_id: BusinessUnitId,
    archived: bool,
    is_external_client: bool,
) {
    let mut tx = SystemTx::begin(pool).await.expect("begin");
    sqlx::query(
        "UPDATE business_units
         SET archived_at = CASE WHEN $2 THEN now() END, is_external_client = $3
         WHERE id = $1",
    )
    .bind(business_unit_id.as_uuid())
    .bind(archived)
    .bind(is_external_client)
    .execute(tx.conn())
    .await
    .expect("update business unit");
    tx.commit().await.expect("commit");
}

/// Stores a new session for a user, created at `now` with the default lifetimes, without a
/// sign-in (no Argon2id). Returns its token.
pub async fn insert_session(
    pool: &PgPool,
    organization_id: OrganizationId,
    user_id: UserId,
    now: jiff::Timestamp,
) -> SessionToken {
    let token = SessionToken::generate();
    let (idle, absolute) = crate::auth::sessions::expiries(now, now, &SessionSettings::default());
    let mut tx = SystemTx::begin(pool).await.expect("begin");
    sqlx::query(
        "INSERT INTO sessions (id, organization_id, user_id, token_hash, created_at, last_seen_at,
             idle_expires_at, absolute_expires_at)
         VALUES ($1, $2, $3, $4, to_timestamp($5::float8 / 1000000),
             to_timestamp($5::float8 / 1000000), to_timestamp($6::float8 / 1000000),
             to_timestamp($7::float8 / 1000000))",
    )
    .bind(uuid::Uuid::new_v4())
    .bind(organization_id.as_uuid())
    .bind(user_id.as_uuid())
    .bind(&token.hash()[..])
    .bind(micros(now))
    .bind(micros(idle))
    .bind(micros(absolute))
    .execute(tx.conn())
    .await
    .expect("insert session");
    tx.commit().await.expect("commit");
    token
}

/// A tenant transaction of `organization_id`, as `AuthContext` opens one.
pub async fn tenant_tx(pool: &PgPool, organization_id: OrganizationId) -> TenantTx {
    TenantTx::begin(pool, &TenantScope::new(organization_id))
        .await
        .expect("begin")
}

/// The planner setting of a search page (ADR 0012 section 3), for a test that runs the ranked
/// statement without a page.
pub async fn force_custom_plan(tx: &mut TenantTx) {
    sqlx::query("SELECT set_config('plan_cache_mode', 'force_custom_plan', true)")
        .execute(tx.conn())
        .await
        .expect("plan_cache_mode");
}

/// The setting `name` as this transaction sees it.
pub async fn current_setting(tx: &mut TenantTx, name: &str) -> String {
    sqlx::query_scalar("SELECT current_setting($1, true)")
        .bind(name)
        .fetch_one(tx.conn())
        .await
        .expect("a setting")
}

/// Runs a vector operator, which loads `pgvector` and so defines its settings.
pub async fn cosine_distance(tx: &mut TenantTx) -> f64 {
    sqlx::query_scalar("SELECT '[1]'::vector <=> '[1]'::vector")
        .fetch_one(tx.conn())
        .await
        .expect("a distance")
}

/// The guarded `READ COMMITTED` transaction of ADR 0007 §1, for a test that holds a guarded
/// write open while a second one waits for its locks.
pub async fn guarded_tenant_tx(
    pool: &PgPool,
    organization_id: OrganizationId,
    lock_timeout: std::time::Duration,
) -> TenantTx {
    TenantTx::begin_guarded(pool, &TenantScope::new(organization_id), lock_timeout)
        .await
        .expect("begin")
}

/// A tenant transaction of `organization_id` in which row-level security lets every row
/// through, so that only the repositories' explicit filters separate organizations and units.
/// Proves those filters through the repository API (REL-01).
pub async fn tenant_tx_without_row_level_security(
    pool: &PgPool,
    organization_id: OrganizationId,
) -> TenantTx {
    let mut tx = tenant_tx(pool, organization_id).await;
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(tx.conn())
        .await
        .expect("open row-level security");
    tx
}

/// The ID of the database backend that runs `tx`, for [`until_someone_waits_on`].
pub async fn backend_pid(tx: &mut TenantTx) -> i32 {
    sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(tx.conn())
        .await
        .expect("backend pid")
}

/// Runs `sql`, a statement without parameters, in `tx`: a test that holds a table lock open.
pub async fn execute_plain(tx: &mut TenantTx, sql: &str) {
    sqlx::query(sql)
        .execute(tx.conn())
        .await
        .expect("run the statement");
}

/// Returns once another backend waits for a lock that the backend `pid` holds: a test that
/// holds a transaction open learns, without a sleep, that a racing request reached its lock.
pub async fn until_someone_waits_on(pool: &PgPool, pid: i32) {
    loop {
        let waits: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)))",
        )
        .bind(pid)
        .fetch_one(pool)
        .await
        .expect("read lock waits");
        if waits {
            return;
        }
        tokio::task::yield_now().await;
    }
}

/// How long a test observes lock waits before it fails: far above any real wait, so only a
/// waiter that cannot appear reaches it.
const WAIT_OBSERVATION_BOUND: std::time::Duration = std::time::Duration::from_secs(120);

/// How many other backends wait, directly or behind another waiter, for a lock that the backend
/// `pid` holds. Postgres queues a second waiter for the same row behind the first one, so
/// `pg_blocking_pids` of that waiter names the first waiter, not `pid`.
async fn waiters_on(pool: &PgPool, pid: i32) -> i64 {
    sqlx::query_scalar(
        "WITH RECURSIVE waiters(pid) AS (
             SELECT pid FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid))
             UNION
             SELECT a.pid FROM pg_stat_activity a, waiters w
             WHERE w.pid = ANY(pg_blocking_pids(a.pid))
         )
         SELECT count(*) FROM waiters",
    )
    .bind(pid)
    .fetch_one(pool)
    .await
    .expect("read lock waits")
}

async fn observe_waiters(pool: &PgPool, pid: i32, count: i64) {
    while waiters_on(pool, pid).await < count {
        tokio::task::yield_now().await;
    }
}

/// Returns once at least `count` other backends wait, directly or behind another waiter, for a
/// lock that the backend `pid` holds: a test that holds a row lock learns, without a sleep, that
/// every racing request reached it. Fails after a bound instead of hanging when they never do;
/// prefer [`until_waiters_on_or_done`] when a spawned task is the waiter being waited for.
pub async fn until_waiters_on(pool: &PgPool, pid: i32, count: i64) {
    tokio::time::timeout(WAIT_OBSERVATION_BOUND, observe_waiters(pool, pid, count))
        .await
        .unwrap_or_else(|_| {
            panic!("fewer than {count} backends waited on backend {pid} within the bound")
        });
}

/// [`until_waiters_on`] for a test whose last expected waiter is the spawned `task`: when the
/// task finishes before the waiters appear (it failed early, or never needed the lock), the
/// test fails at once with the task's real result, not after the bound. The task's result is
/// consumed then; a task that is still running stays joinable.
pub async fn until_waiters_on_or_done<T: std::fmt::Debug>(
    pool: &PgPool,
    pid: i32,
    count: i64,
    task: &mut tokio::task::JoinHandle<T>,
) {
    tokio::select! {
        biased;
        () = until_waiters_on(pool, pid, count) => {}
        result = &mut *task => {
            panic!(
                "the expected waiter finished before {count} backends waited on backend {pid}: \
                 {result:?}"
            );
        }
    }
}

/// Opens a privacy portal session for one candidate at `now` without a magic link, as if a link
/// with `evidence_message_id` had been redeemed. Returns its ID and cookie token.
pub async fn insert_portal_session(
    pool: &PgPool,
    organization_id: OrganizationId,
    business_unit_id: BusinessUnitId,
    candidate_id: crate::ids::CandidateId,
    evidence_message_id: &str,
    now: jiff::Timestamp,
) -> (crate::ids::PortalSessionId, SessionToken) {
    insert_bound_portal_session(
        pool,
        organization_id,
        business_unit_id,
        candidate_id,
        evidence_message_id,
        now,
        crate::candidates::identity::ProofKind::Email,
    )
    .await
}

/// [`insert_portal_session`] for a candidate who proved their phone: the session is bound to the
/// number the candidate holds. Stands in for a sign-in by code.
pub async fn insert_phone_portal_session(
    pool: &PgPool,
    organization_id: OrganizationId,
    business_unit_id: BusinessUnitId,
    candidate_id: crate::ids::CandidateId,
    evidence_message_id: &str,
    now: jiff::Timestamp,
) -> (crate::ids::PortalSessionId, SessionToken) {
    insert_bound_portal_session(
        pool,
        organization_id,
        business_unit_id,
        candidate_id,
        evidence_message_id,
        now,
        crate::candidates::identity::ProofKind::Phone,
    )
    .await
}

async fn insert_bound_portal_session(
    pool: &PgPool,
    organization_id: OrganizationId,
    business_unit_id: BusinessUnitId,
    candidate_id: crate::ids::CandidateId,
    evidence_message_id: &str,
    now: jiff::Timestamp,
    proof: crate::candidates::identity::ProofKind,
) -> (crate::ids::PortalSessionId, SessionToken) {
    let token = SessionToken::generate();
    let id = crate::ids::PortalSessionId::new();
    let absolute = crate::ai::clock::add(now, crate::portal::SESSION_ABSOLUTE_TIMEOUT);
    let idle = crate::ai::clock::add(now, crate::portal::SESSION_IDLE_TIMEOUT).min(absolute);
    let mut tx = SystemTx::begin(pool).await.expect("begin");
    let key: Option<String> = sqlx::query_scalar(&format!(
        "SELECT {} FROM candidates
         WHERE organization_id = $1 AND business_unit_id = $2 AND id = $3",
        proof.as_str()
    ))
    .bind(organization_id.as_uuid())
    .bind(business_unit_id.as_uuid())
    .bind(candidate_id.as_uuid())
    .fetch_one(tx.conn())
    .await
    .expect("the session must have a candidate");
    let digest = crate::testing::digest_keys().proof_key_digest(
        organization_id,
        proof,
        &key.expect("a test session is opened for a candidate who holds the key it proves"),
    );
    let inserted = sqlx::query(
        "INSERT INTO portal_sessions (id, organization_id, business_unit_id, candidate_id,
             token_sha256, evidence_message_id, created_at, last_seen_at, idle_expires_at,
             absolute_expires_at, proof_kind, proof_key_digest)
         VALUES ($1, $2, $3, $4, $5, $6, to_timestamp($7::float8 / 1000000),
             to_timestamp($7::float8 / 1000000), to_timestamp($8::float8 / 1000000),
             to_timestamp($9::float8 / 1000000), $11, $10)",
    )
    .bind(id.as_uuid())
    .bind(organization_id.as_uuid())
    .bind(business_unit_id.as_uuid())
    .bind(candidate_id.as_uuid())
    .bind(&token.hash()[..])
    .bind(evidence_message_id)
    .bind(micros(now))
    .bind(micros(idle))
    .bind(micros(absolute))
    .bind(digest.as_bytes())
    .bind(proof.as_str())
    .execute(tx.conn())
    .await
    .expect("insert portal session")
    .rows_affected();
    assert_eq!(inserted, 1, "the session must have a candidate");
    tx.commit().await.expect("commit");
    (id, token)
}

/// How many rows of `table` the transaction sees.
pub async fn count_rows(tx: &mut TenantTx, table: &str) -> i64 {
    assert!(
        table.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'),
        "a plain table name"
    );
    sqlx::query_scalar(&format!("SELECT count(*) FROM {table}"))
        .fetch_one(tx.conn())
        .await
        .expect("count rows")
}

/// A digest of every tenant table, per table and organization, read in system scope: an MD5 of
/// the organization's rows of that table in a fixed order. Comparing two digests shows whether
/// any tenant row changed.
pub async fn tenant_digest(
    pool: &PgPool,
) -> std::collections::BTreeMap<(String, uuid::Uuid), String> {
    TenantDigest::new(pool).await.read(pool).await
}

/// [`tenant_digest`] with the tenant tables listed once: a test that compares digests around
/// many requests lists the tables with [`TenantDigest::new`], then calls [`TenantDigest::read`]
/// before and after each request. Each read is one query, in one round trip, and returns what
/// [`tenant_digest`] returns for the same rows.
#[derive(Debug, Clone)]
pub struct TenantDigest {
    tables: Vec<String>,
    query: String,
}

impl TenantDigest {
    /// Watch application decisions and every scorecard table across an interview operation.
    pub fn interview_decisions() -> Self {
        let mut watched = vec![
            "applications".into(),
            "stage_transitions".into(),
            "application_fit_evaluations".into(),
        ];
        watched.extend(
            crate::privacy::registry::PROVIDERS
                .iter()
                .flat_map(|provider| provider.tables())
                .filter(|table| table.starts_with("scorecard_"))
                .map(|table| table.to_string()),
        );
        assert!(watched.len() > 3);
        Self::for_tables(watched)
    }

    /// Lists the tenant tables of the database behind `pool` ([`tenant_tables`]).
    pub async fn new(pool: &PgPool) -> Self {
        Self::for_tables(tenant_tables(pool).await)
    }

    /// A digest of exactly `tables`, which must hold tenant rows.
    pub fn for_tables(tables: Vec<String>) -> Self {
        assert!(!tables.is_empty(), "at least one tenant table");
        let query = tables
            .iter()
            .map(|table| {
                assert!(
                    table.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'),
                    "a plain table name"
                );
                let owner = if table == "organizations" {
                    "id"
                } else {
                    "organization_id"
                };
                format!(
                    "SELECT '{table}'::text, {owner},
                         md5(string_agg(row_to_json(t)::text, ',' ORDER BY row_to_json(t)::text))
                     FROM {table} t GROUP BY {owner}"
                )
            })
            .collect::<Vec<_>>()
            .join("\nUNION ALL\n");
        Self { tables, query }
    }

    /// The tables this digest covers, sorted as [`tenant_tables`] lists them.
    pub fn tables(&self) -> &[String] {
        &self.tables
    }

    /// The digest now, read in system scope: per table and organization, an MD5 of the
    /// organization's rows of that table in a fixed order.
    pub async fn read(
        &self,
        pool: &PgPool,
    ) -> std::collections::BTreeMap<(String, uuid::Uuid), String> {
        let mut tx = SystemTx::begin(pool).await.expect("begin");
        let rows: Vec<(String, uuid::Uuid, String)> = sqlx::query_as(&self.query)
            .fetch_all(tx.conn())
            .await
            .expect("digest the tenant tables");
        tx.commit().await.expect("commit");
        rows.into_iter()
            .map(|(table, organization, md5)| ((table, organization), md5))
            .collect()
    }
}

/// Every table of the `public` schema that holds tenant rows: each table with an
/// `organization_id` column, and `organizations`. Sorted.
pub async fn tenant_tables(pool: &PgPool) -> Vec<String> {
    let mut tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.columns
         WHERE table_schema = 'public' AND column_name = 'organization_id'",
    )
    .fetch_all(pool)
    .await
    .expect("list tenant tables");
    tables.push("organizations".to_owned());
    tables.sort();
    tables.dedup();
    tables
}

/// Wraps a [`PasswordHasher`] and counts verifications.
#[derive(Debug)]
pub struct CountingPasswords<P> {
    inner: P,
    verifications: AtomicUsize,
}

impl<P: PasswordHasher> CountingPasswords<P> {
    pub fn new(inner: P) -> Arc<Self> {
        Arc::new(Self {
            inner,
            verifications: AtomicUsize::new(0),
        })
    }

    /// Verifications so far.
    pub fn verifications(&self) -> usize {
        self.verifications.load(Ordering::SeqCst)
    }
}

impl<P: PasswordHasher> PasswordHasher for CountingPasswords<P> {
    fn hash(&self, password: &str) -> Result<String, HashingFailed> {
        self.inner.hash(password)
    }

    fn verify(&self, password: &str, stored: Option<&str>) -> Verification {
        self.verifications.fetch_add(1, Ordering::SeqCst);
        self.inner.verify(password, stored)
    }
}

/// Stores a pending invitation of `organization_id`, sent by `invited_by` at `now`, valid for
/// 7 days, with `memberships`. Returns its ID and its token.
pub async fn insert_invitation(
    pool: &PgPool,
    organization_id: OrganizationId,
    invited_by: UserId,
    email: &str,
    role: OrgRole,
    memberships: &[(BusinessUnitId, BusinessUnitRole)],
    now: jiff::Timestamp,
) -> (crate::ids::InvitationId, crate::auth::link_token::LinkToken) {
    let id = crate::ids::InvitationId::new();
    let token = crate::auth::link_token::LinkToken::generate();
    let mut tx = SystemTx::begin(pool).await.expect("begin");
    sqlx::query(
        "INSERT INTO invitations (id, organization_id, email, org_role, invited_by, token_hash,
             created_at, sent_at, expires_at)
         VALUES ($1, $2, $3, $4, $5, $6, to_timestamp($7::float8 / 1000000),
             to_timestamp($7::float8 / 1000000), to_timestamp($8::float8 / 1000000))",
    )
    .bind(id.as_uuid())
    .bind(organization_id.as_uuid())
    .bind(email)
    .bind(role.as_str())
    .bind(invited_by.as_uuid())
    .bind(&token.hash()[..])
    .bind(micros(now))
    .bind(micros(crate::auth::invitations::expiry(now)))
    .execute(tx.conn())
    .await
    .expect("insert invitation");
    for (unit, role) in memberships {
        sqlx::query(
            "INSERT INTO invitation_memberships
                 (organization_id, invitation_id, business_unit_id, role)
             VALUES ($1, $2, $3, $4)",
        )
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .bind(unit.as_uuid())
        .bind(role.as_str())
        .execute(tx.conn())
        .await
        .expect("insert invitation membership");
    }
    tx.commit().await.expect("commit");
    (id, token)
}

/// Stores an unused password reset token of a user, created at `now` and valid for an hour.
/// Returns the token.
pub async fn insert_password_reset(
    pool: &PgPool,
    organization_id: OrganizationId,
    user_id: UserId,
    now: jiff::Timestamp,
) -> crate::auth::link_token::LinkToken {
    let token = crate::auth::link_token::LinkToken::generate();
    let mut tx = SystemTx::begin(pool).await.expect("begin");
    sqlx::query(
        "INSERT INTO password_reset_tokens
             (id, organization_id, user_id, token_hash, created_at, expires_at)
         VALUES ($1, $2, $3, $4, to_timestamp($5::float8 / 1000000),
             to_timestamp($6::float8 / 1000000))",
    )
    .bind(uuid::Uuid::new_v4())
    .bind(organization_id.as_uuid())
    .bind(user_id.as_uuid())
    .bind(&token.hash()[..])
    .bind(micros(now))
    .bind(micros(crate::ai::clock::add(
        now,
        crate::auth::password_reset::VALIDITY,
    )))
    .execute(tx.conn())
    .await
    .expect("insert password reset token");
    tx.commit().await.expect("commit");
    token
}

/// Stores a candidate of `business_unit_id`, created by `created_by` at `now`, kept for a year.
/// Returns its ID.
pub async fn insert_candidate(
    pool: &PgPool,
    organization_id: OrganizationId,
    business_unit_id: BusinessUnitId,
    created_by: UserId,
    full_name: &str,
    email: &str,
    now: jiff::Timestamp,
) -> crate::ids::CandidateId {
    let id = crate::ids::CandidateId::new();
    let mut tx = SystemTx::begin(pool).await.expect("begin");
    sqlx::query(
        "INSERT INTO candidates (id, organization_id, business_unit_id, full_name, email,
             created_by, last_activity_at, retention_until, created_at)
         VALUES ($1, $2, $3, $4, $5, jsonb_build_object('kind', 'user', 'id', $6::text),
             to_timestamp($7::float8 / 1000000), to_timestamp($8::float8 / 1000000),
             to_timestamp($7::float8 / 1000000))",
    )
    .bind(id.as_uuid())
    .bind(organization_id.as_uuid())
    .bind(business_unit_id.as_uuid())
    .bind(full_name)
    .bind(email)
    .bind(created_by.to_string())
    .bind(micros(now))
    .bind(micros(crate::candidates::retention_until(now, 365)))
    .execute(tx.conn())
    .await
    .expect("insert candidate");
    tx.commit().await.expect("commit");
    id
}

/// Anonymizes a candidate at `now` as erasure will: every PII field becomes null.
pub async fn anonymize_candidate(
    pool: &PgPool,
    candidate_id: crate::ids::CandidateId,
    now: jiff::Timestamp,
) {
    let mut tx = SystemTx::begin(pool).await.expect("begin");
    sqlx::query(
        "UPDATE candidates
         SET full_name = NULL, email = NULL, phone = NULL, phone_digest = NULL, postal_code = NULL,
             tax_id_kind = NULL, tax_id_digest = NULL, linkedin_url = NULL,
             privacy_notice_status = NULL, privacy_notice_outcome = NULL,
             privacy_notice_due_at = NULL, privacy_notice_at = NULL,
             privacy_notice_address_kind = NULL, privacy_notice_address_digest = NULL,
             privacy_notice_reopened_at = NULL, privacy_notice_attempt_id = NULL,
             privacy_notice_attempt_digest = NULL, privacy_notice_attempt_origin = NULL,
             privacy_notice_claim_id = NULL,
             privacy_notice_claimed_at = NULL,
             anonymized_at = to_timestamp($2::float8 / 1000000)
         WHERE id = $1",
    )
    .bind(candidate_id.as_uuid())
    .bind(micros(now))
    .execute(tx.conn())
    .await
    .expect("anonymize candidate");
    tx.commit().await.expect("commit");
}

/// Runs `sql` with `$1` and `$2` bound in the transaction. Returns the rows affected, or the
/// database's SQLSTATE and message. Lets a schema test try what no repository function does.
pub async fn try_execute(
    tx: &mut TenantTx,
    sql: &str,
    first: uuid::Uuid,
    second: uuid::Uuid,
) -> Result<u64, String> {
    sqlx::query(sql)
        .bind(first)
        .bind(second)
        .execute(tx.conn())
        .await
        .map(|result| result.rows_affected())
        .map_err(|err| match &err {
            sqlx::Error::Database(db) => {
                format!("{}: {}", db.code().unwrap_or_default(), db.message())
            }
            other => other.to_string(),
        })
}

/// Runs `sql` in system scope and commits. For a test that sets up or reads rows no repository
/// function reaches; `sql` is test-written text, never a request value.
pub async fn system_execute(pool: &PgPool, sql: &str) {
    let mut tx = SystemTx::begin(pool).await.expect("begin");
    sqlx::query(sql).execute(tx.conn()).await.expect("execute");
    tx.commit().await.expect("commit");
}

/// The first column of the first row of `sql`, as text, read in system scope; `None` for no row.
pub async fn system_scalar(pool: &PgPool, sql: &str) -> Option<String> {
    let mut tx = SystemTx::begin(pool).await.expect("begin");
    let value: Option<Option<String>> = sqlx::query_scalar(sql)
        .fetch_optional(tx.conn())
        .await
        .expect("query");
    tx.commit().await.expect("commit");
    value.flatten()
}
