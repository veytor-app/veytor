//! Configuration, router, and startup.

use ats_core::geo::{PostalGeocoder, TsvPostalGeocoder};
use ats_core::public_pages::shell::{ShellError, ShellFile};
use ats_core::talent::settings::SearchSettings;
use sqlx::postgres::PgConnectOptions;
use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Instant;

use ats_core::ai::{
    Clock, EnvCredentialResolver, FakeProvider, GatewaySettings, LlmGateway, PgUsageStore,
    ProviderHttp, ProviderKind, SystemClock, adapter_for,
};
use ats_core::auth::SessionSettings;
use ats_core::auth::password::{Argon2Passwords, PasswordHasher};
use ats_core::candidates::identity::{DigestKeys, KeyError};
use ats_core::config::{
    ConfigError, DatabaseSettings, env_lookup, lookup_var, parse_origin, parse_var, require_var,
};
use ats_core::db::{self, DbError};
use ats_core::email::{EmailSender, EmailSettings};
use ats_core::extensions::Extensions;
use ats_core::extensions::license::LicenseStatus;
use ats_core::fast_apply::delivery::ConfirmationMail;
use ats_core::fast_apply::upload::{Admission, AdmissionSettings, Limits};
use ats_core::ids::OrganizationId;
use ats_core::jobs::architect;
use ats_core::jobs::indexing::google::GoogleIndexingSettings;
use ats_core::jobs::indexing::{Indexing, IndexingProducer};
use ats_core::llm_credentials::{CredentialsFallback, PrivateEndpoints, StoredKeyCheckError};
use ats_core::messaging::ChannelKind;
use ats_core::messaging::hash_key::{HashKey, HashKeyError};
use ats_core::offers::links::OfferLinkKey;
use ats_core::pipeline::automations::StageEntryDispatch;
use ats_core::pipeline::events::{CursorKeys, LiveSettings};
use ats_core::privacy::erasure::Erasure;
use ats_core::privacy::jobs::DEFAULT_RETENTION_SWEEP_SCHEDULE;
use ats_core::queue::{
    CalendarSyncInput, CalendarSyncQueue, SchedulingMessageInput, SchedulingMessageQueue,
    SchedulingReminderInput, SchedulingReminderQueue,
};
use ats_core::scheduling::booking::change::Queues;
use ats_core::scheduling::booking::jobs::{CalendarSyncProducer, MessageProducer};
use ats_core::scheduling::booking::link::SchedulingLinkKey;
use ats_core::scheduling::booking::messaging::Messaging;
use ats_core::scheduling::calendar::adapters::{google, microsoft};
use ats_core::scheduling::calendar::{CalendarProvider, OAuthClient, ProviderSettings};
use ats_core::scheduling::connections::CalendarProviders;
use ats_core::secret::Secret;
use ats_core::secrets::SecretKeys;
use ats_core::spam::network::NetworkKey;
use ats_core::storage::{ConfiguredStore, StorageError, StorageSettings};
use ats_core::webhooks::WebhookQueue;
use ats_core::webhooks::settings::WebhookSettings;
use ats_workers::offers::OfferEmailProducer;
use ats_workers::resume_jobs::{ResumeQueues, ResumeSettings, SandboxExtractor};
use ats_workers::scheduling::InvitationProducer;
use ats_workers::screening::{ScreeningQueues, ScreeningSettings};
use ats_workers::stage_entry::{ProtectedStageEntryDispatch, StageEntryJob, StageEntrySettings};
use ats_workers::webhook_transport::HttpWebhookTransport;
use ats_workers::webhooks::{DispatchQueue, WebhookWorkerSettings};
use ats_workers::{WorkerError, WorkerSettings, Workers};
use axum::Router;
use axum::extract::{DefaultBodyLimit, MatchedPath, Request};
use axum::middleware::{self, Next};
use axum::response::Response;
use ipnet::IpNet;
use sqlx::PgConnection;
use sqlx::PgPool;
use tokio::net::TcpListener;
use tokio::sync::{OnceCell, Semaphore};
use tower_http::catch_panic::CatchPanicLayer;

use crate::background::BackgroundTasks;
use crate::error::{self, ApiError};
use crate::fair_admission::FairGate;
use crate::health::ReadinessConfig;
use crate::live::LiveHub;
use crate::request_id::{self, RequestId};
use crate::screening::ScreeningConfig;
use ats_core::messaging::adapters::whatsapp_cloud::WhatsappCloud;

/// The default of `VEYTOR_EMAIL_SEND_DEADLINE_SECS`.
pub const DEFAULT_EMAIL_SEND_DEADLINE: std::time::Duration = std::time::Duration::from_secs(30);

/// The independently provisioned producer capability for a protected installation.
#[derive(Debug, Clone)]
pub struct ProtectedQueueSettings {
    pub installation: uuid::Uuid,
    pub generation: uuid::Uuid,
    pub key: Secret<[u8; 32]>,
}

impl ProtectedQueueSettings {
    fn from_lookup(lookup: &impl Fn(&str) -> Option<String>) -> Result<Option<Self>, ConfigError> {
        const INSTALLATION: &str = "VEYTOR_QUEUE_INSTALLATION_ID";
        const GENERATION: &str = "VEYTOR_QUEUE_PRODUCER_GENERATION";
        const KEY: &str = "VEYTOR_QUEUE_PRODUCER_KEY";
        let (installation, generation, key) =
            match (lookup(INSTALLATION), lookup(GENERATION), lookup(KEY)) {
                (None, None, None) => return Ok(None),
                (Some(installation), Some(generation), Some(key)) => {
                    (installation, generation, key)
                }
                _ => return Err(ConfigError::Invalid { name: INSTALLATION }),
            };
        let key =
            ats_core::queue::parse_producer_key(&key).ok_or(ConfigError::Invalid { name: KEY })?;
        Ok(Some(Self {
            installation: installation
                .parse()
                .map_err(|_| ConfigError::Invalid { name: INSTALLATION })?,
            generation: generation
                .parse()
                .map_err(|_| ConfigError::Invalid { name: GENERATION })?,
            key: Secret::new(key),
        }))
    }
}

const DEFAULT_RECORDING_BYTES: u64 = 500 * 1024 * 1024;

/// API settings, parsed once at startup.
#[derive(Debug, Clone)]
pub struct ApiConfig {
    pub protected_queue: Option<ProtectedQueueSettings>,
    /// Maximum bytes in a single streamed interview recording.
    pub interview_recording_max_bytes: u64,
    pub database: DatabaseSettings,
    /// `VEYTOR_LISTEN_ADDR`, default `0.0.0.0:8080`.
    pub listen_addr: SocketAddr,
    /// `VEYTOR_MIGRATE_ON_START` (`true` or `false`), default `true`.
    pub migrate_on_start: bool,
    pub layers: LayerConfig,
    /// The LLM provider (`LLM_PROVIDER` and its variables). Parsed at startup so an unknown
    /// provider or an invalid value stops the process before it serves.
    pub llm: EnvCredentialResolver,
    /// The LLM gateway limits (`LLM_RATE_PER_MINUTE`, …).
    pub llm_limits: GatewaySettings,
    /// `LLM_CREDENTIALS_FALLBACK` (`env` or `none`), default `none`: whether an organization
    /// without stored LLM credentials uses the `LLM_PROVIDER` configuration (spec §7.9).
    pub llm_credentials_fallback: CredentialsFallback,
    /// `LLM_PRIVATE_ENDPOINTS` (`deny` or `allow`), default `deny`: whether an endpoint an
    /// organization stored may name a non-public address (ADR 0005 §5).
    pub llm_private_endpoints: PrivateEndpoints,
    /// `SECRETS_ENCRYPTION_KEYS`: the keys that encrypt stored third-party secrets such as BYOK
    /// provider keys (ADR 0003 §6). `None` when unset: the API still starts, and storing such a
    /// secret fails with `503 encryption-not-configured`.
    pub secrets: Option<Arc<SecretKeys>>,
    /// The calendar providers with a client (`GOOGLE_OAUTH_*`, `MICROSOFT_OAUTH_*`).
    pub calendars: Vec<Arc<ProviderSettings>>,
    /// `WEBHOOK_ALLOW_HTTP`, `WEBHOOK_ALLOWED_CIDRS`, `WEBHOOK_DENIED_CIDRS`.
    pub webhooks: WebhookSettings,
    /// `GOOGLE_INDEXING_ENABLED` and the service account it needs.
    pub google_indexing: GoogleIndexingSettings,
    /// Current outreach link key and up to three retained keys (ADR 0017 B7).
    pub outreach_domain: Option<String>,
    pub outreach_inbound: ats_core::outreach::inbound_email::GenericJson,
    pub outreach_keys: Option<ats_core::outreach::keys::LinkKeys>,
    /// Stable independent screening hash key (ADR 0018 A6). Without it, account-secret writes are disabled.
    pub screening_hash_key: Option<HashKey>,
    /// `SCREENING_PAGE_TOKEN_KEY` and the turn settings; `None` while the key is unset.
    pub screening: Option<ScreeningConfig>,
    /// The optional key shared by all instances for candidate assessment links.
    pub assessment_link_key: Option<ats_core::assessments::credential::AssessmentLinkKey>,
    /// The WhatsApp adapter, which also checks an account before it is stored.
    pub whatsapp: WhatsappCloud,
    /// Transactional email (`EMAIL_BACKEND`, `EMAIL_FROM`, `SMTP_*`, `RESEND_*`). `None` when
    /// `EMAIL_BACKEND` is unset. Parsed at startup so an unknown backend or a missing value
    /// stops the process before it serves.
    pub email: Option<EmailSettings>,
    /// `VEYTOR_EMAIL_SEND_DEADLINE_SECS`, default 30 s: the longest the whole send of one
    /// invitation email may take, retries included, before the request answers `502`
    /// (ADR 0007 §2 step 2).
    pub email_send_deadline: std::time::Duration,
    /// Object storage (`STORAGE_BACKEND`, `STORAGE_*`, `S3_*`, `AWS_*`). `None` when
    /// `STORAGE_BACKEND` is unset: no file can be stored or downloaded, and `/readyz` has no
    /// `storage` check. Parsed at startup so an unknown backend or a missing value stops the
    /// process before it serves.
    pub storage: Option<StorageSettings>,
    /// `WEB_APP_SHELL_PATH`: the `index.html` of the built web app, which the careers pages are
    /// inserted into (ADR 0025 §2).
    pub web_app_shell_path: Option<PathBuf>,
    /// The upload and erasure admission limits of this replica (ADR 0014 A5). Checked against
    /// the pool size at startup when storage is configured.
    pub admission: AdmissionSettings,
    /// `POSTAL_CODES_PATH`: a postal code file in the GeoNames format, loaded once at startup
    /// (ADR 0016 A8). `None` when unset: every distance is then unknown.
    pub postal_codes_path: Option<PathBuf>,
    /// `TALENT_REPAIR_BATCH`: the profiles one daily talent pool repair of an organization
    /// refreshes, and the ones it purges (ADR 0012 section 1). Default 2,000.
    pub talent_repair_batch: u32,
    /// `TALENT_SEARCH_CURSOR_KEY`, `TALENT_SEARCH_CURSOR_KEY_PREVIOUS`,
    /// `TALENT_SEARCH_STATEMENT_TIMEOUT_MS` and `TALENT_AI_AUDIT_ENTRIES_PER_MINUTE_PER_ORG`
    /// (ADR 0012 section 10). The cursor key is required.
    pub talent_search: SearchSettings,
    /// `INBOUND_EMAIL_AUTHSERV_ID` and `INBOUND_EMAIL_NEW_CANDIDATES_PER_HOUR`.
    pub inbound_email: InboundEmailSettings,
    /// `TALENT_DEDICATED_INDEX_MAX_PER_ORG`: the dedicated vector indexes one organization can
    /// have (ADR 0012 section 2). Default 5.
    pub talent_max_indexes_per_org: u32,
    /// `TALENT_INDEX_EXECUTOR` (`off`, the default, or `inprocess`) with
    /// `TALENT_INDEX_EXECUTOR_POLL_SECONDS` (default 30): `Some` when this process builds the
    /// indexes itself. It has no field for `TALENT_INDEX_DDL_DATABASE_URL`, which only
    /// `talent-index-executor` reads.
    pub talent_inprocess_index_poll_seconds: Option<u32>,
    /// Sign-in, sessions, and the CSRF check.
    pub auth: AuthConfig,
    /// `DATABASE_ALLOW_RLS_BYPASS` (`true` or `false`), default `false`. When `true`, the API
    /// starts even if its database role is a superuser or has `BYPASSRLS`, and logs a warning on
    /// every start (ADR 0003 §1).
    pub allow_rls_bypass: bool,
    /// `RETENTION_SWEEP_SCHEDULE`: when the daily retention sweep runs, as a five-field cron
    /// expression in UTC. Default `0 3 * * *` (consent and privacy spec §7.8).
    pub retention_sweep_schedule: String,
    /// `PRIVACY_NOTICE_TRUSTED_ORIGINS`: additional public origins trusted by the notice queue.
    pub privacy_notice_trusted_origins: Vec<String>,
    pub privacy_notice_recovery_origin: Option<String>,
    /// `IDENTITY_DIGEST_KEY`: 32 random bytes, base64 (ADR 0010 section 2). Required: the API
    /// refuses to start without a valid one, and refuses to run with one that is not the key the
    /// database was first started with.
    pub identity_digest_key: Secret<String>,
    /// `SPAM_NETWORK_KEY`: at least 32 random bytes, base64, shared by every API instance
    /// (ADR 0021 A5). Required: the API refuses to start without it, or with the value of
    /// `IDENTITY_DIGEST_KEY`.
    pub spam_network_key: NetworkKey,
    /// `PIPELINE_CURSOR_KEY`: 32 bytes, base64url, shared by every API instance (ADR 0009 §5).
    /// Required: the API refuses to start without it.
    pub pipeline_cursor_key: Secret<String>,
    /// `PIPELINE_CURSOR_PREVIOUS_KEY`: the key of the hour after a rotation. It opens cursors
    /// but never seals one.
    pub pipeline_cursor_previous_key: Option<Secret<String>>,
    /// The live board's intervals and limits (ADR 0009 §2, §4, §6).
    pub live: LiveSettings,
    /// `OFFER_LINK_KEY`: 32 bytes, base64url, shared by every API instance (offers spec §7.6).
    /// Required: the API refuses to start without it.
    pub offer_link_key: Secret<String>,
    /// `SCHEDULING_LINK_KEY`: 32 bytes, base64url, shared by every API instance (interview
    /// scheduling spec §7.5). Required: the API refuses to start without it.
    pub scheduling_link_key: Secret<String>,
}

/// Settings of inbound email (resume matching spec §7.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundEmailSettings {
    /// `INBOUND_EMAIL_AUTHSERV_ID`: the `authserv-id` the relay writes its report under. When
    /// unset, every message of a relay key is refused.
    pub authserv_id: Option<String>,
    /// `INBOUND_EMAIL_NEW_CANDIDATES_PER_HOUR`, default 100: candidates one business unit may
    /// get from inbound email in a rolling hour.
    pub new_candidates_per_hour: u32,
}

impl Default for InboundEmailSettings {
    fn default() -> Self {
        Self {
            authserv_id: None,
            new_candidates_per_hour: 100,
        }
    }
}

/// `TALENT_INDEX_EXECUTOR_POLL_SECONDS`, from 1 to 59, default 30.
fn index_poll_seconds(lookup: &impl Fn(&str) -> Option<String>) -> Result<u32, ConfigError> {
    const NAME: &str = "TALENT_INDEX_EXECUTOR_POLL_SECONDS";
    let seconds = parse_var(
        lookup,
        NAME,
        ats_workers::talent_jobs::DEFAULT_INDEX_POLL_SECONDS,
    )?;
    if !(1..=ats_workers::talent_jobs::MAX_INDEX_POLL_SECONDS).contains(&seconds) {
        return Err(ConfigError::Invalid { name: NAME });
    }
    Ok(seconds)
}

/// The settings of `talent-index-executor`, a process of its own.
#[derive(Debug)]
pub struct IndexExecutorConfig {
    /// `TALENT_INDEX_DDL_DATABASE_URL`: the login that owns `talent_profile_embeddings`.
    pub connect_options: Secret<PgConnectOptions>,
    /// `TALENT_INDEX_EXECUTOR_POLL_SECONDS`.
    pub poll: std::time::Duration,
}

impl IndexExecutorConfig {
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        const URL: &str = "TALENT_INDEX_DDL_DATABASE_URL";
        let url = require_var(&lookup, URL)?;
        let url = url.trim();
        if !(url.starts_with("postgres://") || url.starts_with("postgresql://")) {
            return Err(ConfigError::Invalid { name: URL });
        }
        Ok(Self {
            connect_options: Secret::new(
                url.parse()
                    .map_err(|_| ConfigError::Invalid { name: URL })?,
            ),
            poll: std::time::Duration::from_secs(index_poll_seconds(&lookup)?.into()),
        })
    }
}

/// Settings of authentication and its HTTP checks (spec §7.1, §7.3).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuthConfig {
    /// `PUBLIC_ORIGIN`: the origin the SPA and the API are served from, such as
    /// `https://ats.example.com`. Every `POST`, `PUT`, `PATCH`, and `DELETE` without a Bearer key
    /// must carry it in `Origin`. When unset, every such request is rejected.
    pub public_origin: Option<String>,
    /// `SESSION_IDLE_TIMEOUT` and `SESSION_ABSOLUTE_TIMEOUT`, in whole seconds.
    pub sessions: SessionSettings,
    /// `TRUSTED_PROXY_CIDRS`: comma-separated addresses or CIDR blocks of the reverse proxies in
    /// front of the API. `X-Forwarded-For` is read only when the socket peer is one of them.
    /// Empty by default.
    pub trusted_proxies: Vec<IpNet>,
}

impl AuthConfig {
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let public_origin = lookup_var(&lookup, "PUBLIC_ORIGIN")
            .map(|raw| parse_origin(&raw, "PUBLIC_ORIGIN"))
            .transpose()?;
        let seconds = |name: &'static str, default: std::time::Duration| {
            let secs: u64 = parse_var(&lookup, name, default.as_secs())?;
            if secs == 0 {
                return Err(ConfigError::Invalid { name });
            }
            Ok(std::time::Duration::from_secs(secs))
        };
        let sessions = SessionSettings {
            idle_timeout: seconds(
                "SESSION_IDLE_TIMEOUT",
                SessionSettings::DEFAULT_IDLE_TIMEOUT,
            )?,
            absolute_timeout: seconds(
                "SESSION_ABSOLUTE_TIMEOUT",
                SessionSettings::DEFAULT_ABSOLUTE_TIMEOUT,
            )?,
        };
        let trusted_proxies = match lookup_var(&lookup, "TRUSTED_PROXY_CIDRS") {
            None => Vec::new(),
            Some(raw) => parse_cidrs(&raw).ok_or(ConfigError::Invalid {
                name: "TRUSTED_PROXY_CIDRS",
            })?,
        };
        Ok(Self {
            public_origin,
            sessions,
            trusted_proxies,
        })
    }
}

/// Parses `192.0.2.0/24, 2001:db8::1, …`. A bare address is a single-host block.
fn parse_cidrs(raw: &str) -> Option<Vec<IpNet>> {
    raw.split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            entry
                .parse::<IpNet>()
                .ok()
                .or_else(|| entry.parse::<std::net::IpAddr>().ok().map(IpNet::from))
        })
        .collect()
}

impl ApiConfig {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(env_lookup)
    }

    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let database = DatabaseSettings::from_lookup(&lookup)?;
        let listen_addr = parse_var(
            &lookup,
            "VEYTOR_LISTEN_ADDR",
            SocketAddr::from(([0, 0, 0, 0], 8080)),
        )?;
        let migrate_on_start = match lookup_var(&lookup, "VEYTOR_MIGRATE_ON_START").as_deref() {
            None | Some("true") => true,
            Some("false") => false,
            Some(_) => {
                return Err(ConfigError::Invalid {
                    name: "VEYTOR_MIGRATE_ON_START",
                });
            }
        };
        let max_body_bytes = parse_var(
            &lookup,
            "VEYTOR_MAX_BODY_BYTES",
            LayerConfig::default().max_body_bytes,
        )?;
        let interview_recording_max_bytes = parse_var(
            &lookup,
            "INTERVIEW_RECORDING_MAX_BYTES",
            DEFAULT_RECORDING_BYTES,
        )?;
        if !(1..=i64::MAX as u64).contains(&interview_recording_max_bytes) {
            return Err(ConfigError::Invalid {
                name: "INTERVIEW_RECORDING_MAX_BYTES",
            });
        }
        Ok(Self {
            protected_queue: ProtectedQueueSettings::from_lookup(&lookup)?,
            interview_recording_max_bytes,
            database,
            listen_addr,
            migrate_on_start,
            layers: LayerConfig { max_body_bytes },
            llm: EnvCredentialResolver::from_lookup(&lookup)?,
            llm_limits: GatewaySettings::from_lookup(&lookup)?,
            llm_credentials_fallback: CredentialsFallback::from_lookup(&lookup)?,
            llm_private_endpoints: PrivateEndpoints::from_lookup(&lookup)?,
            secrets: SecretKeys::from_lookup(&lookup)?.map(Arc::new),
            calendars: [google::settings(&lookup)?, microsoft::settings(&lookup)?]
                .into_iter()
                .flatten()
                .map(Arc::new)
                .collect(),
            webhooks: WebhookSettings::from_lookup(&lookup)?,
            google_indexing: GoogleIndexingSettings::from_lookup(&lookup)?,
            outreach_domain: lookup_var(&lookup, "OUTREACH_REPLY_DOMAIN").or_else(|| {
                EmailSettings::from_lookup(&lookup)
                    .ok()
                    .flatten()
                    .map(|e| e.from.domain().to_owned())
            }),
            outreach_inbound: ats_core::outreach::inbound_email::GenericJson::from_lookup(&lookup)?,
            outreach_keys: ats_core::outreach::keys::LinkKeys::from_lookup(&lookup)?,
            screening_hash_key: HashKey::from_lookup(&lookup)?,
            screening: ScreeningConfig::from_lookup(&lookup)?,
            assessment_link_key: {
                use ats_core::assessments::credential::{AssessmentLinkKey, KEY_VARIABLE};
                lookup(KEY_VARIABLE)
                    .map(|value| AssessmentLinkKey::parse(&value))
                    .transpose()
                    .map_err(|_| ConfigError::Invalid { name: KEY_VARIABLE })?
            },
            whatsapp: crate::screening::whatsapp(&lookup)?,
            web_app_shell_path: lookup_var(&lookup, "WEB_APP_SHELL_PATH").map(PathBuf::from),
            postal_codes_path: lookup_var(&lookup, "POSTAL_CODES_PATH").map(PathBuf::from),
            talent_repair_batch: {
                let batch: u32 = parse_var(
                    &lookup,
                    "TALENT_REPAIR_BATCH",
                    ats_core::talent::jobs::DEFAULT_REPAIR_BATCH,
                )?;
                if batch == 0 {
                    return Err(ConfigError::Invalid {
                        name: "TALENT_REPAIR_BATCH",
                    });
                }
                batch
            },
            talent_search: SearchSettings::from_lookup(&lookup)?,
            inbound_email: InboundEmailSettings {
                authserv_id: lookup_var(&lookup, "INBOUND_EMAIL_AUTHSERV_ID"),
                new_candidates_per_hour: parse_var(
                    &lookup,
                    "INBOUND_EMAIL_NEW_CANDIDATES_PER_HOUR",
                    InboundEmailSettings::default().new_candidates_per_hour,
                )?,
            },
            talent_max_indexes_per_org: parse_var(
                &lookup,
                "TALENT_DEDICATED_INDEX_MAX_PER_ORG",
                ats_core::talent::hnsw::DEFAULT_MAX_PER_ORG,
            )?,
            talent_inprocess_index_poll_seconds: {
                let poll = index_poll_seconds(&lookup)?;
                match lookup_var(&lookup, "TALENT_INDEX_EXECUTOR").as_deref() {
                    None | Some("off") => None,
                    Some("inprocess") => Some(poll),
                    Some(_) => {
                        return Err(ConfigError::Invalid {
                            name: "TALENT_INDEX_EXECUTOR",
                        });
                    }
                }
            },
            email: EmailSettings::from_lookup(&lookup)?,
            email_send_deadline: {
                let secs: u64 = parse_var(
                    &lookup,
                    "VEYTOR_EMAIL_SEND_DEADLINE_SECS",
                    DEFAULT_EMAIL_SEND_DEADLINE.as_secs(),
                )?;
                if secs == 0 {
                    return Err(ConfigError::Invalid {
                        name: "VEYTOR_EMAIL_SEND_DEADLINE_SECS",
                    });
                }
                std::time::Duration::from_secs(secs)
            },
            storage: StorageSettings::from_lookup(&lookup)?,
            admission: admission_from_lookup(&lookup)?,
            auth: AuthConfig::from_lookup(&lookup)?,
            allow_rls_bypass: match lookup_var(&lookup, "DATABASE_ALLOW_RLS_BYPASS").as_deref() {
                None | Some("false") => false,
                Some("true") => true,
                Some(_) => {
                    return Err(ConfigError::Invalid {
                        name: "DATABASE_ALLOW_RLS_BYPASS",
                    });
                }
            },
            retention_sweep_schedule: {
                let schedule = lookup_var(&lookup, "RETENTION_SWEEP_SCHEDULE")
                    .unwrap_or_else(|| DEFAULT_RETENTION_SWEEP_SCHEDULE.to_owned());
                ats_workers::retention_sweep_schedule(&schedule).map_err(|_| {
                    ConfigError::Invalid {
                        name: "RETENTION_SWEEP_SCHEDULE",
                    }
                })?;
                schedule
            },
            privacy_notice_trusted_origins: lookup_var(&lookup, "PRIVACY_NOTICE_TRUSTED_ORIGINS")
                .map_or(Ok(Vec::new()), |origins| {
                origins
                    .split(',')
                    .map(|origin| parse_origin(origin, "PRIVACY_NOTICE_TRUSTED_ORIGINS"))
                    .collect()
            })?,
            privacy_notice_recovery_origin: lookup_var(&lookup, "PRIVACY_NOTICE_RECOVERY_ORIGIN")
                .and_then(|origin| parse_origin(&origin, "PRIVACY_NOTICE_RECOVERY_ORIGIN").ok()),
            identity_digest_key: DigestKeys::configured_key(&lookup)?,
            spam_network_key: NetworkKey::configured(
                &lookup,
                &DigestKeys::configured_key(&lookup)?,
            )?,
            pipeline_cursor_key: {
                let raw = ats_core::config::require_var(
                    &lookup,
                    ats_core::pipeline::events::CURSOR_KEY_VARIABLE,
                )?;
                let previous = lookup_var(
                    &lookup,
                    ats_core::pipeline::events::PREVIOUS_CURSOR_KEY_VARIABLE,
                );
                CursorKeys::parse(&raw, previous.as_deref())?;
                Secret::new(raw)
            },
            pipeline_cursor_previous_key: lookup_var(
                &lookup,
                ats_core::pipeline::events::PREVIOUS_CURSOR_KEY_VARIABLE,
            )
            .map(Secret::new),
            live: LiveSettings::from_lookup(&lookup)?,
            offer_link_key: {
                let name = ats_core::offers::links::KEY_VARIABLE;
                let raw = ats_core::config::require_var(&lookup, name)?;
                OfferLinkKey::parse(&raw).map_err(|_| ConfigError::Invalid { name })?;
                Secret::new(raw)
            },
            scheduling_link_key: {
                let name = ats_core::scheduling::booking::link::KEY_VARIABLE;
                let raw = ats_core::config::require_var(&lookup, name)?;
                SchedulingLinkKey::parse(&raw).map_err(|_| ConfigError::Invalid { name })?;
                Secret::new(raw)
            },
        })
    }
}

/// Admission limits that fit the default pool of 10 connections and leave 3 outside both.
pub const DEFAULT_ADMISSION: AdmissionSettings = AdmissionSettings {
    upload: Limits {
        total: 3,
        per_organization: 1,
    },
    erasure: Limits {
        total: 3,
        per_organization: 1,
    },
    reserve: 1,
};

fn admission_from_lookup(
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<AdmissionSettings, ConfigError> {
    let value = |name: &'static str, default: usize| parse_var(&lookup, name, default);
    Ok(AdmissionSettings {
        upload: Limits {
            total: value("VEYTOR_UPLOAD_LIMIT", DEFAULT_ADMISSION.upload.total)?,
            per_organization: value(
                "VEYTOR_UPLOAD_LIMIT_PER_ORGANIZATION",
                DEFAULT_ADMISSION.upload.per_organization,
            )?,
        },
        erasure: Limits {
            total: value("VEYTOR_ERASURE_LIMIT", DEFAULT_ADMISSION.erasure.total)?,
            per_organization: value(
                "VEYTOR_ERASURE_LIMIT_PER_ORGANIZATION",
                DEFAULT_ADMISSION.erasure.per_organization,
            )?,
        },
        reserve: value("VEYTOR_DB_RESERVED_CONNECTIONS", DEFAULT_ADMISSION.reserve)?,
    })
}

/// Settings of the cross-cutting HTTP layers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayerConfig {
    /// `VEYTOR_MAX_BODY_BYTES`, default 1 MiB.
    pub max_body_bytes: usize,
}

impl Default for LayerConfig {
    fn default() -> Self {
        Self {
            max_body_bytes: 1024 * 1024,
        }
    }
}

/// The longest the work of a portal link request waits for its capacity.
const DEFAULT_LINK_WORK_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// The longest a portal request waits for a permit of the public portal gate.
const DEFAULT_PORTAL_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// The most portal requests that wait for the public portal gate at once, in one API process.
const PORTAL_WAITING_PLACES: usize = 64;

/// The dashboards and drill-downs that run at once, in one API process (ADR 0021 A1): readers
/// must not take every CPU of the database from the board.
const ANALYTICS_PERMITS: usize = 2;

/// The most analytics requests that wait for a permit at once, in one API process.
const ANALYTICS_WAITING_PLACES: usize = 64;

/// The most of those places that the requests of one organization take.
const ANALYTICS_PLACES_PER_ORGANIZATION: usize = 32;

/// The longest an analytics request waits for a permit.
pub(crate) const ANALYTICS_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// The permits of the public portal gate and of the link work, for a pool of `max_connections`.
/// Together they are at most half of a pool of 4 or more; a smaller pool gets one of each.
fn portal_capacity(max_connections: u32) -> (usize, usize) {
    let half = (max_connections as usize / 2).max(1);
    let link_work = (half / 3).max(1);
    ((half - link_work).max(1), link_work)
}

/// Stands where the interview jobs' producers are not set: queuing fails, so the write that
/// needs the job rolls back instead of losing it.
struct NoSchedulingJobs;

fn no_jobs() -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send>> {
    Box::pin(async {
        Err(DbError::Query(
            "no producer of the interview jobs is set".into(),
        ))
    })
}

impl CalendarSyncQueue for NoSchedulingJobs {
    fn enqueue<'a>(
        &'a self,
        _connection: &'a mut PgConnection,
        _input: &'a CalendarSyncInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        no_jobs()
    }
}

impl SchedulingMessageQueue for NoSchedulingJobs {
    fn enqueue<'a>(
        &'a self,
        _connection: &'a mut PgConnection,
        _input: &'a SchedulingMessageInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        no_jobs()
    }
}

impl SchedulingReminderQueue for NoSchedulingJobs {
    fn enqueue_after<'a>(
        &'a self,
        _connection: &'a mut PgConnection,
        _input: &'a SchedulingReminderInput,
        _delay: std::time::Duration,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        no_jobs()
    }
}

/// Shared handler state.
#[derive(Clone)]
pub struct AppState {
    pub(crate) playback: Arc<crate::routes::interviews::media::Limits>,
    pub interview_recording_max_bytes: u64,
    pub pool: PgPool,
    pub(crate) portal_admission: Arc<Semaphore>,
    /// The places of the requests that wait for `portal_admission`.
    pub(crate) portal_waiting: Arc<Semaphore>,
    /// How long such a request waits before it is refused.
    pub(crate) portal_wait: std::time::Duration,
    /// The work a portal link request leaves for after its response. Separate from
    /// `portal_admission`, so what that work does for one account never changes the answer to
    /// another request.
    pub(crate) link_work_admission: Arc<Semaphore>,
    /// How long that work waits for `link_work_admission` before it gives up.
    pub(crate) link_work_wait: std::time::Duration,
    pub(crate) compliance_export_admission: Arc<Semaphore>,
    pub(crate) screening_downloads: crate::routes::screening_sessions::Downloads,
    /// The dashboards and drill-downs that run at once, shared fairly between organizations.
    pub(crate) analytics_gate: Arc<FairGate<OrganizationId>>,
    /// Public resume uploads (ADR 0014 A5).
    pub(crate) upload_admission: Arc<Admission>,
    /// The import files read at once (ADR 0024 A4).
    pub(crate) import_parsing: Arc<tokio::sync::Semaphore>,
    /// The import uploads whose bytes are in memory (ADR 0024 A4).
    pub(crate) import_uploads: Arc<Admission>,
    pub(crate) inbound_email: Arc<InboundEmailSettings>,
    /// Staff erasures of submissions (ADR 0014 A5).
    pub(crate) erasure_admission: Arc<Admission>,
    pub readiness: ReadinessConfig,
    /// The object store, when storage is configured.
    pub storage: Option<ConfiguredStore>,
    /// The web app's shell; `None` serves the careers pages without scripts.
    pub careers_shell: Option<Arc<ShellFile>>,
    /// The build's edition-specific parts.
    pub extensions: Extensions,
    /// Every session expiry and throttling window reads time from here.
    pub clock: Arc<dyn Clock>,
    pub passwords: Arc<dyn PasswordHasher>,
    pub auth: AuthConfig,
    /// Sends invitation and password reset emails. `None` when `EMAIL_BACKEND` is unset: then
    /// no invitation can be sent (`503`), and a password reset request still answers `202` but
    /// sends nothing.
    pub email: Option<Arc<dyn EmailSender>>,
    /// Work requests start without waiting for it (password reset emails). Shutdown waits for
    /// it.
    pub background: BackgroundTasks,
    privacy_notice_trusted_origins: Vec<String>,
    privacy_notice_recovery_origin: Option<String>,
    /// The calendar providers this deployment has a client for.
    pub calendars: CalendarProviders,
    pub(crate) deliver_notice: Option<ats_core::privacy::jobs::DeliverNoticeJob>,
    stage_entry: Arc<OnceCell<Arc<dyn StageEntryDispatch>>>,
    webhook_queue: Arc<OnceCell<Arc<dyn WebhookQueue>>>,
    /// What webhook endpoints this deployment accepts.
    pub webhooks: Arc<WebhookSettings>,
    indexing: Arc<OnceCell<Indexing>>,
    /// Whether and as whom the workers call Google's Indexing API.
    pub google_indexing: GoogleIndexingSettings,
    /// Encrypts stored third-party secrets (`SECRETS_ENCRYPTION_KEYS`). `None` when unset: then
    /// no BYOK key can be stored (`503 encryption-not-configured`).
    pub secrets: Option<Arc<SecretKeys>>,
    /// The outreach link keys validated at startup, if configured.
    pub outreach_domain: Option<String>,
    pub outreach_inbound: ats_core::outreach::inbound_email::GenericJson,
    pub outreach_keys: Option<ats_core::outreach::keys::LinkKeys>,
    /// Stable independent screening hash key (ADR 0018 A6). Without it, account-secret writes are disabled.
    pub screening_hash_key: Option<HashKey>,
    /// What screening sends with; `None` while screening messaging is not configured.
    pub screening: Option<ScreeningConfig>,
    screening_queues: Arc<OnceCell<ScreeningQueues>>,
    offer_emails: Arc<OnceCell<OfferEmailProducer>>,
    assessment_jobs: Arc<OnceCell<Arc<dyn ats_core::queue::AssessmentQueue>>>,
    invitation_emails: Arc<OnceCell<InvitationProducer>>,
    /// Queues `scheduling.calendar_sync`, the provider write of an interview.
    pub calendar_sync_queue: Arc<dyn CalendarSyncQueue>,
    /// Queues the messages about an interview to the candidate.
    pub scheduling_messages: Arc<dyn SchedulingMessageQueue>,
    /// Queues `scheduling.reminder`, which a booking writes for later.
    pub scheduling_reminders: Arc<dyn SchedulingReminderQueue>,
    /// `SCHEDULING_LINK_KEY`, which derives every booking link.
    pub scheduling_link_key: SchedulingLinkKey,
    /// `OFFER_LINK_KEY`, which derives every offer link (offers spec §7.6).
    pub offer_link_key: OfferLinkKey,
    pub assessment_link_key: Option<ats_core::assessments::credential::AssessmentLinkKey>,
    /// Where postal codes are (resume matching spec §6.5). Empty without `POSTAL_CODES_PATH`.
    pub geocoder: Arc<dyn PostalGeocoder>,
    resume_queues: Arc<OnceCell<ResumeQueues>>,
    /// Erases candidates (consent and privacy spec §7.6) and enqueues the deletion of their
    /// stored objects on the job queue of `pool`.
    pub erasure: Erasure,
    /// `VEYTOR_DB_LOCK_TIMEOUT_MS`: how long a guarded write waits for each lock before it
    /// answers a retryable `503` (ADR 0007 §1).
    pub lock_timeout: std::time::Duration,
    /// `ANALYTICS_STATEMENT_TIMEOUT_MS`: the ceiling on each analytics statement.
    pub analytics_statement_timeout: std::time::Duration,
    /// The statement ceiling of a ranking read (resume matching spec §6.8). Not configurable.
    pub ranking_statement_timeout: std::time::Duration,
    /// The identity digest keys (ADR 0010 section 2), loaded and checked against the database
    /// at startup. Every digest the API computes (a tax ID, a portal credential's binding) comes
    /// from here.
    pub digest_keys: DigestKeys,
    /// The key of a public submission's network bucket. Set by every served state.
    pub spam_network_key: Option<NetworkKey>,
    /// `VEYTOR_EMAIL_SEND_DEADLINE_SECS`: the end-to-end deadline of one invitation email's send
    /// (ADR 0007 §2 step 2).
    pub email_send_deadline: std::time::Duration,
    /// The LLM gateway (ADR 0005 §5): built once at startup from the configuration, the pool,
    /// and this state's clock, with one adapter per real provider kind and the fake provider
    /// only when `LLM_PROVIDER=fake`. `None` in a state that never builds it (most tests):
    /// a route that needs it then answers as unconfigured.
    pub llm_gateway: Option<LlmGateway>,
    /// The provider checks of a messaging channel account (ADR 0018 A1), one per kind. A kind
    /// without one stores its accounts without a provider check until its adapter registers
    /// its validator (S2 for WhatsApp, S4 for SMS).
    pub account_validators: ats_core::messaging::accounts::AccountValidators,
    /// The live pipeline hub of this instance (spec §7.10, ADR 0009).
    pub live: Arc<LiveHub>,
    /// The talent search. A state built from no configuration has a cursor key of its own.
    pub talent_search: SearchSettings,
    /// What embeds the text of a search; `None` searches without the semantic branch.
    pub talent_ai: Option<ats_core::talent::jobs::TalentAi>,
}

impl std::fmt::Debug for AppState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppState")
            .field("readiness", &self.readiness)
            .field("storage", &self.storage.is_some())
            .field("extensions", &self.extensions)
            .field("auth", &self.auth)
            .field("email", &self.email.is_some())
            .field("secrets", &self.secrets)
            .field("llm_gateway", &self.llm_gateway.is_some())
            .field("live_streams", &self.live.open_streams())
            .field("lock_timeout", &self.lock_timeout)
            .field("email_send_deadline", &self.email_send_deadline)
            .finish_non_exhaustive()
    }
}

impl AppState {
    /// Community state with the system clock, Argon2id passwords, and the default
    /// [`AuthConfig`] (no `PUBLIC_ORIGIN`), without object storage.
    pub fn new(pool: PgPool, digest_keys: DigestKeys) -> Self {
        let live = LiveHub::for_tests(
            LiveSettings::default(),
            Arc::new(CursorKeys::for_tests(0x42)),
            Arc::new(SystemClock),
            pool.clone(),
        );
        let (portal, link_work) = portal_capacity(pool.options().get_max_connections());
        Self {
            playback: Arc::default(),
            interview_recording_max_bytes: DEFAULT_RECORDING_BYTES,
            erasure: Erasure::new(pool.clone(), digest_keys.clone()),
            digest_keys,
            spam_network_key: None,
            portal_admission: Arc::new(Semaphore::new(portal)),
            portal_waiting: Arc::new(Semaphore::new(PORTAL_WAITING_PLACES)),
            portal_wait: DEFAULT_PORTAL_WAIT,
            link_work_admission: Arc::new(Semaphore::new(link_work)),
            link_work_wait: DEFAULT_LINK_WORK_WAIT,
            // Keep export transactions and temporary downloads bounded per API process.
            analytics_gate: Arc::new(FairGate::new(
                ANALYTICS_PERMITS,
                ANALYTICS_WAITING_PLACES,
                ANALYTICS_PLACES_PER_ORGANIZATION,
            )),
            screening_downloads: Default::default(),
            compliance_export_admission: Arc::new(Semaphore::new(
                (pool.options().get_max_connections() as usize / 2).clamp(1, 2),
            )),
            upload_admission: Arc::new(Admission::new(DEFAULT_ADMISSION.upload)),
            import_parsing: Arc::new(tokio::sync::Semaphore::new(
                crate::routes::imports::PARSE_PERMITS,
            )),
            import_uploads: Arc::new(Admission::new(crate::routes::imports::UPLOAD_PLACES)),
            inbound_email: Arc::default(),
            erasure_admission: Arc::new(Admission::new(DEFAULT_ADMISSION.erasure)),
            pool,
            readiness: ReadinessConfig::default(),
            storage: None,
            careers_shell: None,
            extensions: Extensions::community(),
            clock: Arc::new(SystemClock),
            passwords: Arc::new(Argon2Passwords::new()),
            auth: AuthConfig::default(),
            email: None,
            background: BackgroundTasks::new(),
            privacy_notice_trusted_origins: Vec::new(),
            privacy_notice_recovery_origin: None,
            calendars: CalendarProviders::default(),
            deliver_notice: None,
            stage_entry: Arc::new(OnceCell::new()),
            webhook_queue: Arc::new(OnceCell::new()),
            webhooks: Arc::new(WebhookSettings::default()),
            indexing: Arc::default(),
            google_indexing: GoogleIndexingSettings::default(),
            secrets: None,
            outreach_domain: None,
            outreach_inbound: Default::default(),
            outreach_keys: None,
            screening_hash_key: None,
            talent_search: SearchSettings::ephemeral(),
            talent_ai: None,
            screening: None,
            screening_queues: Arc::new(OnceCell::new()),
            offer_emails: Arc::new(OnceCell::new()),
            assessment_jobs: Arc::new(OnceCell::new()),
            // As the cursor key above: the configuration replaces it.
            offer_link_key: OfferLinkKey::new([0x42; 32]),
            assessment_link_key: None,
            invitation_emails: Arc::default(),
            calendar_sync_queue: Arc::new(NoSchedulingJobs),
            scheduling_messages: Arc::new(NoSchedulingJobs),
            scheduling_reminders: Arc::new(NoSchedulingJobs),
            scheduling_link_key: SchedulingLinkKey::new([0x43; 32]),
            geocoder: Arc::new(TsvPostalGeocoder::default()),
            resume_queues: Arc::new(OnceCell::new()),
            lock_timeout: DatabaseSettings::DEFAULT_LOCK_TIMEOUT,
            analytics_statement_timeout: DatabaseSettings::DEFAULT_ANALYTICS_STATEMENT_TIMEOUT,
            ranking_statement_timeout: crate::routes::match_settings::RANKING_STATEMENT_TIMEOUT,
            email_send_deadline: DEFAULT_EMAIL_SEND_DEADLINE,
            llm_gateway: None,
            account_validators: ats_core::messaging::accounts::AccountValidators::default(),
            live,
        }
    }

    pub fn with_account_validators(
        mut self,
        validators: ats_core::messaging::accounts::AccountValidators,
    ) -> Self {
        self.account_validators = validators;
        self
    }

    /// Uses the configured live board hub instead of the test default.
    pub fn with_live(mut self, live: Arc<LiveHub>) -> Self {
        self.live = live;
        self
    }

    fn stage_entry_settings(&self) -> StageEntrySettings {
        StageEntrySettings {
            assessments: None,
            keys: self.digest_keys.clone(),
            sender: self.email.clone(),
            clock: self.clock.clone(),
            public_origin: self.auth.public_origin.clone(),
            lock_timeout: self.lock_timeout,
            send_deadline: self.email_send_deadline,
        }
    }

    /// Production initializes the queue from its running worker. A directly composed router
    /// registers its producer on first use, without starting background workers.
    pub(crate) async fn stage_entry_queue(&self) -> Result<&dyn StageEntryDispatch, ApiError> {
        Ok(self.stage_entry_cell().await?.as_ref())
    }

    /// [`Self::stage_entry_queue`], for a task that outlives the request.
    pub(crate) async fn stage_entry_cell(&self) -> Result<&Arc<dyn StageEntryDispatch>, ApiError> {
        let queue = self
            .stage_entry
            .get_or_try_init(|| async {
                StageEntryJob::build(self.pool.clone(), self.stage_entry_settings())
                    .await
                    .map(|job| Arc::new(job) as Arc<dyn StageEntryDispatch>)
                    .map_err(ApiError::internal)
            })
            .await?;
        Ok(queue)
    }

    /// The screening producers. Production takes them from its running workers; a directly
    /// composed router builds them on first use.
    pub(crate) async fn screening_queues(&self) -> Result<&ScreeningQueues, ApiError> {
        let debounce = self
            .screening
            .as_ref()
            .map_or(std::time::Duration::ZERO, |config| config.turn_debounce);
        self.screening_queues
            .get_or_try_init(|| async {
                ScreeningQueues::build(self.pool.clone(), debounce)
                    .await
                    .map_err(ApiError::internal)
            })
            .await
    }

    /// The channel kinds this process can send on. Email also needs an email sender.
    pub(crate) fn screening_served(&self) -> Vec<ChannelKind> {
        self.screening.as_ref().map_or_else(Vec::new, |config| {
            config
                .channels
                .iter()
                .map(|channel| channel.kind())
                .filter(|kind| *kind != ChannelKind::Email || self.email.is_some())
                .collect()
        })
    }

    /// What the interview messages by WhatsApp and SMS go through: screening's adapters and keys.
    pub(crate) fn scheduling_messaging(&self) -> Option<Messaging> {
        Some(Messaging {
            channels: self.screening.as_ref()?.channels.clone(),
            hash_key: self.screening_hash_key.clone()?,
            secret_keys: self.secrets.clone()?,
        })
    }

    fn screening_settings(&self) -> Option<ScreeningSettings> {
        let config = self.screening.as_ref()?;
        Some(ScreeningSettings {
            upload: config.upload,
            storage: self.storage.as_ref().map(ConfiguredStore::store),
            gateway: self.llm_gateway.clone(),
            hash_key: self.screening_hash_key.clone()?,
            page_key: config.page_key.clone(),
            channels: config.channels.clone(),
            secret_keys: self.secrets.clone(),
            public_origin: self.auth.public_origin.clone()?,
            reply_days: config.reply_days,
            turn_debounce: config.turn_debounce,
            lock_timeout: self.lock_timeout,
        })
    }

    /// The producer of the resume jobs.
    pub(crate) async fn resume_queue(&self) -> Result<&ResumeQueues, ApiError> {
        self.resume_queues
            .get_or_try_init(|| ResumeQueues::build(self.pool.clone()))
            .await
            .map_err(|error| ApiError::Internal(Box::new(error)))
    }

    /// Production takes the queue from its running worker; a directly composed router registers
    /// its producer on first use.
    pub(crate) async fn webhook_queue(&self) -> Result<&dyn WebhookQueue, ApiError> {
        let queue = self
            .webhook_queue
            .get_or_try_init(|| async {
                DispatchQueue::build(self.pool.clone())
                    .await
                    .map(|queue| Arc::new(queue) as Arc<dyn WebhookQueue>)
                    .map_err(ApiError::internal)
            })
            .await?;
        Ok(queue.as_ref())
    }

    /// What a change of a job's public state tells Google with. Its first use takes a connection
    /// of the pool, so a route takes it before its transaction. It enqueues nothing without a
    /// `PUBLIC_ORIGIN`. It does not depend on `GOOGLE_INDEXING_ENABLED`: the worker reads that.
    pub(crate) async fn indexing(&self) -> Result<&Indexing, ApiError> {
        self.indexing
            .get_or_try_init(|| async { self.build_indexing().await.map_err(ApiError::internal) })
            .await
    }

    async fn build_indexing(&self) -> Result<Indexing, DbError> {
        let Some(origin) = self.auth.public_origin.clone() else {
            return Ok(Indexing::default());
        };
        let queue = IndexingProducer::build(self.pool.clone()).await?;
        Ok(Indexing::new(origin, Arc::new(queue)))
    }

    /// Uses the configured webhook rules instead of the defaults.
    pub fn with_webhooks(mut self, webhooks: WebhookSettings) -> Self {
        self.webhooks = Arc::new(webhooks);
        self
    }

    /// What sends the privacy notice emails (consent and privacy spec §7.12): `None` without an
    /// email sender or a `PUBLIC_ORIGIN`.
    pub fn notice_dispatcher(&self) -> Option<ats_core::privacy::notice::Dispatcher> {
        Some(ats_core::privacy::notice::Dispatcher {
            pool: self.pool.clone(),
            keys: self.digest_keys.clone(),
            sender: self.email.clone()?,
            clock: self.clock.clone(),
            public_origin: self.auth.public_origin.clone()?,
            trusted_origins: self.privacy_notice_trusted_origins.clone(),
            recovery_origin: self.privacy_notice_recovery_origin.clone(),
        })
    }

    /// What sends the confirmation emails of applications: `None` without an email provider or
    /// a `PUBLIC_ORIGIN`.
    fn offer_mail_settings(&self) -> Option<ats_core::offers::delivery::Settings> {
        Some(ats_core::offers::delivery::Settings {
            sender: self.email.clone()?,
            public_origin: self.auth.public_origin.clone()?,
            link_key: self.offer_link_key.clone(),
            digest_keys: self.digest_keys.clone(),
            lock_timeout: self.lock_timeout,
            monotonic: Arc::new(std::time::Instant::now),
            clock: self.clock.clone(),
        })
    }

    fn invitation_mail_settings(
        &self,
    ) -> Option<ats_core::scheduling::booking::delivery::Settings> {
        Some(ats_core::scheduling::booking::delivery::Settings {
            sender: self.email.clone()?,
            public_origin: self.auth.public_origin.clone()?,
            link_key: self.scheduling_link_key.clone(),
            lock_timeout: self.lock_timeout,
            monotonic: Arc::new(std::time::Instant::now),
            messaging: self.scheduling_messaging(),
        })
    }

    fn calendar_sync_settings(&self) -> ats_core::scheduling::booking::sync::Settings {
        ats_core::scheduling::booking::sync::Settings {
            providers: self.calendars.clone(),
            keys: self.secrets.clone(),
            clock: self.clock.clone(),
            lock_timeout: self.lock_timeout,
        }
    }

    fn reminder_mail_settings(&self) -> Option<ats_core::scheduling::booking::reminders::Settings> {
        Some(ats_core::scheduling::booking::reminders::Settings {
            sender: self.email.clone()?,
            public_origin: self.auth.public_origin.clone()?,
            link_key: self.scheduling_link_key.clone(),
            seam: Arc::new(ats_core::scheduling::booking::book::DatabaseSeam),
            lock_timeout: self.lock_timeout,
            messaging: self.scheduling_messaging(),
        })
    }

    fn message_mail_settings(&self) -> Option<ats_core::scheduling::booking::messages::Settings> {
        Some(ats_core::scheduling::booking::messages::Settings {
            sender: self.email.clone()?,
            public_origin: self.auth.public_origin.clone()?,
            link_key: self.scheduling_link_key.clone(),
            clock: self.clock.clone(),
            lock_timeout: self.lock_timeout,
            messaging: self.scheduling_messaging(),
        })
    }

    /// The producer of `scheduling.invitation`, built on first use.
    pub(crate) async fn invitation_emails(&self) -> Result<&InvitationProducer, ApiError> {
        self.invitation_emails
            .get_or_try_init(|| async {
                InvitationProducer::build(self.pool.clone())
                    .await
                    .map_err(ApiError::internal)
            })
            .await
    }

    pub(crate) async fn assessment_jobs(
        &self,
    ) -> Result<&dyn ats_core::queue::AssessmentQueue, ApiError> {
        self.assessment_jobs
            .get_or_try_init(|| async {
                ats_core::assessments::jobs::Producer::build(self.pool.clone())
                    .await
                    .map(|producer| Arc::new(producer) as Arc<dyn ats_core::queue::AssessmentQueue>)
                    .map_err(ApiError::internal)
            })
            .await
            .map(Arc::as_ref)
    }

    /// The producer of `offers.email`, built on first use.
    pub(crate) async fn offer_emails(&self) -> Result<&OfferEmailProducer, ApiError> {
        self.offer_emails
            .get_or_try_init(|| async {
                OfferEmailProducer::build(self.pool.clone())
                    .await
                    .map_err(ApiError::internal)
            })
            .await
    }

    fn confirmation_mail(&self) -> Option<ConfirmationMail> {
        Some(ConfirmationMail::new(
            self.pool.clone(),
            self.digest_keys.clone(),
            Arc::clone(self.email.as_ref()?),
            self.auth.public_origin.clone()?,
            Arc::clone(&self.clock),
            self.lock_timeout,
            self.email_send_deadline,
        ))
    }

    /// What sends the privacy notice by phone: `None` without a `PUBLIC_ORIGIN`. Whether the
    /// organization has a messaging account is the channel's own answer, per organization.
    pub fn phone_notice_lane(&self) -> Option<ats_core::identity::notice::NoticeLane> {
        Some(ats_core::identity::notice::NoticeLane {
            outreach_hash: self.screening_hash_key.clone(),
            channel: std::sync::Arc::clone(&self.extensions.code_channel),
            clock: self.clock.clone(),
            origin: self.auth.public_origin.clone()?,
            // The workers put their stage-entry queue here when they start.
            stages: Arc::new(ats_core::queue::NoStageEntry),
        })
    }

    pub fn with_llm_gateway(mut self, gateway: LlmGateway) -> Self {
        self.llm_gateway = Some(gateway);
        self
    }

    pub fn with_lock_timeout(mut self, lock_timeout: std::time::Duration) -> Self {
        self.lock_timeout = lock_timeout;
        self
    }

    pub fn with_inbound_email(mut self, settings: InboundEmailSettings) -> Self {
        self.inbound_email = Arc::new(settings);
        self
    }

    pub fn with_ranking_statement_timeout(mut self, limit: std::time::Duration) -> Self {
        self.ranking_statement_timeout = limit;
        self
    }

    pub fn with_upload_limits(mut self, limits: Limits) -> Self {
        self.upload_admission = Arc::new(Admission::new(limits));
        self
    }

    /// The admission of uploads.
    pub fn upload_admission(&self) -> Arc<Admission> {
        self.upload_admission.clone()
    }

    /// The admission of import uploads.
    pub fn import_upload_admission(&self) -> Arc<Admission> {
        self.import_uploads.clone()
    }

    pub fn with_erasure_limits(mut self, limits: Limits) -> Self {
        self.erasure_admission = Arc::new(Admission::new(limits));
        self
    }

    /// The capacity of the analytics gate.
    pub fn analytics_admission(&self) -> Arc<Semaphore> {
        self.analytics_gate.permits()
    }

    /// The free places for requests that wait for the analytics gate.
    pub fn analytics_waiting_places(&self) -> Arc<Semaphore> {
        self.analytics_gate.places()
    }

    /// The capacity of the public portal gate.
    pub fn portal_admission(&self) -> Arc<Semaphore> {
        self.portal_admission.clone()
    }

    /// The free places for requests that wait for the public portal gate.
    pub fn portal_waiting_places(&self) -> Arc<Semaphore> {
        self.portal_waiting.clone()
    }

    pub fn with_portal_wait(mut self, wait: std::time::Duration) -> Self {
        self.portal_wait = wait;
        self
    }

    /// The capacity of the work that portal link requests leave for after their response.
    pub fn link_work_admission(&self) -> Arc<Semaphore> {
        self.link_work_admission.clone()
    }

    pub fn with_link_work_wait(mut self, wait: std::time::Duration) -> Self {
        self.link_work_wait = wait;
        self
    }

    pub fn with_email_send_deadline(mut self, deadline: std::time::Duration) -> Self {
        self.email_send_deadline = deadline;
        self
    }

    pub fn with_calendar_provider(mut self, provider: Arc<dyn CalendarProvider>) -> Self {
        self.calendars.insert(provider);
        self
    }

    pub fn with_scheduling_queues(
        mut self,
        calendar_sync: Arc<dyn CalendarSyncQueue>,
        messages: Arc<dyn SchedulingMessageQueue>,
        reminders: Arc<dyn SchedulingReminderQueue>,
    ) -> Self {
        self.calendar_sync_queue = calendar_sync;
        self.scheduling_messages = messages;
        self.scheduling_reminders = reminders;
        self
    }

    pub(crate) fn scheduling_queues<'a>(&'a self, messaging: Option<&'a Messaging>) -> Queues<'a> {
        Queues {
            messaging,
            sync: self.calendar_sync_queue.as_ref(),
            messages: self.scheduling_messages.as_ref(),
        }
    }

    pub fn with_secrets(mut self, secrets: Arc<SecretKeys>) -> Self {
        self.secrets = Some(secrets);
        self
    }

    pub fn with_email(mut self, email: Arc<dyn EmailSender>) -> Self {
        self.email = Some(email);
        self
    }

    pub fn with_careers_shell(mut self, shell: Arc<ShellFile>) -> Self {
        self.careers_shell = Some(shell);
        self
    }

    pub fn with_storage(mut self, storage: ConfiguredStore) -> Self {
        self.storage = Some(storage);
        self
    }

    pub fn with_extensions(mut self, extensions: Extensions) -> Self {
        self.extensions = extensions;
        self
    }

    pub fn with_auth(mut self, auth: AuthConfig) -> Self {
        self.auth = auth;
        self
    }

    /// The license status of `organization` at one reading of the clock (ADR 0003 §5, A3).
    pub fn license_status(&self, organization: OrganizationId) -> LicenseStatus {
        self.extensions
            .license
            .status(organization, self.clock.now())
    }

    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    pub fn with_passwords(mut self, passwords: Arc<dyn PasswordHasher>) -> Self {
        self.passwords = passwords;
        self
    }
}

/// The API's routes, before the cross-cutting layers. Each one is in the OpenAPI document:
/// routes are added only in [`crate::openapi`].
pub fn routes() -> Router<AppState> {
    crate::openapi::routes()
}

/// The complete API: [`routes`] with the CSRF check, state, and [`with_layers`].
pub fn router(state: AppState, layers: LayerConfig) -> Router {
    let routes = routes().route_layer(middleware::from_fn_with_state(
        state.clone(),
        crate::auth::csrf::require_origin,
    ));
    with_layers(routes.with_state(state), layers)
}

/// Adds the layers every API router needs: unknown-route fallback, body limit, panic
/// recovery, Problem Details, request logging, and request IDs (outermost).
pub fn with_layers(router: Router, config: LayerConfig) -> Router {
    router
        .fallback(|| async { ApiError::NotFound })
        .layer(DefaultBodyLimit::max(config.max_body_bytes))
        .layer(CatchPanicLayer::custom(error::panic_response))
        .layer(middleware::from_fn(
            crate::renamed::refuse_conflicting_headers,
        ))
        .layer(middleware::from_fn(error::problem_details))
        .layer(middleware::from_fn(log_request))
        .layer(middleware::from_fn(request_id::request_id))
}

/// Logs one line per request with the route template, never the raw path or query, which may
/// contain identifiers a user typed. Health probes log at `debug` only.
async fn log_request(request: Request, next: Next) -> Response {
    let method = request.method().clone();
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map(|p| p.as_str().to_owned());
    let trace_id = request
        .extensions()
        .get::<RequestId>()
        .map(|id| id.as_str().to_owned())
        .unwrap_or_default();
    // Classify the read for the volume budgets without logging any query value.
    let filtered = request.uri().query().is_some_and(|query| {
        query.split('&').any(|pair| {
            matches!(
                pair.split_once('=').map(|(key, _)| key),
                Some("q" | "entered_after" | "entered_before" | "scorecards")
            )
        })
    });
    let started = Instant::now();
    let response = next.run(request).await;
    let route = route.as_deref().unwrap_or("<unmatched>");
    let status = response.status().as_u16();
    let elapsed = started.elapsed();
    let latency_ms = elapsed.as_millis() as u64;
    // Microseconds too: the volume run (`ats-load`) reads its percentiles from this line.
    let latency_us = elapsed.as_micros() as u64;
    if matches!(route, "/healthz" | "/readyz") {
        tracing::debug!(%method, route, status, latency_ms, latency_us, trace_id, "request");
    } else {
        tracing::info!(%method, route, status, latency_ms, latency_us, trace_id, filtered, "request");
    }
    response
}

/// Startup failures. The API never starts serving after one of these.
#[derive(Debug, thiserror::Error)]
pub enum StartupError {
    #[error("WEB_APP_SHELL_PATH: {0}")]
    WebAppShell(#[source] ShellError),
    #[error("cannot set up the calendar provider client")]
    CalendarClient,
    #[error("cannot set up the Google Indexing client")]
    IndexingClient,
    #[error(transparent)]
    Database(#[from] DbError),
    #[error("cannot listen on the configured address")]
    Listen(#[source] std::io::Error),
    #[error("the HTTP server failed")]
    Serve(#[source] std::io::Error),
    #[error(transparent)]
    Workers(#[from] WorkerError),
    #[error(transparent)]
    WebhookTls(#[from] ats_workers::webhook_transport::TlsSetupError),
    #[error("cannot find the server's own executable")]
    Executable(#[source] std::io::Error),
    #[error("cannot set up the object store")]
    Storage(#[source] StorageError),
    #[error(transparent)]
    Admission(#[from] ats_core::fast_apply::upload::AdmissionConfigError),
    #[error("cannot set up the email sender")]
    Email(#[source] ats_core::email::EmailError),
    /// The database role skips row-level security and `DATABASE_ALLOW_RLS_BYPASS` is not `true`.
    #[error(
        "the database role {0}, so row-level security would not apply; connect as a role \
         without SUPERUSER and BYPASSRLS, or set DATABASE_ALLOW_RLS_BYPASS=true to accept the risk"
    )]
    RlsBypass(&'static str),
    /// `IDENTITY_DIGEST_KEY` is not the key this database was first started with, or the key
    /// check cannot be read (ADR 0010 section 2).
    #[error(transparent)]
    IdentityKey(#[from] KeyError),
    #[error(transparent)]
    ScreeningHashKey(#[from] HashKeyError),
    /// A stored secret names a key version `SECRETS_ENCRYPTION_KEYS` does not configure
    /// (ADR 0003 §6).
    #[error(transparent)]
    SecretKeyMissing(ats_core::llm_credentials::MissingKeyVersion),
    /// The HTTP client every LLM provider adapter shares cannot be built (for example, no
    /// usable TLS root certificate).
    #[error(transparent)]
    LlmHttp(#[from] ats_core::ai::HttpClientError),
    /// A setting is missing or invalid at startup.
    #[error(transparent)]
    Config(#[from] ConfigError),
}

/// Builds the one LLM gateway the API keeps in its state (ADR 0005 §5): the environment's
/// gateway limits, [`ats_core::llm_credentials::DbCredentialResolver`] over `pool` with the
/// configured fallback and key ring, the Postgres usage store, and `clock`. One adapter per
/// real provider kind is installed, because a stored organization configuration may name any
/// of them; the fake provider, with the committed Job Architect fixtures registered, is
/// installed only when `LLM_PROVIDER=fake`, so a server configured with a real provider can
/// never answer from a fixture.
pub fn build_llm_gateway(
    config: &ApiConfig,
    pool: &PgPool,
    clock: Arc<dyn Clock>,
) -> Result<LlmGateway, StartupError> {
    let mut http = ProviderHttp::new(clock.clone())?;
    if config.llm_private_endpoints == PrivateEndpoints::Deny {
        http = http.deny_private_endpoints()?;
    }
    let resolver =
        ats_core::llm_credentials::DbCredentialResolver::new(pool.clone(), config.secrets.clone())
            .with_fallback(config.llm_credentials_fallback, config.llm.clone());
    let mut gateway = LlmGateway::new(
        config.llm_limits.clone(),
        Arc::new(resolver),
        Arc::new(PgUsageStore::new(pool.clone())),
        clock,
    )
    .with_authorization_pool(pool.clone());
    for kind in [
        ProviderKind::OpenAiCompatible,
        ProviderKind::Anthropic,
        ProviderKind::Gemini,
        ProviderKind::Ollama,
    ] {
        gateway = gateway.with_provider(adapter_for(kind, &http));
    }
    if config.llm.provider() == Some(ProviderKind::Fake) {
        gateway = gateway.with_provider(Arc::new(served_fake()));
    }
    Ok(gateway)
}

impl From<StoredKeyCheckError> for StartupError {
    fn from(err: StoredKeyCheckError) -> Self {
        match err {
            StoredKeyCheckError::Missing(missing) => Self::SecretKeyMissing(missing),
            StoredKeyCheckError::Db(db) => Self::Database(db),
        }
    }
}

/// Why a database role would skip every row-level security policy, or `None`.
pub fn rls_bypass_reason(superuser: bool, bypass_rls: bool) -> Option<&'static str> {
    match (superuser, bypass_rls) {
        (true, true) => Some("is a superuser and has BYPASSRLS"),
        (true, false) => Some("is a superuser"),
        (false, true) => Some("has BYPASSRLS"),
        (false, false) => None,
    }
}

/// Decides whether the API may start with a role that has these attributes (ADR 0003 §1).
/// With `allow`, it always starts and logs a warning.
pub fn check_rls_bypass(
    superuser: bool,
    bypass_rls: bool,
    allow: bool,
) -> Result<(), StartupError> {
    let reason = rls_bypass_reason(superuser, bypass_rls);
    if allow {
        tracing::warn!(
            role_bypasses_rls = reason.is_some(),
            reason = reason.unwrap_or("none"),
            "DATABASE_ALLOW_RLS_BYPASS=true: the API starts even if its database role skips \
             row-level security"
        );
        return Ok(());
    }
    reason.map_or(Ok(()), |reason| Err(StartupError::RlsBypass(reason)))
}

/// Reads `rolsuper` and `rolbypassrls` of the connected role and applies [`check_rls_bypass`].
pub async fn check_database_role(pool: &PgPool, allow: bool) -> Result<(), StartupError> {
    let (superuser, bypass_rls): (bool, bool) =
        sqlx::query_as("SELECT rolsuper, rolbypassrls FROM pg_roles WHERE rolname = current_user")
            .fetch_one(pool)
            .await
            .map_err(DbError::from)?;
    check_rls_bypass(superuser, bypass_rls, allow)
}

/// Warns once, naming the tables, when the API's database role can still update, delete from,
/// or truncate an append-only table (consent and privacy spec §4; ADR 0004 §3). Such a role
/// (the owner, in a single-role install) is protected from changing their rows only by the
/// triggers, which it can disable. It does not stop the API: a single-role install is supported
/// for development and CI. Production runs the API as a role with only `SELECT` and `INSERT` on
/// them (`docs/deployment/database.md`).
pub async fn check_append_only_privileges(pool: &PgPool) -> Result<(), StartupError> {
    let tables = ats_core::privacy::append_only::changeable_tables(pool, None).await?;
    if !tables.is_empty() {
        tracing::warn!(
            tables = %tables.join(", "),
            "the API's database role can update, delete from, or truncate the append-only \
             tables {}; only their triggers protect them, and a table owner can disable \
             triggers. Run the API as a role with only SELECT and INSERT on them \
             (docs/deployment/database.md)",
            tables.join(", ")
        );
    }
    Ok(())
}

/// Warns once when the pools of this process (the API's own of `api_connections`, the live
/// board's poller, and the job workers') can open more connections than the database server
/// gives an ordinary role. It does not stop the API, which may run with little traffic for a
/// long time before a connection is refused.
async fn check_connection_limit(pool: &PgPool, api_connections: u32) -> Result<(), StartupError> {
    let available: i32 = sqlx::query_scalar(
        "SELECT current_setting('max_connections')::int
              - current_setting('superuser_reserved_connections')::int
              - COALESCE(current_setting('reserved_connections', true)::int, 0)",
    )
    .fetch_one(pool)
    .await
    .map_err(DbError::from)?;
    let opens = i64::from(api_connections) + 1 + i64::from(ats_workers::POOL_CONNECTIONS);
    if opens > i64::from(available) {
        tracing::warn!(
            opens,
            available,
            "this process can open more database connections than the server gives it; raise \
             max_connections or lower VEYTOR_DB_MAX_CONNECTIONS (docs/deployment/database.md)"
        );
    }
    Ok(())
}

/// A connected, migrated API that has not bound its listener yet.
#[derive(Debug)]
pub struct PreparedApi {
    protected: Option<(
        ats_core::queue::ProtectedQueueRuntime,
        Arc<ats_core::queue::ProtectedAssessmentQueue>,
        Arc<ProtectedStageEntryDispatch>,
    )>,
    assessment_mail: Option<ats_workers::assessments::Mail>,
    state: AppState,
    layers: LayerConfig,
    retention_sweep_schedule: String,
    talent: ats_workers::talent_jobs::TalentSettings,
}

impl PreparedApi {
    /// Builds the object store (it opens no connection), connects to the database, refuses a
    /// role that skips row-level security, and, unless disabled, applies every migration.
    pub async fn prepare(config: &ApiConfig) -> Result<Self, StartupError> {
        let storage = config
            .storage
            .as_ref()
            .map(|settings| settings.build(Arc::new(SystemClock)))
            .transpose()
            .map_err(StartupError::Storage)?;
        // Public uploads exist only with a store (ADR 0014 A5).
        if storage.is_some() {
            config
                .admission
                .validate(config.database.max_connections as usize)?;
        }
        let email = config
            .email
            .as_ref()
            .map(EmailSettings::sender)
            .transpose()
            .map_err(StartupError::Email)?;
        let careers_shell = config
            .web_app_shell_path
            .clone()
            .map(ShellFile::load)
            .transpose()
            .map_err(StartupError::WebAppShell)?;
        if careers_shell.is_none() {
            tracing::warn!(
                setting = "WEB_APP_SHELL_PATH",
                "not set: the careers pages are served without the web app, and its pages under /careers/ are unavailable"
            );
        }
        let pool = db::connect(&config.database).await?;
        if let Err(err) = check_database_role(&pool, config.allow_rls_bypass).await {
            pool.close().await;
            return Err(err);
        }
        // Refuse a layout mismatch before migrations, registration or any ordinary producer.
        let protected = if let Some(settings) = &config.protected_queue {
            let runtime = ats_core::queue::ProtectedQueueRuntime::connect(
                pool.clone(),
                settings.installation,
            )
            .await?;
            let producer = Arc::new(ats_core::queue::ProtectedAssessmentQueue::new(
                settings.installation,
                settings.generation,
                *settings.key.expose(),
            ));
            let dispatch = Arc::new(ProtectedStageEntryDispatch::new(
                ats_core::queue::StageEntryProducer::new(
                    settings.installation,
                    settings.generation,
                    *settings.key.expose(),
                ),
            ));
            Some((runtime, producer, dispatch))
        } else {
            let installed: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_namespace WHERE nspname='queue_runtime')"
            ).fetch_one(&pool).await.map_err(DbError::from)?;
            if installed {
                return Err(ConfigError::Invalid {
                    name: "VEYTOR_QUEUE_INSTALLATION_ID",
                }
                .into());
            }
            None
        };
        // Before anything writes: an older build ignores the rules a newer version brought.
        if let Some(version) = db::first_unknown_applied_version(&pool).await? {
            pool.close().await;
            return Err(DbError::NewerDatabase { version }.into());
        }
        if config.migrate_on_start {
            let report = db::migrate(&pool).await?;
            tracing::info!(applied = report.applied.len(), "migrations are up to date");
        }
        if let Err(err) =
            ats_core::llm_credentials::check_stored_key_versions(&pool, config.secrets.as_deref())
                .await
        {
            pool.close().await;
            return Err(err.into());
        }
        check_append_only_privileges(&pool).await?;
        check_connection_limit(&pool, config.database.max_connections).await?;
        let digest_keys = {
            let raw = config.identity_digest_key.clone();
            match DigestKeys::load_with(&pool, |name| {
                (name == ats_core::candidates::identity::KEY_VARIABLE).then(|| raw.expose().clone())
            })
            .await
            {
                Ok(keys) => keys,
                Err(err) => {
                    pool.close().await;
                    return Err(err.into());
                }
            }
        };
        if let Some(key) = &config.screening_hash_key
            && let Err(error) = key.check_database(&pool).await
        {
            pool.close().await;
            return Err(error.into());
        }
        // The consent predicate reads these rows (ADR 0012 section 5): a process installs its
        // Country Pack before it serves, and the merge only ever raises a minimum.
        ats_core::privacy::notice_minimums::install_country_pack_minimums(&pool).await?;
        let geocoder = match config.postal_codes_path.clone() {
            None => TsvPostalGeocoder::default(),
            Some(path) => {
                match tokio::task::spawn_blocking(move || TsvPostalGeocoder::load(&path)).await {
                    Ok(Ok(geocoder)) => geocoder,
                    _ => {
                        pool.close().await;
                        return Err(ConfigError::Invalid {
                            name: "POSTAL_CODES_PATH",
                        }
                        .into());
                    }
                }
            }
        };
        let mut state = AppState::new(pool, digest_keys)
            .with_auth(config.auth.clone())
            .with_lock_timeout(config.database.lock_timeout)
            .with_email_send_deadline(config.email_send_deadline)
            .with_upload_limits(config.admission.upload)
            .with_inbound_email(config.inbound_email.clone())
            .with_erasure_limits(config.admission.erasure);
        if let Some((runtime, producer, dispatch)) = &protected {
            runtime
                .register(ats_core::queue::OrdinaryQueue::StageEntry)
                .await
                .map_err(WorkerError::ProtectedStartup)?;
            state.stage_entry = Arc::new(OnceCell::new_with(Some(dispatch.clone())));
            state.assessment_jobs = Arc::new(OnceCell::new_with(Some(producer.clone())));
        }
        state.analytics_statement_timeout = config.database.analytics_statement_timeout;
        state.spam_network_key = Some(config.spam_network_key.clone());
        state.privacy_notice_trusted_origins = config.privacy_notice_trusted_origins.clone();
        state.privacy_notice_recovery_origin = config.privacy_notice_recovery_origin.clone();
        state.interview_recording_max_bytes = config.interview_recording_max_bytes;
        state.storage = storage;
        state.email = email;
        state.secrets = config.secrets.clone();
        for settings in &config.calendars {
            let client = OAuthClient::new(ProviderSettings::clone(settings), state.clock.clone())
                .map_err(|_| StartupError::CalendarClient)?;
            state.calendars.insert(Arc::new(client));
        }
        state.webhooks = Arc::new(config.webhooks.clone());
        state.google_indexing = config.google_indexing.clone();
        state.outreach_domain = config.outreach_domain.clone();
        state.outreach_inbound = config.outreach_inbound.clone();
        state.outreach_keys = config.outreach_keys.clone();
        state.screening_hash_key = config.screening_hash_key.clone();
        state.screening = config.screening.clone();
        state.assessment_link_key = config.assessment_link_key.clone();
        state = state.with_account_validators(
            ats_core::messaging::accounts::AccountValidators::default()
                .with(ChannelKind::Whatsapp, Arc::new(config.whatsapp.clone())),
        );
        state.scheduling_link_key = SchedulingLinkKey::parse(config.scheduling_link_key.expose())
            .map_err(|_| ConfigError::Invalid {
            name: ats_core::scheduling::booking::link::KEY_VARIABLE,
        })?;
        state.offer_link_key =
            OfferLinkKey::parse(config.offer_link_key.expose()).map_err(|_| {
                ConfigError::Invalid {
                    name: ats_core::offers::links::KEY_VARIABLE,
                }
            })?;
        state.geocoder = Arc::new(geocoder);
        // The live board: its cursor key, its limits, and a one-connection pool for the
        // poller so streams and refetches cannot starve it (ADR 0009 §2).
        let cursor_keys = Arc::new(CursorKeys::parse(
            config.pipeline_cursor_key.expose(),
            config
                .pipeline_cursor_previous_key
                .as_ref()
                .map(|key| key.expose().as_str()),
        )?);
        let poll_pool = {
            let mut settings = config.database.clone();
            settings.max_connections = 1;
            match db::connect(&settings).await {
                Ok(pool) => pool,
                Err(err) => {
                    state.pool.close().await;
                    return Err(err.into());
                }
            }
        };
        let clock = state.clock.clone();
        state = state.with_live(LiveHub::new(
            config.live.clone(),
            cursor_keys,
            clock,
            poll_pool,
        ));
        match build_llm_gateway(config, &state.pool, state.clock.clone()) {
            Ok(gateway) => state.llm_gateway = Some(gateway),
            Err(err) => {
                state.pool.close().await;
                return Err(err);
            }
        }
        let talent = ats_workers::talent_jobs::TalentSettings {
            ai: state
                .llm_gateway
                .clone()
                .map(|gateway| ats_core::talent::jobs::TalentAi {
                    gateway,
                    credentials: Arc::new(
                        ats_core::llm_credentials::DbCredentialResolver::new(
                            state.pool.clone(),
                            config.secrets.clone(),
                        )
                        .with_fallback(config.llm_credentials_fallback, config.llm.clone()),
                    ),
                }),
            geocoder: state.geocoder.clone(),
            lock_timeout: state.lock_timeout,
            repair_batch: config.talent_repair_batch,
            max_indexes_per_org: config.talent_max_indexes_per_org,
            inprocess_index_poll_seconds: config.talent_inprocess_index_poll_seconds,
            audit_entries_per_minute: config.talent_search.audit_entries_per_minute,
            statement_timeout: config.talent_search.statement_timeout,
        };
        state.careers_shell = careers_shell.map(Arc::new);
        state.talent_search = config.talent_search.clone();
        state.talent_ai.clone_from(&talent.ai);
        let assessment_mail = match (
            &config.assessment_link_key,
            &config.email,
            &state.auth.public_origin,
        ) {
            (Some(key), Some(email), Some(origin)) => Some(ats_workers::assessments::Mail {
                key: key.clone(),
                origin: origin.clone(),
                route: ats_core::assessments::delivery::Route::new(email.from.address(), email)
                    .map_err(StartupError::Email)?,
            }),
            _ => None,
        };
        Ok(Self {
            protected,
            assessment_mail,
            talent,
            state,
            layers: config.layers,
            retention_sweep_schedule: config.retention_sweep_schedule.clone(),
        })
    }

    /// Replaces the Community [`Extensions`] with a binary's own.
    pub fn with_extensions(mut self, extensions: Extensions) -> Self {
        self.state.extensions = extensions;
        self
    }

    /// The same task tracker used by the request handlers and graceful shutdown.
    pub fn background(&self) -> BackgroundTasks {
        self.state.background.clone()
    }

    pub fn router(&self) -> Router {
        router(self.state.clone(), self.layers)
    }

    /// Starts the job workers, then serves until `shutdown` resolves. On shutdown it finishes
    /// in-flight requests, stops the workers, and closes the pool. The job queue schema must
    /// exist: run the migrations first, at startup or with `ats-api migrate`.
    pub async fn serve(
        mut self,
        listener: TcpListener,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> Result<(), StartupError> {
        let workers = if let Some((runtime, producer, dispatch)) = self.protected.take() {
            tracing::error!(
                "protected queue layout: only stage-entry and assessment jobs run; the other jobs, \
                 retention and erasure included, do not"
            );
            runtime
                .register_assessments()
                .await
                .map_err(WorkerError::ProtectedStartup)?;
            let mut stage_settings = self.state.stage_entry_settings();
            if self.state.assessment_link_key.is_some() {
                stage_settings.assessments = Some(producer.clone());
            }
            let handler = ats_workers::assessments::ProtectedHandler::new(
                self.state.pool.clone(),
                producer,
                self.assessment_mail.take(),
                self.state.lock_timeout,
            );
            let stage_entry = ats_workers::stage_entry::spawn_protected(
                runtime.clone(),
                self.state.pool.clone(),
                dispatch,
                stage_settings,
            );
            ServingWorkers::Protected {
                stage_entry,
                assessments: tokio::spawn(ats_workers::assessments::run_protected(
                    runtime, handler,
                )),
            }
        } else {
            ServingWorkers::Ordinary(Box::new(self.start_ordinary().await?))
        };
        let app = self.router();
        if let Ok(addr) = listener.local_addr() {
            tracing::info!(%addr, "serving");
        }
        self.state.live.spawn();
        let live = Arc::clone(&self.state.live);
        let shutdown = async move {
            shutdown.await;
            live.shutdown();
        };
        let app = app.into_make_service_with_connect_info::<SocketAddr>();
        let served = axum::serve(listener, app)
            .with_graceful_shutdown(shutdown)
            .await
            .map_err(StartupError::Serve);
        let stopped = workers.shutdown().await.map_err(StartupError::from);
        // Emails a request started, such as a password reset link, finish before the pool closes.
        self.state.background.idle().await;
        self.state.pool.close().await;
        served.and(stopped)
    }

    async fn start_ordinary(&mut self) -> Result<Workers, StartupError> {
        let resumes = match &self.state.llm_gateway {
            Some(gateway) => {
                let sandbox = Arc::new(SandboxExtractor::of_server(
                    std::env::current_exe().map_err(StartupError::Executable)?,
                ));
                Some(ResumeSettings {
                    gateway: gateway.clone(),
                    extractor: sandbox.clone(),
                    images: sandbox,
                    lock_timeout: self.state.lock_timeout,
                })
            }
            None => None,
        };
        let settings = WorkerSettings {
            resumes,
            talent: self.talent.clone(),
            digest_keys: self.state.digest_keys.clone(),
            clock: self.state.clock.clone(),
            storage: self.state.storage.as_ref().map(ConfiguredStore::store),
            retention_sweep: ats_workers::retention_sweep_schedule(&self.retention_sweep_schedule)?,
            deletions_due: ats_core::repo::object_deletions::DueClock::Database,
            notice_dispatcher: self.state.notice_dispatcher(),
            phone_notices: self.state.phone_notice_lane(),
            outreach_keys: self
                .state
                .outreach_keys
                .clone()
                .filter(|_| self.state.outreach_inbound.configured()),
            outreach_hash: self.state.screening_hash_key.clone(),
            outreach_domain: self.state.outreach_domain.clone(),
            stage_entry: Some(self.state.stage_entry_settings()),
            screening: self.state.screening_settings(),
            confirmation_mail: self.state.confirmation_mail(),
            assessment_mail: self.assessment_mail.take(),
            assessment_lock_timeout: self.state.lock_timeout,
            offer_mail: self.state.offer_mail_settings(),
            invitation_mail: self.state.invitation_mail_settings(),
            calendar_sync: Some(self.state.calendar_sync_settings()),
            message_mail: self.state.message_mail_settings(),
            reminder_mail: self.state.reminder_mail_settings(),
            restart: ats_workers::RestartPolicy::default(),
            google_indexing: self
                .state
                .google_indexing
                .client(self.state.clock.clone())
                .map_err(|_| StartupError::IndexingClient)?,
            webhooks: Some(WebhookWorkerSettings {
                keys: self.state.secrets.clone(),
                settings: self.state.webhooks.clone(),
                lock_timeout: self.state.lock_timeout,
                transport: Arc::new(HttpWebhookTransport::new(
                    self.state.webhooks.addresses.clone(),
                )?),
            }),
        };
        let workers = match Workers::start_with(self.state.pool.clone(), settings).await {
            Ok(workers) => workers,
            Err(err) => {
                self.state.pool.close().await;
                return Err(err.into());
            }
        };
        self.state.deliver_notice = workers.deliver_notice().cloned();
        self.state.webhook_queue = Arc::new(OnceCell::new_with(Some(Arc::new(
            workers.webhook_queue().clone(),
        )
            as Arc<dyn WebhookQueue>)));
        // The workers have started, so the job queue exists.
        self.state.indexing =
            Arc::new(OnceCell::new_with(Some(self.state.build_indexing().await?)));
        self.state.calendar_sync_queue =
            Arc::new(CalendarSyncProducer::build(self.state.pool.clone()).await?);
        self.state.scheduling_messages =
            Arc::new(MessageProducer::build(self.state.pool.clone()).await?);
        if let Some(queue) = workers.stage_entry() {
            self.state.stage_entry = Arc::new(OnceCell::new_with(Some(
                Arc::new(queue.clone()) as Arc<dyn StageEntryDispatch>
            )));
        }
        self.state.scheduling_reminders = Arc::new(
            ats_core::scheduling::booking::jobs::ReminderProducer::build(self.state.pool.clone())
                .await?,
        );
        if let Some(jobs) = workers.screening() {
            self.state.screening_queues = Arc::new(OnceCell::new_with(Some(jobs.queues().clone())));
        }
        if let Some(jobs) = workers.resumes() {
            self.state.resume_queues = Arc::new(OnceCell::new_with(Some(jobs.queues().clone())));
        }
        Ok(workers)
    }
}

enum ServingWorkers {
    Ordinary(Box<Workers>),
    Protected {
        stage_entry: tokio::task::JoinHandle<()>,
        assessments: tokio::task::JoinHandle<()>,
    },
}

impl ServingWorkers {
    async fn shutdown(self) -> Result<(), WorkerError> {
        match self {
            Self::Ordinary(workers) => workers.shutdown().await,
            Self::Protected {
                stage_entry,
                assessments,
            } => {
                stage_entry.abort();
                assessments.abort();
                let _ = tokio::join!(stage_entry, assessments);
                Ok(())
            }
        }
    }
}

/// Runs the API: prepare, then bind, then serve. Nothing listens before migrations succeed.
pub async fn run(
    config: ApiConfig,
    extensions: Extensions,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), StartupError> {
    let api = PreparedApi::prepare(&config)
        .await?
        .with_extensions(extensions);
    let listener = TcpListener::bind(config.listen_addr)
        .await
        .map_err(StartupError::Listen)?;
    api.serve(listener, shutdown).await
}

/// `ats-api migrate`: applies every migration and returns.
pub async fn migrate_only(config: &DatabaseSettings) -> Result<(), StartupError> {
    let pool = db::connect(config).await?;
    let report = db::migrate(&pool).await;
    pool.close().await;
    let report = report?;
    tracing::info!(applied = report.applied.len(), "migrations are up to date");
    Ok(())
}

fn served_fake() -> FakeProvider {
    let fake = FakeProvider::non_recording();
    architect::register_fixtures(&fake);
    ats_core::career_site::generate::register_fixtures(&fake);
    ats_core::resumes::fixtures::register_fixtures(&fake);
    ats_core::fit::explain::fixtures::register_fixtures(&fake);
    ats_core::ai::fake::talent_search::register_fixtures(&fake);
    fake
}

#[tokio::test]
async fn served_fake_discards_prompts_and_embeddings() {
    use ats_core::ai::provider::{LlmProvider, ProviderEmbedRequest, ProviderRequest};
    let fake = served_fake();
    let config = ats_core::ai::ProviderConfig {
        endpoint_source: ats_core::ai::EndpointSource::Operator,
        provider: ProviderKind::Fake,
        base_url: None,
        model: "fake-model".into(),
        api_key: Default::default(),
        embedding_model: None,
        account_generation: None,
    };
    let request = ProviderRequest {
        purpose: architect::PURPOSE,
        model: config.model.clone(),
        instructions: "fixture".into(),
        content: "brief-canary".into(),
        image: None,
        schema: serde_json::json!({"type":"object"}),
        max_output_tokens: 500,
    };
    fake.complete(&config, &request).await.unwrap();
    fake.embed(
        &config,
        &ProviderEmbedRequest {
            purpose: architect::PURPOSE,
            model: config.model.clone(),
            inputs: vec!["embedding-canary".into()],
        },
    )
    .await
    .unwrap();
    assert!(fake.requests().is_empty());
    assert!(fake.embed_requests().is_empty());
}

#[cfg(test)]
mod portal_capacity_tests {
    #[test]
    fn portal_requests_and_link_work_take_at_most_half_of_the_pool() {
        for max in 4..=1_000 {
            let (portal, link_work) = super::portal_capacity(max);
            assert!(portal >= 1 && link_work >= 1, "{max}");
            assert!(portal + link_work <= max as usize / 2, "{max}");
        }
        for max in 1..4 {
            assert_eq!(super::portal_capacity(max), (1, 1), "{max}");
        }
    }
}
