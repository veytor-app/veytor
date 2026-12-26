//! Startup: configuration, migrations on start, and refusal to serve a diverged database.

mod common;

use std::process::{Command, Output};

use ats_api::app::{ApiConfig, PreparedApi, StartupError};
use ats_core::db::{self, DbError};
use ats_core::testing::TestDatabase;
use common::get;

fn config_for(test_db: &TestDatabase, migrate_on_start: bool) -> ApiConfig {
    let mut config = ApiConfig::from_lookup(|name| match name {
        "IDENTITY_DIGEST_KEY" => Some(ats_core::testing::TEST_IDENTITY_DIGEST_KEY.to_owned()),
        "PIPELINE_CURSOR_KEY" => Some(ats_core::testing::TEST_PIPELINE_CURSOR_KEY.to_owned()),
        "OFFER_LINK_KEY" => Some(ats_core::testing::TEST_OFFER_LINK_KEY.to_owned()),
        "TALENT_SEARCH_CURSOR_KEY" => {
            Some(ats_core::testing::TEST_TALENT_SEARCH_CURSOR_KEY.to_owned())
        }
        "DATABASE_URL" => Some(test_db.url()),
        "VEYTOR_MIGRATE_ON_START" => Some(migrate_on_start.to_string()),
        _ => None,
    })
    .expect("config");
    config.database = test_db.settings();
    config
}

fn api_binary(envs: &[(&str, &str)], args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ats-api"));
    command.env_clear().args(args);
    command.env(
        "IDENTITY_DIGEST_KEY",
        ats_core::testing::TEST_IDENTITY_DIGEST_KEY,
    );
    command.env(
        "PIPELINE_CURSOR_KEY",
        ats_core::testing::TEST_PIPELINE_CURSOR_KEY,
    );
    command.env("OFFER_LINK_KEY", ats_core::testing::TEST_OFFER_LINK_KEY);
    command.env(
        "TALENT_SEARCH_CURSOR_KEY",
        ats_core::testing::TEST_TALENT_SEARCH_CURSOR_KEY,
    );
    if let Ok(path) = std::env::var("PATH") {
        command.env("PATH", path);
    }
    for (key, value) in envs {
        command.env(key, value);
    }
    command.output().expect("run ats-api")
}

async fn tamper_first_checksum(test_db: &TestDatabase) -> i64 {
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    let version = db::embedded_versions().next().expect("a migration");
    sqlx::query("UPDATE _sqlx_migrations SET checksum = '\\x00'::bytea WHERE version = $1")
        .bind(version)
        .execute(&pool)
        .await
        .expect("tamper");
    pool.close().await;
    version
}

#[tokio::test]
async fn starting_on_an_empty_database_applies_every_migration() {
    let test_db = TestDatabase::create().await;

    let api = PreparedApi::prepare(&config_for(&test_db, true))
        .await
        .expect("prepare");

    let response = get(&api.router(), "/readyz").await;
    assert_eq!(response.status, 200, "{}", response.text);
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    assert_eq!(
        db::latest_applied_version(&pool).await.expect("latest"),
        Some(db::latest_embedded_version())
    );
    let vector: Option<String> =
        sqlx::query_scalar("SELECT extversion FROM pg_extension WHERE extname = 'vector'")
            .fetch_optional(&pool)
            .await
            .expect("query");
    assert!(vector.is_some());
    let queue_schema: bool = sqlx::query_scalar("SELECT to_regclass('underway.task') IS NOT NULL")
        .fetch_one(&pool)
        .await
        .expect("query");
    assert!(queue_schema, "the job queue migrations ran at startup");
    pool.close().await;
}

/// Sends one HTTP/1.1 request over a plain socket and returns the status line.
async fn status_line(addr: std::net::SocketAddr, path: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(addr).await.expect("connect");
    stream
        .write_all(
            format!("GET {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n").as_bytes(),
        )
        .await
        .expect("write request");
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .await
        .expect("read response");
    response.lines().next().unwrap_or_default().to_owned()
}

#[tokio::test]
async fn serving_runs_the_job_workers_and_stops_them_on_shutdown() {
    let test_db = TestDatabase::create().await;
    let api = PreparedApi::prepare(&config_for(&test_db, true))
        .await
        .expect("prepare");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(api.serve(listener, async move {
        let _ = stopped.await;
    }));

    // The server answers only after its workers started.
    assert_eq!(status_line(addr, "/healthz").await, "HTTP/1.1 200 OK");
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    let queues: Vec<String> =
        sqlx::query_scalar("SELECT name FROM underway.task_queue ORDER BY name")
            .fetch_all(&pool)
            .await
            .expect("list queues");
    assert_eq!(
        queues,
        vec![
            ats_core::queue::EVALUATE_FIT_QUEUE.to_owned(),
            ats_core::queue::EXPLAIN_FIT_QUEUE.to_owned(),
            "fit.reconcile_embedding_digests".to_owned(),
            "fit.reconcile_rescore_runs".to_owned(),
            ats_core::queue::RECOVER_RESCORE_QUEUE.to_owned(),
            ats_core::queue::REEVALUATE_FIT_QUEUE.to_owned(),
            ats_core::queue::RESCORE_APPLICATION_QUEUE.to_owned(),
            ats_core::queue::RESCORE_JOB_QUEUE.to_owned(),
            ats_core::queue::RESCORE_ORGANIZATION_QUEUE.to_owned(),
            ats_workers::PURGE_RATE_WINDOWS_JOB.to_owned(),
            ats_workers::RECORD_ADDRESSES_JOB.to_owned(),
            ats_workers::PIPELINE_COUNTS_FOLD_JOB.to_owned(),
            ats_workers::PIPELINE_EVENTS_SWEEP_JOB.to_owned(),
            ats_core::queue::STAGE_ENTRY_QUEUE.to_owned(),
            "pipeline.stage_entry_recovery".to_owned(),
            ats_core::privacy::jobs::DELETE_OBJECTS_JOB.to_owned(),
            ats_core::privacy::jobs::RECOVER_KEY_NOTICES_JOB.to_owned(),
            ats_core::privacy::jobs::RETENTION_SWEEP_JOB.to_owned(),
            ats_core::privacy::jobs::SWEEP_ORGANIZATION_JOB.to_owned(),
            "queue.upkeep".to_owned(),
            ats_core::queue::PARSE_RESUME_QUEUE.to_owned(),
            ats_core::queue::PURGE_AI_DERIVED_QUEUE.to_owned(),
            ats_core::queue::RECOVER_RESUMES_QUEUE.to_owned(),
            ats_core::privacy::jobs::DELETE_DUE_OBJECTS_JOB.to_owned(),
            ats_core::privacy::jobs::ENQUEUE_DUE_DELETIONS_JOB.to_owned(),
            ats_workers::NOOP_JOB.to_owned(),
            ats_core::talent::queue::BACKFILL_QUEUE.to_owned(),
            ats_core::talent::queue::MAINTAIN_QUEUE.to_owned(),
            ats_workers::talent_jobs::SWEEP_JOB.to_owned(),
            ats_core::talent::queue::PURGE_QUEUE.to_owned(),
            ats_core::talent::queue::REFRESH_QUEUE.to_owned(),
            ats_core::webhooks::DISPATCH_QUEUE.to_owned(),
            ats_workers::webhooks::RECOVERY_JOB.to_owned(),
            ats_workers::webhooks::RETENTION_JOB.to_owned(),
        ]
    );
    pool.close().await;

    stop.send(()).expect("server still running");
    server
        .await
        .expect("server task")
        .expect("serve and worker shutdown return without error");
}

#[tokio::test]
async fn migrate_on_start_false_skips_migrations_and_needs_a_migrated_database_for_the_key_check() {
    let test_db = TestDatabase::create().await;

    // Nothing applies the migrations, and the identity key check needs their table: the API
    // refuses to start and says why, instead of serving with a key nobody checked.
    let err = PreparedApi::prepare(&config_for(&test_db, false))
        .await
        .expect_err("an unmigrated database cannot hold the key check");
    assert!(matches!(err, StartupError::IdentityKey(_)), "{err:?}");
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    assert_eq!(
        db::latest_applied_version(&pool).await.ok().flatten(),
        None,
        "no migration was applied"
    );
    pool.close().await;

    // Migrated by the operator (`ats-api migrate`), the same configuration starts and is ready.
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    pool.close().await;
    let api = PreparedApi::prepare(&config_for(&test_db, false))
        .await
        .expect("prepare");
    assert_eq!(get(&api.router(), "/readyz").await.status, 200);
}

#[tokio::test]
async fn a_diverged_database_stops_startup_with_the_version() {
    let test_db = TestDatabase::create().await;
    let version = tamper_first_checksum(&test_db).await;

    let err = PreparedApi::prepare(&config_for(&test_db, true))
        .await
        .expect_err("must not start");

    assert!(
        matches!(err, StartupError::Database(DbError::Diverged { version: v }) if v == version),
        "{err:?}"
    );
}

#[tokio::test]
async fn the_binary_exits_non_zero_on_a_diverged_database_before_listening() {
    let test_db = TestDatabase::create().await;
    let version = tamper_first_checksum(&test_db).await;
    // Reserve a port, release it, and make sure the API never binds it.
    let probe = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = probe.local_addr().expect("addr").to_string();
    drop(probe);

    let output = api_binary(
        &[
            ("DATABASE_URL", &test_db.url()),
            ("VEYTOR_LISTEN_ADDR", &addr),
        ],
        &[],
    );

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(&format!("applied migration {version}")),
        "{stderr}"
    );
    assert!(
        std::net::TcpStream::connect(&addr).is_err(),
        "the API never listened"
    );
}

#[test]
fn a_missing_database_url_exits_non_zero_and_names_the_variable() {
    for args in [&[][..], &["migrate"][..]] {
        let output = api_binary(&[], args);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("DATABASE_URL"), "{stderr}");
    }
}

#[test]
fn an_invalid_variable_is_named_but_its_value_is_not_printed() {
    let output = api_binary(&[("DATABASE_URL", "mysql://user:pw-value@host/db")], &[]);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("DATABASE_URL"), "{stderr}");
    assert!(!stderr.contains("pw-value"), "{stderr}");
}

/// S5 AC 6: an unknown `LLM_PROVIDER` stops the API at startup with a fixed-text error; there
/// is no fallback provider.
#[test]
fn an_unknown_llm_provider_fails_at_startup() {
    let output = api_binary(
        &[
            ("DATABASE_URL", "postgres://user:pw@127.0.0.1:9/db"),
            ("LLM_PROVIDER", "planted-provider"),
            ("LLM_MODEL", "m"),
            ("LLM_API_KEY", "planted-key"),
        ],
        &[],
    );
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("ats-api: configuration error: LLM_PROVIDER has an invalid value"),
        "{stderr}"
    );
    assert!(!stderr.contains("planted"), "{stderr}");
}

#[test]
fn llm_settings_are_part_of_the_typed_configuration() {
    let base = |name: &str| match name {
        "IDENTITY_DIGEST_KEY" => Some(ats_core::testing::TEST_IDENTITY_DIGEST_KEY.to_owned()),
        "PIPELINE_CURSOR_KEY" => Some(ats_core::testing::TEST_PIPELINE_CURSOR_KEY.to_owned()),
        "OFFER_LINK_KEY" => Some(ats_core::testing::TEST_OFFER_LINK_KEY.to_owned()),
        "TALENT_SEARCH_CURSOR_KEY" => {
            Some(ats_core::testing::TEST_TALENT_SEARCH_CURSOR_KEY.to_owned())
        }
        "DATABASE_URL" => Some("postgres://user:pw@127.0.0.1:9/db".to_owned()),
        _ => None,
    };
    let config = ApiConfig::from_lookup(base).expect("no LLM provider is fine");
    assert_eq!(config.llm.provider(), None);
    let config = ApiConfig::from_lookup(|name| match name {
        "LLM_PROVIDER" => Some("ollama".to_owned()),
        "LLM_MODEL" => Some("m".to_owned()),
        other => base(other),
    })
    .expect("config");
    assert_eq!(
        config.llm.provider(),
        Some(ats_core::ai::ProviderKind::Ollama)
    );
    assert_eq!(
        ApiConfig::from_lookup(|name| match name {
            "LLM_PROVIDER" => Some("anthropic".to_owned()),
            "LLM_MODEL" => Some("m".to_owned()),
            other => base(other),
        })
        .unwrap_err(),
        ats_core::config::ConfigError::Missing {
            name: "LLM_API_KEY"
        }
    );
}

#[test]
fn email_settings_are_part_of_the_typed_configuration() {
    let base = |name: &str| match name {
        "IDENTITY_DIGEST_KEY" => Some(ats_core::testing::TEST_IDENTITY_DIGEST_KEY.to_owned()),
        "PIPELINE_CURSOR_KEY" => Some(ats_core::testing::TEST_PIPELINE_CURSOR_KEY.to_owned()),
        "OFFER_LINK_KEY" => Some(ats_core::testing::TEST_OFFER_LINK_KEY.to_owned()),
        "TALENT_SEARCH_CURSOR_KEY" => {
            Some(ats_core::testing::TEST_TALENT_SEARCH_CURSOR_KEY.to_owned())
        }
        "DATABASE_URL" => Some("postgres://user:pw@127.0.0.1:9/db".to_owned()),
        _ => None,
    };
    let config = ApiConfig::from_lookup(base).expect("no email backend is fine");
    assert_eq!(config.email, None);
    let config = ApiConfig::from_lookup(|name| match name {
        "EMAIL_BACKEND" => Some("smtp".to_owned()),
        "EMAIL_FROM" => Some("Veytor <no-reply@veytor.test>".to_owned()),
        "SMTP_HOST" => Some("smtp.example.com".to_owned()),
        other => base(other),
    })
    .expect("config");
    let email = config.email.expect("email settings");
    assert_eq!(email.from.address(), "no-reply@veytor.test");
    assert!(matches!(
        email.backend,
        ats_core::email::EmailBackend::Smtp(_)
    ));
    assert_eq!(
        ApiConfig::from_lookup(|name| match name {
            "EMAIL_BACKEND" => Some("resend".to_owned()),
            "EMAIL_FROM" => Some("no-reply@veytor.test".to_owned()),
            other => base(other),
        })
        .unwrap_err(),
        ats_core::config::ConfigError::Missing {
            name: "RESEND_API_KEY"
        }
    );
}

/// S6: an unknown `EMAIL_BACKEND` or a missing required value stops the API at startup with a
/// fixed-text error that names the variable, never its value.
#[test]
fn invalid_email_settings_fail_at_startup() {
    let db = ("DATABASE_URL", "postgres://user:pw@127.0.0.1:9/db");
    for (envs, message) in [
        (
            vec![db, ("EMAIL_BACKEND", "planted-backend")],
            "ats-api: configuration error: EMAIL_BACKEND has an invalid value",
        ),
        (
            vec![
                db,
                ("EMAIL_BACKEND", "smtp"),
                ("SMTP_HOST", "smtp.example.com"),
            ],
            "ats-api: configuration error: EMAIL_FROM is not set",
        ),
        (
            vec![
                db,
                ("EMAIL_BACKEND", "smtp"),
                ("EMAIL_FROM", "no-reply@veytor.test"),
                ("SMTP_HOST", "smtp.example.com"),
                ("SMTP_TLS", "none"),
                ("SMTP_PASSWORD", "planted-password"),
                ("SMTP_USERNAME", "planted-user"),
            ],
            "ats-api: configuration error: SMTP_TLS has an invalid value",
        ),
    ] {
        let output = api_binary(&envs, &[]);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(message), "{stderr}");
        assert!(!stderr.contains("planted"), "{stderr}");
    }
}

#[test]
fn storage_settings_are_part_of_the_typed_configuration() {
    let base = |name: &str| match name {
        "IDENTITY_DIGEST_KEY" => Some(ats_core::testing::TEST_IDENTITY_DIGEST_KEY.to_owned()),
        "PIPELINE_CURSOR_KEY" => Some(ats_core::testing::TEST_PIPELINE_CURSOR_KEY.to_owned()),
        "OFFER_LINK_KEY" => Some(ats_core::testing::TEST_OFFER_LINK_KEY.to_owned()),
        "TALENT_SEARCH_CURSOR_KEY" => {
            Some(ats_core::testing::TEST_TALENT_SEARCH_CURSOR_KEY.to_owned())
        }
        "DATABASE_URL" => Some("postgres://user:pw@127.0.0.1:9/db".to_owned()),
        _ => None,
    };
    let config = ApiConfig::from_lookup(base).expect("no storage backend is fine");
    assert_eq!(config.storage, None);
    let config = ApiConfig::from_lookup(|name| match name {
        "STORAGE_BACKEND" => Some("local".to_owned()),
        "STORAGE_LOCAL_ROOT" => Some("/var/lib/veytor/files".to_owned()),
        "STORAGE_SIGNING_KEY" => Some("planted-signing-key-0123456789abcdef".to_owned()),
        other => base(other),
    })
    .expect("config");
    let storage = config.storage.expect("storage settings");
    assert_eq!(storage.max_object_bytes, 25 * 1024 * 1024);
    assert!(!format!("{storage:?}").contains("planted"));
    assert_eq!(
        ApiConfig::from_lookup(|name| match name {
            "STORAGE_BACKEND" => Some("s3".to_owned()),
            other => base(other),
        })
        .unwrap_err(),
        ats_core::config::ConfigError::Missing {
            name: "S3_ENDPOINT"
        }
    );
}

/// S3: an unknown `STORAGE_BACKEND`, a missing required value, or an invalid one stops the API
/// at startup with a fixed-text error that names the variable, never its value.
#[test]
fn invalid_storage_settings_fail_at_startup() {
    let db = ("DATABASE_URL", "postgres://user:pw@127.0.0.1:9/db");
    let s3 = [
        db,
        ("STORAGE_BACKEND", "s3"),
        ("S3_ENDPOINT", "http://127.0.0.1:9"),
        ("S3_REGION", "us-east-1"),
        ("S3_BUCKET", "veytor-files"),
        ("AWS_ACCESS_KEY_ID", "planted-access-key"),
    ];
    for (envs, message) in [
        (
            vec![db, ("STORAGE_BACKEND", "planted-backend")],
            "STORAGE_BACKEND has an invalid value",
        ),
        (
            vec![db, ("STORAGE_BACKEND", "local")],
            "STORAGE_LOCAL_ROOT is not set",
        ),
        (
            vec![
                db,
                ("STORAGE_BACKEND", "local"),
                ("STORAGE_LOCAL_ROOT", "/srv/files"),
                ("STORAGE_SIGNING_KEY", "planted-short"),
            ],
            "STORAGE_SIGNING_KEY has an invalid value",
        ),
        (s3.to_vec(), "AWS_SECRET_ACCESS_KEY is not set"),
        (
            [
                &s3[..],
                &[
                    ("AWS_SECRET_ACCESS_KEY", "planted-secret"),
                    ("S3_BUCKET", "planted_Bucket"),
                ],
            ]
            .concat(),
            "S3_BUCKET has an invalid value",
        ),
        (
            [
                &s3[..],
                &[
                    ("AWS_SECRET_ACCESS_KEY", "planted-secret"),
                    ("STORAGE_MAX_OBJECT_BYTES", "planted"),
                ],
            ]
            .concat(),
            "STORAGE_MAX_OBJECT_BYTES has an invalid value",
        ),
    ] {
        let output = api_binary(&envs, &[]);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(&format!("ats-api: configuration error: {message}")),
            "{stderr}"
        );
        assert!(!stderr.contains("planted"), "{stderr}");
    }
}

#[tokio::test]
async fn the_migrate_command_applies_migrations_and_exits() {
    let test_db = TestDatabase::create().await;

    let output = api_binary(&[("DATABASE_URL", &test_db.url())], &["migrate"]);

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    assert_eq!(
        db::latest_applied_version(&pool).await.expect("latest"),
        Some(db::latest_embedded_version())
    );
    pool.close().await;
}

#[tokio::test]
async fn embedded_serve_refuses_a_key_mismatch_before_starting_jobs() {
    use ats_core::candidates::identity::{DigestKeys, KEY_VARIABLE, KeyError};

    let test_db = TestDatabase::create().await;
    let api = PreparedApi::prepare(&config_for(&test_db, true))
        .await
        .expect("prepare with the initial key");
    // Change the stored check after prepare to exercise the embedded worker startup itself.
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    sqlx::query("DELETE FROM identity_key_check")
        .execute(&pool)
        .await
        .expect("replace the stored check in the test database");
    DigestKeys::load_with(&pool, |name| {
        (name == KEY_VARIABLE).then(|| "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=".to_owned())
    })
    .await
    .expect("check the replacement key");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let result = api.serve(listener, async {}).await;
    let Err(StartupError::Workers(error)) = result else {
        panic!("expected embedded worker startup to fail, got {result:?}");
    };
    assert!(
        matches!(
            error,
            ats_workers::WorkerError::IdentityKey(KeyError::Mismatch)
        ),
        "{error:?}"
    );
    let queues: i64 = sqlx::query_scalar("SELECT count(*) FROM underway.task_queue")
        .fetch_one(&pool)
        .await
        .expect("count queues");
    assert_eq!(queues, 0);
    pool.close().await;
}

#[tokio::test]
async fn screening_key_must_match_the_database_before_serving() {
    use ats_core::messaging::hash_key::{HashKey, HashKeyError, KEY_VARIABLE};
    use base64::Engine as _;

    let test_db = TestDatabase::create().await;
    let mut config = config_for(&test_db, true);
    config.screening_hash_key = Some(ats_core::testing::screening_hash_key());
    let api = PreparedApi::prepare(&config)
        .await
        .expect("first screening key");
    drop(api);
    let api = PreparedApi::prepare(&config)
        .await
        .expect("same screening key");
    drop(api);
    config.screening_hash_key = HashKey::from_lookup(&|name| {
        (name == KEY_VARIABLE).then(|| base64::engine::general_purpose::STANDARD.encode([0x72; 32]))
    })
    .expect("valid second key");
    let result = PreparedApi::prepare(&config).await;
    assert!(matches!(
        result,
        Err(StartupError::ScreeningHashKey(HashKeyError::Mismatch))
    ));
}

#[test]
fn screening_key_configuration_rejects_malformed_values_without_echoing_them() {
    let config = |raw: Option<&str>| {
        ApiConfig::from_lookup(|name| match name {
            "IDENTITY_DIGEST_KEY" => Some(ats_core::testing::TEST_IDENTITY_DIGEST_KEY.to_owned()),
            "DATABASE_URL" => Some("postgres://localhost/veytor".to_owned()),
            "PIPELINE_CURSOR_KEY" => Some(ats_core::testing::TEST_PIPELINE_CURSOR_KEY.to_owned()),
            "OFFER_LINK_KEY" => Some(ats_core::testing::TEST_OFFER_LINK_KEY.to_owned()),
            "TALENT_SEARCH_CURSOR_KEY" => {
                Some(ats_core::testing::TEST_TALENT_SEARCH_CURSOR_KEY.to_owned())
            }
            "SCREENING_HASH_KEY" => raw.map(str::to_owned),
            _ => None,
        })
    };
    assert!(config(None).unwrap().screening_hash_key.is_none());
    for invalid in ["CANARY-invalid", "AQEBAQ=="] {
        let error = config(Some(invalid)).unwrap_err();
        assert!(error.to_string().contains("SCREENING_HASH_KEY"));
        assert!(!format!("{error:?}").contains(invalid));
    }
}

#[test]
fn live_board_requires_a_cursor_key_before_serving() {
    let output = Command::new(env!("CARGO_BIN_EXE_ats-api"))
        .env_clear()
        .env("DATABASE_URL", "postgres://localhost/unused")
        .env(
            "IDENTITY_DIGEST_KEY",
            ats_core::testing::TEST_IDENTITY_DIGEST_KEY,
        )
        .env(
            "TALENT_SEARCH_CURSOR_KEY",
            ats_core::testing::TEST_TALENT_SEARCH_CURSOR_KEY,
        )
        .arg("serve")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("PIPELINE_CURSOR_KEY"));
}

/// Offers spec §7.6: a missing or short `OFFER_LINK_KEY` stops the start, and is never echoed.
#[test]
fn a_missing_or_short_offer_link_key_stops_the_start() {
    let config = |raw: Option<&str>| {
        ApiConfig::from_lookup(|name| match name {
            "IDENTITY_DIGEST_KEY" => Some(ats_core::testing::TEST_IDENTITY_DIGEST_KEY.to_owned()),
            "DATABASE_URL" => Some("postgres://localhost/veytor".to_owned()),
            "PIPELINE_CURSOR_KEY" => Some(ats_core::testing::TEST_PIPELINE_CURSOR_KEY.to_owned()),
            "OFFER_LINK_KEY" => raw.map(str::to_owned),
            "TALENT_SEARCH_CURSOR_KEY" => {
                Some(ats_core::testing::TEST_TALENT_SEARCH_CURSOR_KEY.to_owned())
            }
            _ => None,
        })
    };
    assert!(config(Some(ats_core::testing::TEST_OFFER_LINK_KEY)).is_ok());
    for invalid in [None, Some("Q0FOQVJZLXRvby1zaG9ydA")] {
        let error = config(invalid).unwrap_err();
        assert!(error.to_string().contains("OFFER_LINK_KEY"), "{error}");
        if let Some(value) = invalid {
            assert!(!format!("{error:?}").contains(value));
        }
    }
}

/// The consent predicate reads the minimums from the table (ADR 0012 section 5): the API
/// installs its Country Pack's before it serves.
#[tokio::test]
async fn the_api_installs_the_consent_notice_minimums() {
    let test_db = TestDatabase::create().await;
    PreparedApi::prepare(&config_for(&test_db, true))
        .await
        .expect("prepare");
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM consent_notice_minimums")
        .fetch_one(&pool)
        .await
        .expect("read the minimums");
    let pack = ats_core::privacy::notice_minimums::country_pack_minimums().len();
    assert_eq!(usize::try_from(stored).unwrap(), pack);
}
