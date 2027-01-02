//! The command-line entry shared by both binaries (ADR 0003 §5).
//!
//! The Community binary `ats-api` and the Enterprise binary `veytor-ee` both call [`main`] with
//! their [`Extensions`]; the commands, configuration, and database are the same.
//!
//! - `serve` (also with no command): serves the API.
//! - `migrate`: applies the migrations and exits.
//! - `talent-index-executor`: builds and drops the talent pool's dedicated vector indexes, as the
//!   role of `TALENT_INDEX_DDL_DATABASE_URL` (ADR 0012 section 2), until it is stopped.
//! - `openapi`: prints the OpenAPI document and exits; it reads no configuration.
//! - `mcp-tools`: prints the MCP tool catalog (`openapi/mcp-tools.json`) the same way.
//! - `bootstrap --org-slug <slug> --org-name <name> --country <ISO> --owner-email <email>
//!   --owner-name <name> [--org-id <uuid>] [--if-absent]`: creates an organization, its first business unit, and
//!   its owner. The owner's password is read from standard input only.

use std::io::{Read, Write};
use std::process::ExitCode;
use std::sync::Arc;

use ats_core::ai::{Clock, SystemClock};
use ats_core::auth::bootstrap::{self, BootstrapError, BootstrapInput};
use ats_core::auth::password::Argon2Passwords;
use ats_core::config::{DatabaseSettings, env_lookup};
use ats_core::db;
use ats_core::extensions::Extensions;
use ats_core::ids::OrganizationId;
use ats_core::secret::Secret;
use ats_core::talent::hnsw::IndexExecutor;

use crate::app::{self, ApiConfig, IndexExecutorConfig};

const EXIT_STARTUP: u8 = 1;
const EXIT_CONFIG: u8 = 2;

const USAGE: &str = "[serve | migrate | talent-index-executor | revoke-outreach-key <key-id> | openapi | mcp-tools | bootstrap --org-slug <slug> \
--org-name <name> --country <ISO 3166-1 code> --owner-email <email> --owner-name <name> \
[--org-id <uuid>] [--if-absent]]; bootstrap reads the owner's password from standard input";

/// Runs the command named by the process arguments.
pub fn main(extensions: Extensions) -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = args.first().map(String::as_str);
    // Before logging, configuration, the runtime, or a pool: the document needs none of them.
    if command == Some("openapi") && args.len() == 1 {
        return print(&crate::openapi::to_json(), "the OpenAPI document");
    }
    if command == Some("mcp-tools") && args.len() == 1 {
        return print(&crate::openapi::mcp_tools_json(), "the MCP tool catalog");
    }
    // The extraction child (ADR 0016 A1): it isolates itself before anything starts a thread and
    // before the first byte of the document is read. It never returns.
    if command == Some(ats_workers::resume_jobs::EXTRACT_COMMAND) && args.len() == 2 {
        let Some(format) = ats_workers::extraction::Format::from_argument(&args[1]) else {
            return usage_error("unknown document format");
        };
        ats_workers::extraction::child_main(move |document| {
            ats_workers::extraction::answer(format, document)
        });
    }
    init_logging();

    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("{}: cannot start the async runtime: {err}", program());
            return ExitCode::from(EXIT_STARTUP);
        }
    };
    match command {
        None | Some("serve") if args.len() <= 1 => serve(&runtime, extensions),
        Some("migrate") if args.len() == 1 => migrate(&runtime),
        Some("talent-index-executor") if args.len() == 1 => index_executor(&runtime),
        Some("revoke-outreach-key") if args.len() == 2 => revoke_outreach_key(&runtime, &args[1]),
        Some("bootstrap") => match BootstrapArgs::parse(&args[1..]) {
            Ok(parsed) => run_bootstrap(&runtime, parsed),
            Err(message) => usage_error(&message),
        },
        _ => usage_error("unknown command or arguments"),
    }
}

/// The running binary's name (`ats-api` or `veytor-ee`), which prefixes every message.
fn program() -> String {
    std::env::args_os()
        .next()
        .as_deref()
        .map(std::path::Path::new)
        .and_then(std::path::Path::file_stem)
        .map_or_else(
            || "ats-api".to_owned(),
            |name| name.to_string_lossy().into_owned(),
        )
}

fn usage_error(message: &str) -> ExitCode {
    let program = program();
    eprintln!("{program}: {message}\nusage: {program} {USAGE}");
    ExitCode::from(EXIT_CONFIG)
}

fn print(document: &str, name: &str) -> ExitCode {
    let mut stdout = std::io::stdout().lock();
    match stdout
        .write_all(document.as_bytes())
        .and_then(|()| stdout.flush())
    {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{}: cannot write {name}: {err}", program());
            ExitCode::from(EXIT_STARTUP)
        }
    }
}

fn serve(runtime: &tokio::runtime::Runtime, extensions: Extensions) -> ExitCode {
    tracing::info!("starting {}", extensions.edition.product_name());
    extensions.log_startup_warnings();
    let config = match ApiConfig::from_env() {
        Ok(config) => config,
        Err(err) => return config_error(&err),
    };
    match runtime.block_on(app::run(config, extensions, shutdown_signal())) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => startup_error(&err),
    }
}

fn migrate(runtime: &tokio::runtime::Runtime) -> ExitCode {
    let config = match DatabaseSettings::from_env() {
        Ok(config) => config,
        Err(err) => return config_error(&err),
    };
    match runtime.block_on(app::migrate_only(&config)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => startup_error(&err),
    }
}

fn revoke_outreach_key(runtime: &tokio::runtime::Runtime, key: &str) -> ExitCode {
    let keys = match ats_core::outreach::keys::LinkKeys::from_lookup(&env_lookup) {
        Ok(Some(keys)) if keys.previous.iter().any(|k| k.id == key) => keys,
        Ok(_) => return usage_error("rotate first and name a retained previous key"),
        Err(error) => return config_error(&error),
    };
    let config = match DatabaseSettings::from_env() {
        Ok(config) => config,
        Err(error) => return config_error(&error),
    };
    let result = runtime.block_on(async {
        let pool = db::connect(&config).await?;
        if let Some(version) = db::first_unknown_applied_version(&pool).await? {
            return Err(db::DbError::NewerDatabase { version });
        }
        if let Some(version) = db::first_unapplied_version(&pool).await? {
            return Err(db::DbError::Migration {
                version,
                source: None,
            });
        }
        ats_core::repo::outreach::notice::revoke_all(&pool, &keys, key).await
    });
    if result.is_ok() {
        ExitCode::SUCCESS
    } else {
        eprintln!(
            "{}: outreach key revocation incomplete. Retry before removing the key.",
            program()
        );
        ExitCode::from(EXIT_STARTUP)
    }
}

fn index_executor(runtime: &tokio::runtime::Runtime) -> ExitCode {
    let config = match IndexExecutorConfig::from_lookup(env_lookup) {
        Ok(config) => config,
        Err(err) => return config_error(&err),
    };
    let executor = IndexExecutor::new(config.connect_options, Arc::new(SystemClock));
    runtime.block_on(async {
        if let Err(err) = executor.check_ownership().await {
            tracing::error!(error = %err, "startup failed");
            eprintln!("{}: startup failed: {err}", program());
            return ExitCode::from(EXIT_STARTUP);
        }
        executor.run(config.poll, shutdown_signal()).await;
        ExitCode::SUCCESS
    })
}

/// The options of `bootstrap`. Values are never printed: `Debug` shows only which options were
/// given (REL-08). The password is read from standard input and is never one of them.
#[derive(Default)]
struct BootstrapArgs {
    org_slug: Option<String>,
    org_name: Option<String>,
    country: Option<String>,
    owner_email: Option<String>,
    owner_name: Option<String>,
    org_id: Option<String>,
    if_absent: bool,
}

impl std::fmt::Debug for BootstrapArgs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let redacted = |value: &Option<String>| value.as_ref().map(|_| "[REDACTED]");
        f.debug_struct("BootstrapArgs")
            .field("org_slug", &redacted(&self.org_slug))
            .field("org_name", &redacted(&self.org_name))
            .field("country", &redacted(&self.country))
            .field("owner_email", &redacted(&self.owner_email))
            .field("owner_name", &redacted(&self.owner_name))
            .field("org_id", &redacted(&self.org_id))
            .field("if_absent", &self.if_absent)
            .finish()
    }
}

impl BootstrapArgs {
    /// Parses `--name value`, `--name=value`, and `--if-absent`. Errors name the option only.
    fn parse(args: &[String]) -> Result<Self, String> {
        let mut parsed = Self::default();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let (name, inline) = match arg.split_once('=') {
                Some((name, value)) => (name, Some(value.to_owned())),
                None => (arg.as_str(), None),
            };
            if name == "--if-absent" {
                if inline.is_some() || parsed.if_absent {
                    return Err("--if-absent takes no value and is given once".to_owned());
                }
                parsed.if_absent = true;
                continue;
            }
            let slot = match name {
                "--org-slug" => &mut parsed.org_slug,
                "--org-name" => &mut parsed.org_name,
                "--country" => &mut parsed.country,
                "--owner-email" => &mut parsed.owner_email,
                "--owner-name" => &mut parsed.owner_name,
                "--org-id" => &mut parsed.org_id,
                _ if name.starts_with("--") => {
                    return Err(format!(
                        "unknown option {name} (the password is read from standard input only)"
                    ));
                }
                _ => return Err("unexpected argument".to_owned()),
            };
            if slot.is_some() {
                return Err(format!("{name} is given more than once"));
            }
            let value = match inline {
                Some(value) => value,
                None => args
                    .next()
                    .cloned()
                    .ok_or_else(|| format!("{name} needs a value"))?,
            };
            *slot = Some(value);
        }
        for (value, name) in [
            (&parsed.org_slug, "--org-slug"),
            (&parsed.org_name, "--org-name"),
            (&parsed.country, "--country"),
            (&parsed.owner_email, "--owner-email"),
            (&parsed.owner_name, "--owner-name"),
        ] {
            if value.is_none() {
                return Err(format!("{name} is required"));
            }
        }
        Ok(parsed)
    }
}

/// Reads the whole of standard input as the password, without one trailing line break (`\n`
/// or `\r\n`), so `printf '%s\n' "$PASSWORD" | …` works. Nothing else is trimmed.
fn read_password() -> Result<Secret<String>, &'static str> {
    let mut bytes = Vec::new();
    std::io::stdin()
        .read_to_end(&mut bytes)
        .map_err(|_| "cannot read the password from standard input")?;
    let mut password =
        String::from_utf8(bytes).map_err(|_| "the password (standard input) must be UTF-8")?;
    if password.ends_with('\n') {
        password.pop();
        if password.ends_with('\r') {
            password.pop();
        }
    }
    Ok(Secret::new(password))
}

fn run_bootstrap(runtime: &tokio::runtime::Runtime, args: BootstrapArgs) -> ExitCode {
    let password = match read_password() {
        Ok(password) => password,
        Err(message) => {
            eprintln!("{}: {message}", program());
            return ExitCode::from(EXIT_CONFIG);
        }
    };
    let org_id = match args.org_id.as_deref().map(uuid::Uuid::try_parse) {
        None => None,
        Some(Ok(id)) => Some(OrganizationId::from_uuid(id)),
        Some(Err(_)) => {
            eprintln!(
                "{}: --org-id must be a UUID; nothing was written",
                program()
            );
            return ExitCode::from(EXIT_CONFIG);
        }
    };
    let input = BootstrapInput {
        org_slug: args.org_slug.unwrap_or_default(),
        org_name: args.org_name.unwrap_or_default(),
        country: args.country.unwrap_or_default(),
        owner_email: args.owner_email.unwrap_or_default(),
        owner_name: args.owner_name.unwrap_or_default(),
        password,
    };
    let config = match DatabaseSettings::from_env() {
        Ok(config) => config,
        Err(err) => return config_error(&err),
    };
    let outcome = runtime.block_on(async {
        let pool = db::connect(&config).await.map_err(BootstrapError::from)?;
        let result = async {
            // As `serve` does, before any write: an older build ignores a newer version's rules.
            if let Some(version) = db::first_unknown_applied_version(&pool).await? {
                return Err(db::DbError::NewerDatabase { version }.into());
            }
            if let Some(version) = db::first_unapplied_version(&pool).await? {
                return Err(db::DbError::Migration {
                    version,
                    source: None,
                }
                .into());
            }
            bootstrap::bootstrap_with_id(
                &pool,
                Arc::new(Argon2Passwords::new()),
                input,
                org_id,
                SystemClock.now(),
            )
            .await
        }
        .await;
        pool.close().await;
        result
    });
    match outcome {
        Ok(created) => {
            println!("organization_id={}", created.organization_id);
            println!("slug={}", created.slug);
            ExitCode::SUCCESS
        }
        Err(BootstrapError::SlugTaken) if args.if_absent => {
            eprintln!(
                "{}: --org-slug is already taken; nothing was written (--if-absent)",
                program()
            );
            ExitCode::SUCCESS
        }
        Err(
            err @ (BootstrapError::Invalid { .. }
            | BootstrapError::SlugTaken
            | BootstrapError::SlugTakenByAnotherId
            | BootstrapError::OrgIdTaken),
        ) => {
            eprintln!("{}: {err}; nothing was written", program());
            ExitCode::from(EXIT_CONFIG)
        }
        Err(BootstrapError::Database(db::DbError::Migration { .. })) => {
            eprintln!(
                "{}: the database is not migrated; run the migrate command first",
                program()
            );
            ExitCode::from(EXIT_STARTUP)
        }
        Err(err) => {
            tracing::error!(error = %err, "bootstrap failed");
            eprintln!("{}: {err}; nothing was written", program());
            ExitCode::from(EXIT_STARTUP)
        }
    }
}

fn config_error(err: &ats_core::config::ConfigError) -> ExitCode {
    tracing::error!(error = %err, "invalid configuration");
    eprintln!("{}: configuration error: {err}", program());
    ExitCode::from(EXIT_CONFIG)
}

fn startup_error(err: &app::StartupError) -> ExitCode {
    tracing::error!(error = %err, "startup failed");
    eprintln!("{}: startup failed: {err}", program());
    ExitCode::from(EXIT_STARTUP)
}

fn init_logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();
    crate::error::install_panic_hook();
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
    tracing::info!("shutting down");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn bootstrap_options_parse_in_both_forms() {
        let parsed = BootstrapArgs::parse(&args(&[
            "--org-slug",
            "acme",
            "--org-name=Acme Inc.",
            "--country",
            "BR",
            "--owner-email",
            "ana@example.com",
            "--owner-name",
            "Ana",
            "--if-absent",
        ]))
        .unwrap();
        assert_eq!(parsed.org_slug.as_deref(), Some("acme"));
        assert_eq!(parsed.org_name.as_deref(), Some("Acme Inc."));
        assert!(parsed.if_absent);
    }

    /// REL-08: `Debug` shows which options were given, never their values.
    #[test]
    fn debug_never_shows_option_values() {
        let parsed = BootstrapArgs::parse(&args(&[
            "--org-slug",
            "acme-slug",
            "--org-name=Acme Inc.",
            "--country",
            "BR",
            "--owner-email",
            "ana.souza@example.com",
            "--owner-name",
            "Ana Souza",
        ]))
        .unwrap();
        for rendered in [format!("{parsed:?}"), format!("{parsed:#?}")] {
            for value in [
                "acme-slug",
                "Acme Inc.",
                "\"BR\"",
                "ana.souza@example.com",
                "example.com",
                "Ana Souza",
            ] {
                assert!(!rendered.contains(value), "{value} in {rendered}");
            }
            assert!(rendered.contains("owner_email"), "{rendered}");
            assert!(rendered.contains("if_absent: false"), "{rendered}");
        }
        let empty = format!("{:?}", BootstrapArgs::default());
        assert!(empty.contains("owner_email: None"), "{empty}");
    }

    #[test]
    fn errors_name_the_option_and_never_echo_values() {
        let base = [
            "--org-slug",
            "acme",
            "--org-name",
            "Acme",
            "--country",
            "BR",
            "--owner-email",
            "ana@example.com",
            "--owner-name",
            "Ana",
        ];
        let mut with_password = args(&base);
        with_password.extend(args(&["--password", "hunter2-secret-value"]));
        let err = BootstrapArgs::parse(&with_password).unwrap_err();
        assert!(err.contains("--password"), "{err}");
        assert!(!err.contains("hunter2"), "{err}");
        let mut inline = args(&base);
        inline.push("--password=hunter2-secret-value".to_owned());
        let err = BootstrapArgs::parse(&inline).unwrap_err();
        assert!(!err.contains("hunter2"), "{err}");
        let err = BootstrapArgs::parse(&args(&base[..8])).unwrap_err();
        assert_eq!(err, "--owner-name is required");
    }
}
