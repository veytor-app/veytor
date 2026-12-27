//! ATS-001 S1 AC 3: `ats-api bootstrap` reads the password from standard input only and creates
//! the organization, its business unit, and its active owner in one transaction; invalid input
//! or a taken slug writes nothing and exits non-zero, naming the field and never echoing the
//! password; with `--if-absent` a taken slug exits `0` and writes nothing.

mod common;

use std::io::{ErrorKind, Write};
use std::process::{Child, ChildStdin, Command, Output, Stdio};

use ats_core::db;
use ats_core::testing::{self, TestDatabase};
use sqlx::PgPool;

const PASSWORD: &str = "Tr0ub4dor & 3 horses";

fn run(test_db: &TestDatabase, args: &[&str], stdin: &str) -> Output {
    let mut child = spawn(test_db, args);
    write_stdin(child.stdin.take().unwrap(), stdin);
    child.wait_with_output().unwrap()
}

fn spawn(test_db: &TestDatabase, args: &[&str]) -> Child {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ats-api"));
    command
        .env_clear()
        .env("DATABASE_URL", test_db.url())
        .env("RUST_LOG", "debug")
        // A password in the environment is never read.
        .env("PASSWORD", "planted-environment-password")
        .env("OWNER_PASSWORD", "planted-environment-password")
        .arg("bootstrap")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Ok(path) = std::env::var("PATH") {
        command.env("PATH", path);
    }
    command.spawn().expect("run ats-api bootstrap")
}

/// Writes `input` to the child's standard input, then closes it.
///
/// A child that rejects its arguments can exit before it reads standard input; the write then
/// meets a closed pipe. That is expected: each test judges the child by its exit status and
/// output. Every other write error still fails the test.
fn write_stdin(mut stdin: ChildStdin, input: &str) {
    match stdin.write_all(input.as_bytes()) {
        Err(error) if error.kind() != ErrorKind::BrokenPipe => {
            panic!("write the standard input of ats-api bootstrap: {error}")
        }
        _ => {}
    }
}

fn args<'a>(slug: &'a str, country: &'a str, email: &'a str) -> Vec<&'a str> {
    vec![
        "--org-slug",
        slug,
        "--org-name",
        "Acme Brasil",
        "--country",
        country,
        "--owner-email",
        email,
        "--owner-name",
        "Ana Souza",
    ]
}

fn text(output: &Output) -> (String, String) {
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

async fn migrated(test_db: &TestDatabase) -> PgPool {
    let pool = db::connect(&test_db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    pool
}

async fn row_counts(pool: &PgPool) -> [usize; 3] {
    [
        testing::snapshot(pool, "organizations").await.len(),
        testing::snapshot(pool, "business_units").await.len(),
        testing::snapshot(pool, "users").await.len(),
    ]
}

fn assert_no_secret(output: &Output, password: &str) {
    let (stdout, stderr) = text(output);
    for stream in [&stdout, &stderr] {
        assert!(
            !stream.contains(password),
            "the password was echoed: {stream}"
        );
        assert!(!stream.contains("planted"), "{stream}");
    }
}

#[tokio::test]
async fn bootstrap_creates_the_organization_its_unit_and_its_active_owner() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;

    let output = run(
        &test_db,
        &args("acme-br", "BR", "Ana@Example.com"),
        &format!("{PASSWORD}\n"),
    );

    assert!(output.status.success(), "{output:?}");
    assert_no_secret(&output, PASSWORD);
    let (stdout, stderr) = text(&output);
    for stream in [&stdout, &stderr] {
        assert!(
            !stream.to_lowercase().contains("ana@example.com"),
            "{stream}"
        );
    }
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 2, "{stdout}");
    let organization_id = lines[0].strip_prefix("organization_id=").expect("the ID");
    assert_eq!(lines[1], "slug=acme-br");

    let organizations = testing::snapshot(&pool, "organizations").await;
    assert_eq!(organizations.len(), 1);
    assert!(organizations[0].contains(organization_id));
    assert!(organizations[0].contains("\"name\":\"Acme Brasil\""));
    let units = testing::snapshot(&pool, "business_units").await;
    assert_eq!(units.len(), 1);
    for expected in [
        "\"name\":\"Acme Brasil\"",
        "\"country_code\":\"BR\"",
        "\"currency_code\":\"BRL\"",
        "\"distance_unit\":\"km\"",
        "\"is_external_client\":false",
        "\"archived_at\":null",
    ] {
        assert!(units[0].contains(expected), "{expected}: {}", units[0]);
    }
    let users = testing::snapshot(&pool, "users").await;
    assert_eq!(users.len(), 1);
    for expected in [
        "\"email\":\"ana@example.com\"",
        "\"display_name\":\"Ana Souza\"",
        "\"org_role\":\"owner\"",
        "\"status\":\"active\"",
        "\"password_hash\":\"$argon2id$v=19$m=19456,t=2,p=1$",
    ] {
        assert!(users[0].contains(expected), "{expected}: {}", users[0]);
    }

    // The owner signs in with the password from standard input, without its line break.
    let router = common::auth_router(
        &pool,
        std::sync::Arc::new(ats_core::ai::ManualClock::new(common::start_time())),
        ats_core::testing::CountingPasswords::new(ats_core::auth::password::Argon2Passwords::new()),
        Vec::new(),
    );
    let response = common::sign_in(&router, "acme-br", "ana@example.com", PASSWORD).await;
    assert_eq!(response.status, 200, "{}", response.text);

    // Another slug adds another tenant.
    let output = run(&test_db, &args("globex", "US", "ana@example.com"), PASSWORD);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(row_counts(&pool).await, [2, 2, 2]);
    pool.close().await;
}

#[tokio::test]
async fn a_taken_slug_writes_nothing_and_fails_unless_if_absent() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    assert!(
        run(&test_db, &args("acme", "BR", "ana@example.com"), PASSWORD)
            .status
            .success()
    );
    let before = row_counts(&pool).await;

    let output = run(&test_db, &args("acme", "US", "zoe@example.com"), PASSWORD);
    assert_ne!(output.status.code(), Some(0), "{output:?}");
    let (_, stderr) = text(&output);
    assert!(stderr.contains("--org-slug is already taken"), "{stderr}");
    assert_no_secret(&output, PASSWORD);
    assert_eq!(row_counts(&pool).await, before);

    let mut if_absent = args("acme", "US", "zoe@example.com");
    if_absent.push("--if-absent");
    let output = run(&test_db, &if_absent, PASSWORD);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_no_secret(&output, PASSWORD);
    assert_eq!(row_counts(&pool).await, before);

    // Re-running the deploy step on a fresh slug still creates it.
    let mut fresh = args("fresh-org", "US", "zoe@example.com");
    fresh.push("--if-absent");
    assert!(run(&test_db, &fresh, PASSWORD).status.success());
    assert_eq!(row_counts(&pool).await, [2, 2, 2]);
    pool.close().await;
}

#[tokio::test]
async fn invalid_input_names_the_field_writes_nothing_and_never_echoes_the_password() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let short = "short-pw-11";
    let cases: Vec<(Vec<&str>, &str, &str)> = vec![
        (
            args("Acme", "BR", "ana@example.com"),
            PASSWORD,
            "--org-slug",
        ),
        (
            args("-acme", "BR", "ana@example.com"),
            PASSWORD,
            "--org-slug",
        ),
        (args("ac", "BR", "ana@example.com"), PASSWORD, "--org-slug"),
        (args("acme", "XX", "ana@example.com"), PASSWORD, "--country"),
        (args("acme", "br", "ana@example.com"), PASSWORD, "--country"),
        (
            args("acme", "BR", "not-an-email"),
            PASSWORD,
            "--owner-email",
        ),
        (args("acme", "BR", "ana@example.com"), short, "the password"),
        (args("acme", "BR", "ana@example.com"), "", "the password"),
        (
            args("acme", "BR", "ana.long.address@example.com"),
            "ana.long.address@example.com",
            "the password",
        ),
    ];
    for (arguments, password, field) in cases {
        let output = run(&test_db, &arguments, password);
        assert_ne!(output.status.code(), Some(0), "{arguments:?}: {output:?}");
        let (_, stderr) = text(&output);
        assert!(stderr.contains(field), "{field}: {stderr}");
        if !password.is_empty() && !password.contains('@') {
            assert_no_secret(&output, password);
        }
    }
    assert_eq!(row_counts(&pool).await, [0, 0, 0]);
    pool.close().await;
}

#[tokio::test]
async fn the_password_is_never_taken_from_an_argument() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    for extra in [
        vec!["--password", "argument-password-value"],
        vec!["--password=argument-password-value"],
        vec!["argument-password-value"],
    ] {
        let mut arguments = args("acme", "BR", "ana@example.com");
        arguments.extend(extra.iter().copied());
        let output = run(&test_db, &arguments, PASSWORD);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert_no_secret(&output, "argument-password-value");
        assert_no_secret(&output, PASSWORD);
    }
    assert_eq!(row_counts(&pool).await, [0, 0, 0]);
    pool.close().await;
}

#[tokio::test]
async fn an_unmigrated_database_is_refused() {
    let test_db = TestDatabase::create().await;
    let output = run(&test_db, &args("acme", "BR", "ana@example.com"), PASSWORD);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let (_, stderr) = text(&output);
    assert!(stderr.contains("not migrated"), "{stderr}");
    assert_no_secret(&output, PASSWORD);
}

#[tokio::test]
async fn a_database_with_a_gap_below_its_newest_migration_is_refused() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let gap = 20261229000300_i64;
    assert!(gap < db::latest_embedded_version());
    sqlx::query("DELETE FROM _sqlx_migrations WHERE version = $1")
        .bind(gap)
        .execute(&pool)
        .await
        .unwrap();

    let output = run(&test_db, &args("acme", "BR", "ana@example.com"), PASSWORD);

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let (_, stderr) = text(&output);
    assert!(stderr.contains("not migrated"), "{stderr}");
    assert_eq!(row_counts(&pool).await, [0, 0, 0]);
    pool.close().await;
}

#[tokio::test]
async fn a_child_that_exits_before_reading_stdin_is_judged_by_its_exit_code() {
    let test_db = TestDatabase::create().await;
    let mut arguments = args("acme", "BR", "ana@example.com");
    arguments.push("--password=argument-password-value");
    let mut child = spawn(&test_db, &arguments);
    let stdin = child.stdin.take().unwrap();
    // The parser rejects the arguments, so the child exits without reading standard input;
    // waiting first makes the write below always meet a closed pipe.
    let status = child.wait().unwrap();

    write_stdin(stdin, PASSWORD);

    assert_eq!(status.code(), Some(2), "{status:?}");
}

/// Enterprise license spec §7.5: `--org-id` fixes the organization's ID; with `--if-absent` the
/// same slug and ID succeeds, and the same slug with another ID fails.
#[tokio::test]
async fn org_id_fixes_the_organization_id() {
    const ID: &str = "0199c0de-0000-7000-8000-000000000001";
    const OTHER: &str = "0199c0de-0000-7000-8000-000000000002";
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let with_id = |slug: &'static str, id: &'static str| {
        let mut list = args(slug, "BR", "ana@example.com");
        list.extend(["--org-id", id, "--if-absent"]);
        run(&test_db, &list, PASSWORD)
    };

    let created = with_id("acme", ID);
    assert_eq!(created.status.code(), Some(0), "{:?}", text(&created));
    assert!(text(&created).0.contains(&format!("organization_id={ID}")));
    assert_eq!(with_id("acme", ID).status.code(), Some(0));

    for (slug, id, message) in [
        ("acme", OTHER, "--org-slug is already taken"),
        ("globex", ID, "--org-id is already taken"),
        ("globex", "not-a-uuid", "--org-id must be a UUID"),
    ] {
        let refused = with_id(slug, id);
        assert_eq!(refused.status.code(), Some(2), "{slug} {id}");
        assert!(text(&refused).1.contains(message), "{:?}", text(&refused));
    }
    assert_eq!(row_counts(&pool).await, [1, 1, 1]);
    pool.close().await;
}

/// An older build would ignore the rules a newer version brought, so it writes nothing there.
#[tokio::test]
async fn a_database_that_a_newer_version_updated_is_refused_before_any_write() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let newer = db::latest_embedded_version() + 1;
    sqlx::query(
        "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time)
         VALUES ($1, 'from a newer version', true, '\\x00'::bytea, 0)",
    )
    .bind(newer)
    .execute(&pool)
    .await
    .unwrap();
    let expected = db::DbError::NewerDatabase { version: newer }.to_string();

    for if_absent in [false, true] {
        let mut arguments = args("acme", "BR", "ana@example.com");
        if if_absent {
            arguments.push("--if-absent");
        }
        let output = run(&test_db, &arguments, PASSWORD);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let (stdout, stderr) = text(&output);
        assert!(stderr.contains(&expected), "{stderr}");
        assert!(stdout.is_empty(), "{stdout}");
        assert_no_secret(&output, PASSWORD);
        assert_eq!(row_counts(&pool).await, [0, 0, 0]);
    }
    pool.close().await;
}
