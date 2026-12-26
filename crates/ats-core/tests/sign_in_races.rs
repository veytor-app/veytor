//! Sign-in against writes that commit between the password verification and the session, on a
//! real PostgreSQL 17 database, as a role that cannot bypass row-level security. No test sleeps:
//! the sign-in stops on the password hasher's gate after it verified, and lock waits are
//! observed with `pg_blocking_pids`.
//!
//! - A password reset confirmation that commits while the sign-in verifies refuses the sign-in.
//! - A reset confirmation still in flight when the sign-in stores its session makes the sign-in
//!   wait for the user row, and then refuses it: no session outlives the reset.
//! - A deactivation that commits while the sign-in verifies refuses the sign-in.
//! - A role change that commits while the sign-in verifies is the role of the new session.
//! - A deactivation or role change that holds the organization row, as the team writers do,
//!   while the sign-in stores its session commits without a deadlock: the sign-in waits for it,
//!   and then is refused or gets the new role.
//! - A sign-in whose hash was rehashed meanwhile by another sign-in of the same password is
//!   not refused; a changed password is, and the refusal charges its reservation once.
//! - A reset, password change or deactivation that reaches the user row after the sign-in
//!   locked it waits, and then ends the new session.
//! - Every refusal is the wrong-password outcome, and keeps the reset's hash.

use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ats_core::auth::bootstrap::{BootstrapInput, Bootstrapped, bootstrap};
use ats_core::auth::password::{Argon2Passwords, HashingFailed, PasswordHasher, Verification};
use ats_core::auth::password_reset;
use ats_core::auth::sign_in::{SignInAttempt, SignInError, SignInService, SignedIn};
use ats_core::auth::{OrgRole, SessionSettings, UserStatus};
use ats_core::db;
use ats_core::secret::Secret;
use ats_core::testing::{self, TestDatabase};
use jiff::Timestamp;
use sqlx::{PgPool, Postgres, Transaction};
use tokio::task::JoinHandle;

const SLUG: &str = "acme";
const EMAIL: &str = "owner@example.com";
const PASSWORD: &str = "correct horse battery staple";
const NEW_PASSWORD: &str = "a brand new password";
const LOCK_TIMEOUT: Duration = Duration::from_secs(30);

fn now() -> Timestamp {
    "2026-11-30T10:00:00Z".parse().unwrap()
}

/// Argon2id with a gate: the first verification, once done, reports that it was reached and
/// waits until the test releases it. Later verifications pass straight through.
#[derive(Debug)]
struct GatedPasswords {
    inner: Argon2Passwords,
    gate: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>,
}

impl PasswordHasher for GatedPasswords {
    fn hash(&self, password: &str) -> Result<String, HashingFailed> {
        self.inner.hash(password)
    }

    fn verify(&self, password: &str, stored: Option<&str>) -> Verification {
        let verification = self.inner.verify(password, stored);
        let gate = self.gate.lock().unwrap().take();
        if let Some((reached, release)) = gate {
            reached.send(()).unwrap();
            release.recv().unwrap();
        }
        verification
    }
}

/// A sign-in stopped after its password verification.
struct HeldSignIn {
    task: JoinHandle<Result<SignedIn, SignInError>>,
    release: mpsc::Sender<()>,
}

impl HeldSignIn {
    /// Starts a sign-in with `password` and returns once its verification is done.
    async fn start(pool: &PgPool, password: &str) -> Self {
        Self::start_at(pool, password, now()).await
    }

    /// Like `start`, for a sign-in made at `at`.
    async fn start_at(pool: &PgPool, password: &str, at: Timestamp) -> Self {
        let (reached_tx, reached_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let passwords = Arc::new(GatedPasswords {
            inner: Argon2Passwords::new(),
            gate: Mutex::new(Some((reached_tx, release_rx))),
        });
        let service = SignInService::new(pool.clone(), passwords, SessionSettings::default());
        let password = password.to_owned();
        let task = tokio::spawn(async move {
            service
                .sign_in(
                    SignInAttempt {
                        organization_slug: SLUG.to_owned(),
                        email: EMAIL.to_owned(),
                        password: Secret::new(password),
                        client_ip: "192.0.2.1".parse().unwrap(),
                    },
                    at,
                )
                .await
        });
        tokio::task::spawn_blocking(move || reached_rx.recv())
            .await
            .unwrap()
            .expect("the sign-in verified the password");
        Self {
            task,
            release: release_tx,
        }
    }

    /// Lets the sign-in go on to store its session, without waiting for it.
    fn release(&self) {
        self.release.send(()).unwrap();
    }

    async fn finish(self) -> Result<SignedIn, SignInError> {
        self.release();
        self.task.await.unwrap()
    }
}

async fn setup(test_db: &TestDatabase) -> (PgPool, Bootstrapped) {
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    let created = bootstrap(
        &pool,
        Arc::new(Argon2Passwords::new()),
        BootstrapInput {
            org_slug: SLUG.to_owned(),
            org_name: "Acme".to_owned(),
            country: "US".to_owned(),
            owner_email: EMAIL.to_owned(),
            owner_name: "Owner".to_owned(),
            password: Secret::new(PASSWORD.to_owned()),
        },
        now(),
    )
    .await
    .expect("bootstrap");
    (pool, created)
}

/// A raw transaction that sees every organization, for the writes the test races against.
async fn system_tx(pool: &PgPool) -> Transaction<'static, Postgres> {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

async fn confirm_reset(pool: &PgPool, token: &ats_core::auth::link_token::LinkToken) -> u64 {
    password_reset::confirm(
        pool,
        Arc::new(Argon2Passwords::new()),
        token,
        Secret::new(NEW_PASSWORD.to_owned()),
        now(),
    )
    .await
    .expect("confirm the reset")
    .sessions_ended
}

async fn sessions_of(pool: &PgPool, created: &Bootstrapped) -> i64 {
    let mut tx = system_tx(pool).await;
    let count = sqlx::query_scalar("SELECT count(*) FROM sessions WHERE user_id = $1")
        .bind(created.owner_id.as_uuid())
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    count
}

/// The failure counters left in the login throttle, sorted: one per counter (the pair, the IP).
async fn throttle_failures(pool: &PgPool) -> Vec<i32> {
    let mut failures: Vec<i32> = sqlx::query_scalar("SELECT failures FROM login_throttle_windows")
        .fetch_all(pool)
        .await
        .unwrap();
    failures.sort_unstable();
    failures
}

/// A sign-in made at `at` that runs to its end, with the production hasher.
async fn plain_sign_in_at(
    pool: &PgPool,
    password: &str,
    at: Timestamp,
) -> Result<SignedIn, SignInError> {
    SignInService::new(
        pool.clone(),
        Arc::new(Argon2Passwords::new()),
        SessionSettings::default(),
    )
    .sign_in(
        SignInAttempt {
            organization_slug: SLUG.to_owned(),
            email: EMAIL.to_owned(),
            password: Secret::new(password.to_owned()),
            client_ip: "192.0.2.1".parse().unwrap(),
        },
        at,
    )
    .await
}

/// The owner's `last_sign_in_at`, as the users list shows it.
async fn last_sign_in_at(pool: &PgPool, created: &Bootstrapped) -> Timestamp {
    let mut tx = system_tx(pool).await;
    let micros: i64 = sqlx::query_scalar(
        "SELECT (extract(epoch FROM last_sign_in_at) * 1000000)::bigint FROM users WHERE id = $1",
    )
    .bind(created.owner_id.as_uuid())
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    Timestamp::from_microsecond(micros).unwrap()
}

/// Replaces the owner's hash of `PASSWORD` with one below the policy, so a sign-in rehashes it.
async fn weaken_owner_hash(pool: &PgPool, created: &Bootstrapped) {
    let weak = ats_core::auth::password::hash_with_params(PASSWORD, 4 * 1024, 1, 1);
    let mut tx = system_tx(pool).await;
    sqlx::query("UPDATE users SET password_hash = $2 WHERE id = $1")
        .bind(created.owner_id.as_uuid())
        .bind(&weak)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

/// Starts a team write as `routes/users.rs` runs one: the organization row `FOR UPDATE` first
/// (`repo::organizations::lock`), the user's row later. Returns the transaction and its
/// backend's process ID.
async fn lock_organization_as_team_writers_do(
    pool: &PgPool,
    created: &Bootstrapped,
) -> (Transaction<'static, Postgres>, i32) {
    let mut tx = system_tx(pool).await;
    sqlx::query("SELECT id FROM organizations WHERE id = $1 FOR UPDATE")
        .bind(created.organization_id.as_uuid())
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    let pid = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    (tx, pid)
}

fn assert_invalid_credentials(result: Result<SignedIn, SignInError>, created: &Bootstrapped) {
    match result {
        Err(SignInError::InvalidCredentials {
            organization_id,
            user_id,
        }) => {
            assert_eq!(organization_id, Some(created.organization_id));
            assert_eq!(user_id, Some(created.owner_id));
        }
        other => panic!("expected the wrong-password outcome, got {other:?}"),
    }
}

/// The new password works and the old one does not: the reset's hash is the stored one.
fn assert_reset_hash_kept(stored: Option<String>) {
    let stored = stored.expect("a password hash");
    let passwords = Argon2Passwords::new();
    assert!(passwords.verify(NEW_PASSWORD, Some(&stored)).matched);
    assert!(!passwords.verify(PASSWORD, Some(&stored)).matched);
}

#[tokio::test]
async fn a_reset_committed_while_the_sign_in_verifies_refuses_the_sign_in() {
    let test_db = TestDatabase::create().await;
    let (pool, created) = setup(&test_db).await;
    let link = password_reset::prepare(&pool, SLUG, EMAIL, now(), LOCK_TIMEOUT)
        .await
        .unwrap()
        .expect("an active owner gets a link");

    let held = HeldSignIn::start(&pool, PASSWORD).await;
    confirm_reset(&pool, &link.token).await;
    let result = held.finish().await;

    assert_invalid_credentials(result, &created);
    assert_eq!(sessions_of(&pool, &created).await, 0);
    assert_eq!(
        throttle_failures(&pool).await,
        [1, 1],
        "the refusal charges its one reservation once"
    );
    assert_reset_hash_kept(testing::password_hash(&pool, created.owner_id).await);
    pool.close().await;
}

#[tokio::test]
async fn a_reset_in_flight_makes_the_sign_in_wait_on_the_user_row_and_then_refuses_it() {
    let test_db = TestDatabase::create().await;
    let (pool, created) = setup(&test_db).await;
    let earlier =
        testing::insert_session(&pool, created.organization_id, created.owner_id, now()).await;
    let link = password_reset::prepare(&pool, SLUG, EMAIL, now(), LOCK_TIMEOUT)
        .await
        .unwrap()
        .expect("an active owner gets a link");

    let mut held = HeldSignIn::start(&pool, PASSWORD).await;

    // A transaction that holds the earlier session's row keeps the reset confirmation in flight
    // after it changed the user's hash: its revocation of the user's sessions waits here.
    // `FOR UPDATE` conflicts with the revocation's update; `FOR SHARE` would not.
    let mut blocker = system_tx(&pool).await;
    sqlx::query("SELECT 1 FROM sessions WHERE token_hash = $1 FOR UPDATE")
        .bind(&earlier.hash()[..])
        .fetch_one(&mut *blocker)
        .await
        .unwrap();
    let blocker_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *blocker)
        .await
        .unwrap();
    let mut confirming = {
        let pool = pool.clone();
        let token = link.token;
        tokio::spawn(async move { confirm_reset(&pool, &token).await })
    };
    testing::until_waiters_on_or_done(&pool, blocker_pid, 1, &mut confirming).await;

    // The sign-in now stores its session: it waits for the reset, which holds the user row.
    held.release();
    testing::until_waiters_on_or_done(&pool, blocker_pid, 2, &mut held.task).await;
    blocker.commit().await.unwrap();

    assert_eq!(
        confirming.await.unwrap(),
        1,
        "the reset ended the earlier session"
    );
    assert_invalid_credentials(held.task.await.unwrap(), &created);
    assert_eq!(
        sessions_of(&pool, &created).await,
        1,
        "the earlier session is revoked (its row stays for the purge)"
    );
    assert!(
        ats_core::auth::sessions::resolve(&pool, &earlier, now())
            .await
            .unwrap()
            .is_none(),
        "no session outlives the reset"
    );
    assert_reset_hash_kept(testing::password_hash(&pool, created.owner_id).await);
    pool.close().await;
}

#[tokio::test]
async fn a_deactivation_committed_while_the_sign_in_verifies_refuses_the_sign_in() {
    let test_db = TestDatabase::create().await;
    let (pool, created) = setup(&test_db).await;

    let held = HeldSignIn::start(&pool, PASSWORD).await;
    testing::set_user_status(&pool, created.owner_id, UserStatus::Deactivated).await;
    let result = held.finish().await;

    assert_invalid_credentials(result, &created);
    assert_eq!(sessions_of(&pool, &created).await, 0);
    pool.close().await;
}

#[tokio::test]
async fn a_role_change_committed_while_the_sign_in_verifies_is_the_session_role() {
    let test_db = TestDatabase::create().await;
    let (pool, created) = setup(&test_db).await;

    let held = HeldSignIn::start(&pool, PASSWORD).await;
    let mut tx = system_tx(&pool).await;
    sqlx::query("UPDATE users SET org_role = 'admin' WHERE id = $1")
        .bind(created.owner_id.as_uuid())
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let signed_in = held.finish().await.expect("the password still matches");

    assert_eq!(signed_in.principal.org_role(), OrgRole::Admin);
    assert_eq!(signed_in.principal.user_id(), created.owner_id);
    assert_eq!(sessions_of(&pool, &created).await, 1);
    pool.close().await;
}

#[tokio::test]
async fn a_sign_in_with_nothing_changed_while_it_verifies_succeeds() {
    let test_db = TestDatabase::create().await;
    let (pool, created) = setup(&test_db).await;

    let held = HeldSignIn::start(&pool, PASSWORD).await;
    let signed_in = held.finish().await.expect("the sign-in succeeds");

    assert_eq!(signed_in.principal.org_role(), OrgRole::Owner);
    assert_eq!(sessions_of(&pool, &created).await, 1);
    pool.close().await;
}

#[tokio::test]
async fn a_deactivation_holding_the_organization_row_commits_and_refuses_the_sign_in() {
    let test_db = TestDatabase::create().await;
    let (pool, created) = setup(&test_db).await;
    let earlier =
        testing::insert_session(&pool, created.organization_id, created.owner_id, now()).await;

    let mut held = HeldSignIn::start(&pool, PASSWORD).await;
    let (mut deactivation, deactivation_pid) =
        lock_organization_as_team_writers_do(&pool, &created).await;

    // The sign-in now stores its session: it waits for the deactivation's organization lock.
    held.release();
    testing::until_waiters_on_or_done(&pool, deactivation_pid, 1, &mut held.task).await;

    // The deactivation goes on to the user row, which the waiting sign-in must not hold.
    sqlx::query("UPDATE users SET status = 'deactivated' WHERE id = $1")
        .bind(created.owner_id.as_uuid())
        .execute(&mut *deactivation)
        .await
        .expect("the deactivation updates the user without a deadlock");
    let ended = sqlx::query(
        "UPDATE sessions SET revoked_at = to_timestamp($2::float8 / 1000000) WHERE user_id = $1",
    )
    .bind(created.owner_id.as_uuid())
    .bind(now().as_microsecond())
    .execute(&mut *deactivation)
    .await
    .expect("the deactivation revokes the sessions")
    .rows_affected();
    deactivation
        .commit()
        .await
        .expect("the deactivation commits");

    assert_eq!(ended, 1, "the deactivation ended the earlier session");
    assert_invalid_credentials(held.task.await.unwrap(), &created);
    assert_eq!(
        sessions_of(&pool, &created).await,
        1,
        "the earlier session is revoked (its row stays for the purge)"
    );
    assert!(
        ats_core::auth::sessions::resolve(&pool, &earlier, now())
            .await
            .unwrap()
            .is_none(),
        "no session outlives the deactivation"
    );
    pool.close().await;
}

#[tokio::test]
async fn a_role_change_holding_the_organization_row_commits_and_is_the_session_role() {
    let test_db = TestDatabase::create().await;
    let (pool, created) = setup(&test_db).await;

    let mut held = HeldSignIn::start(&pool, PASSWORD).await;
    let (mut role_change, role_change_pid) =
        lock_organization_as_team_writers_do(&pool, &created).await;

    held.release();
    testing::until_waiters_on_or_done(&pool, role_change_pid, 1, &mut held.task).await;

    sqlx::query("UPDATE users SET org_role = 'admin' WHERE id = $1")
        .bind(created.owner_id.as_uuid())
        .execute(&mut *role_change)
        .await
        .expect("the role change updates the user without a deadlock");
    role_change.commit().await.expect("the role change commits");

    let signed_in = held
        .task
        .await
        .unwrap()
        .expect("the password still matches");
    assert_eq!(signed_in.principal.org_role(), OrgRole::Admin);
    assert_eq!(sessions_of(&pool, &created).await, 1);
    pool.close().await;
}

/// A password change from another session, written as the route writes it:
/// the authorization lock, the user row lock, the hash, then revocation of
/// every session but the caller's own.
async fn change_password_as_the_route_does(
    pool: &PgPool,
    created: &Bootstrapped,
    keep_session_id: ats_core::ids::SessionId,
    new_password: &str,
) {
    let hash = Argon2Passwords::new().hash(new_password).unwrap();
    let mut tx = testing::tenant_tx(pool, created.organization_id).await;
    ats_core::repo::authorization::lock_user(&mut tx, created.owner_id)
        .await
        .unwrap();
    ats_core::repo::users::lock_for_sign_in(&mut tx, created.owner_id)
        .await
        .unwrap();
    ats_core::repo::users::set_password_hash(&mut tx, created.owner_id, &hash)
        .await
        .unwrap();
    ats_core::repo::sessions::revoke_for_user(
        &mut tx,
        created.owner_id,
        Some(keep_session_id),
        now(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn a_password_change_committed_while_the_sign_in_verifies_refuses_the_sign_in() {
    let test_db = TestDatabase::create().await;
    let (pool, created) = setup(&test_db).await;
    let other =
        testing::insert_session(&pool, created.organization_id, created.owner_id, now()).await;
    let other_id = ats_core::auth::sessions::resolve(&pool, &other, now())
        .await
        .unwrap()
        .expect("the other session")
        .0
        .session_id();

    let held = HeldSignIn::start(&pool, PASSWORD).await;
    change_password_as_the_route_does(&pool, &created, other_id, NEW_PASSWORD).await;
    let result = held.finish().await;

    assert_invalid_credentials(result, &created);
    assert_eq!(
        throttle_failures(&pool).await,
        [1, 1],
        "the refusal charges its one reservation once"
    );
    assert_eq!(
        sessions_of(&pool, &created).await,
        1,
        "only the caller's session stays"
    );
    assert!(
        ats_core::auth::sessions::resolve(&pool, &other, now())
            .await
            .unwrap()
            .is_some(),
        "the password-changing session was kept"
    );
    assert_reset_hash_kept(testing::password_hash(&pool, created.owner_id).await);
    pool.close().await;
}

/// Test-only advisory-lock key pausing session inserts: no production lock takes it.
const SESSION_INSERT_PAUSE_KEY: i64 = 987_654_321;

/// Pauses every session insert on an advisory lock the test holds, so a
/// sign-in can be held after it locked the user row and before it commits.
/// Returns the holding transaction and its backend PID.
async fn pause_session_inserts(pool: &PgPool) -> (Transaction<'static, Postgres>, i32) {
    sqlx::raw_sql(&format!(
        "CREATE FUNCTION pause_session_insert() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             PERFORM pg_advisory_xact_lock({SESSION_INSERT_PAUSE_KEY});
             RETURN NEW;
         END
         $$",
    ))
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "CREATE TRIGGER pause_session_insert BEFORE INSERT ON sessions \
         FOR EACH ROW EXECUTE FUNCTION pause_session_insert()",
    )
    .execute(pool)
    .await
    .unwrap();
    let mut holder = system_tx(pool).await;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(SESSION_INSERT_PAUSE_KEY)
        .execute(&mut *holder)
        .await
        .unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *holder)
        .await
        .unwrap();
    (holder, pid)
}

#[tokio::test]
async fn a_sign_in_past_the_user_lock_is_revoked_by_a_reset_confirmation() {
    let test_db = TestDatabase::create().await;
    let (pool, created) = setup(&test_db).await;
    let link = password_reset::prepare(&pool, SLUG, EMAIL, now(), LOCK_TIMEOUT)
        .await
        .unwrap()
        .expect("an active owner gets a link");
    let (holder, holder_pid) = pause_session_inserts(&pool).await;

    let mut held = HeldSignIn::start(&pool, PASSWORD).await;
    held.release();
    // The sign-in holds the user row and waits at its session insert.
    testing::until_waiters_on_or_done(&pool, holder_pid, 1, &mut held.task).await;

    let mut confirming = {
        let pool = pool.clone();
        let token = link.token;
        tokio::spawn(async move { confirm_reset(&pool, &token).await })
    };
    // The reset waits on the user row behind the sign-in.
    testing::until_waiters_on_or_done(&pool, holder_pid, 2, &mut confirming).await;
    holder.commit().await.unwrap();

    let signed_in = held
        .task
        .await
        .unwrap()
        .expect("the sign-in signed in with the old password");
    assert_eq!(
        confirming.await.unwrap(),
        1,
        "the reset revoked the new session"
    );
    assert!(
        ats_core::auth::sessions::resolve(&pool, &signed_in.token, now())
            .await
            .unwrap()
            .is_none(),
        "no session started with the old password stays live"
    );
    assert_eq!(
        sessions_of(&pool, &created).await,
        1,
        "its row stays, revoked"
    );
    assert_reset_hash_kept(testing::password_hash(&pool, created.owner_id).await);
    pool.close().await;
}

#[tokio::test]
async fn a_sign_in_past_the_user_lock_is_revoked_by_a_password_change() {
    let test_db = TestDatabase::create().await;
    let (pool, created) = setup(&test_db).await;
    let other =
        testing::insert_session(&pool, created.organization_id, created.owner_id, now()).await;
    let other_id = ats_core::auth::sessions::resolve(&pool, &other, now())
        .await
        .unwrap()
        .expect("the other session")
        .0
        .session_id();
    let (holder, holder_pid) = pause_session_inserts(&pool).await;

    let mut held = HeldSignIn::start(&pool, PASSWORD).await;
    held.release();
    testing::until_waiters_on_or_done(&pool, holder_pid, 1, &mut held.task).await;

    let mut changing = {
        let pool = pool.clone();
        let created = created.clone();
        tokio::spawn(async move {
            change_password_as_the_route_does(&pool, &created, other_id, NEW_PASSWORD).await
        })
    };
    testing::until_waiters_on_or_done(&pool, holder_pid, 2, &mut changing).await;
    holder.commit().await.unwrap();

    let signed_in = held
        .task
        .await
        .unwrap()
        .expect("the sign-in signed in with the old password");
    changing.await.unwrap();
    assert!(
        ats_core::auth::sessions::resolve(&pool, &signed_in.token, now())
            .await
            .unwrap()
            .is_none(),
        "no session started with the old password stays live"
    );
    assert!(
        ats_core::auth::sessions::resolve(&pool, &other, now())
            .await
            .unwrap()
            .is_some(),
        "the password-changing session was kept"
    );
    assert_reset_hash_kept(testing::password_hash(&pool, created.owner_id).await);
    pool.close().await;
}

#[tokio::test]
async fn a_concurrent_rehash_of_the_same_password_does_not_refuse_the_sign_in() {
    let test_db = TestDatabase::create().await;
    let (pool, created) = setup(&test_db).await;
    weaken_owner_hash(&pool, &created).await;

    // The first sign-in verified the weak hash and waits; a second one verifies the same
    // hash, rehashes it and commits: the stored hash is now another salted hash of the password.
    // The held one is the earlier sign-in and commits last.
    let earlier = Timestamp::from_second(now().as_second() + 60).unwrap();
    let later = Timestamp::from_second(now().as_second() + 120).unwrap();
    let held = HeldSignIn::start_at(&pool, PASSWORD, earlier).await;
    let second = plain_sign_in_at(&pool, PASSWORD, later)
        .await
        .expect("the second sign-in succeeds");
    assert!(second.rehashed);
    let rehashed = testing::password_hash(&pool, created.owner_id).await;
    let signed_in = held
        .finish()
        .await
        .expect("the correct password is not refused by a concurrent rehash");

    assert_eq!(signed_in.principal.user_id(), created.owner_id);
    assert_eq!(sessions_of(&pool, &created).await, 2);
    assert_eq!(
        last_sign_in_at(&pool, &created).await,
        later,
        "the earlier sign-in, committing last, does not move the last sign-in back"
    );
    assert_eq!(
        testing::password_hash(&pool, created.owner_id).await,
        rehashed,
        "the retry keeps the hash the other sign-in wrote"
    );
    assert_eq!(
        throttle_failures(&pool).await,
        [0],
        "both sign-ins gave their reservation back; the pair's failures are cleared"
    );
    pool.close().await;
}

#[tokio::test]
async fn a_deactivation_waits_for_a_sign_in_past_the_user_lock_and_then_ends_its_session() {
    let test_db = TestDatabase::create().await;
    let (pool, created) = setup(&test_db).await;
    let (holder, holder_pid) = pause_session_inserts(&pool).await;

    let mut held = HeldSignIn::start(&pool, PASSWORD).await;
    held.release();
    // The sign-in holds the user row and waits at its session insert.
    testing::until_waiters_on_or_done(&pool, holder_pid, 1, &mut held.task).await;

    // The deactivation, as `routes/users.rs` writes it: the authorization lock, the
    // organization row, the status, then every session of the user.
    let mut deactivating = {
        let pool = pool.clone();
        let created = created.clone();
        tokio::spawn(async move {
            let mut tx = testing::tenant_tx(&pool, created.organization_id).await;
            ats_core::repo::authorization::lock_user(&mut tx, created.owner_id)
                .await
                .unwrap();
            ats_core::repo::organizations::lock(&mut tx).await.unwrap();
            ats_core::repo::users::set_status(&mut tx, created.owner_id, UserStatus::Deactivated)
                .await
                .unwrap();
            let ended =
                ats_core::repo::sessions::revoke_for_user(&mut tx, created.owner_id, None, now())
                    .await
                    .unwrap();
            tx.commit().await.unwrap();
            ended
        })
    };
    // The deactivation waits on the user row behind the sign-in.
    testing::until_waiters_on_or_done(&pool, holder_pid, 2, &mut deactivating).await;
    holder.commit().await.unwrap();

    let signed_in = held
        .task
        .await
        .unwrap()
        .expect("the sign-in held the user row first");
    assert_eq!(
        deactivating.await.unwrap(),
        1,
        "the deactivation revoked the new session"
    );
    assert!(
        ats_core::auth::sessions::resolve(&pool, &signed_in.token, now())
            .await
            .unwrap()
            .is_none(),
        "no session started before the deactivation stays live"
    );
    assert_eq!(
        sessions_of(&pool, &created).await,
        1,
        "its row stays, revoked"
    );
    pool.close().await;
}

const RESET_INSERT_PAUSE_KEY: i64 = 7_346_912;

/// Holds every insert of a reset token on an advisory lock that the returned transaction owns,
/// so a request stops between deleting the earlier links and committing its own.
async fn pause_reset_token_inserts(pool: &PgPool) -> (Transaction<'static, Postgres>, i32) {
    sqlx::raw_sql(&format!(
        "CREATE FUNCTION pause_reset_token_insert() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             PERFORM pg_advisory_xact_lock({RESET_INSERT_PAUSE_KEY});
             RETURN NEW;
         END
         $$",
    ))
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "CREATE TRIGGER pause_reset_token_insert BEFORE INSERT ON password_reset_tokens \
         FOR EACH ROW EXECUTE FUNCTION pause_reset_token_insert()",
    )
    .execute(pool)
    .await
    .unwrap();
    let mut holder = system_tx(pool).await;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(RESET_INSERT_PAUSE_KEY)
        .execute(&mut *holder)
        .await
        .unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *holder)
        .await
        .unwrap();
    (holder, pid)
}

fn request_link(pool: &PgPool) -> JoinHandle<password_reset::ResetLink> {
    let pool = pool.clone();
    tokio::spawn(async move {
        password_reset::prepare(&pool, SLUG, EMAIL, now(), LOCK_TIMEOUT)
            .await
            .expect("prepare the link")
            .expect("a link for the owner")
    })
}

/// Two overlapping reset requests leave one link, the one of the request that committed last.
#[tokio::test]
async fn overlapping_reset_requests_leave_only_the_newest_link() {
    let test_db = TestDatabase::create().await;
    let (pool, created) = setup(&test_db).await;
    let (holder, holder_pid) = pause_reset_token_inserts(&pool).await;

    let first = request_link(&pool);
    testing::until_waiters_on(&pool, holder_pid, 1).await;
    let second = request_link(&pool);
    testing::until_waiters_on(&pool, holder_pid, 2).await;
    holder.commit().await.unwrap();

    let first = first.await.unwrap();
    let second = second.await.unwrap();
    let mut tx = system_tx(&pool).await;
    let unused: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM password_reset_tokens WHERE user_id = $1 AND used_at IS NULL",
    )
    .bind(created.owner_id.as_uuid())
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(unused, 1);
    let older = password_reset::confirm(
        &pool,
        Arc::new(Argon2Passwords::new()),
        &first.token,
        Secret::new(NEW_PASSWORD.to_owned()),
        now(),
    )
    .await;
    assert!(
        matches!(older, Err(password_reset::ConfirmError::InvalidToken)),
        "{older:?}"
    );
    confirm_reset(&pool, &second.token).await;
}
