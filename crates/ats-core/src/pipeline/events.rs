//! Live pipeline events (spec §7.10, ADR 0009): the IDs-only outbox row written in
//! each change's own transaction, the horizon-bounded poll, the stored sweep
//! frontier, and the sealed, opaque cursor.
//!
//! A row exists only if its change committed, and a reader only passes rows
//! whose writing transaction has ended: it reads `(tx_id, id)` below the
//! horizon `pg_snapshot_xmin(pg_current_snapshot())`. The cursor that names a
//! position on the wire is an AEAD ciphertext bound to one organization and job,
//! so no viewer can read another tenant's write rate from it.

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jiff::Timestamp;
use sqlx::PgPool;
use uuid::Uuid;

use crate::config::{ConfigError, env_lookup, lookup_var};
use crate::cursor::{KEY_BYTES, Sealer};
use crate::db::DbError;
use crate::ids::{BusinessUnitId, JobId, OrganizationId};
use crate::tenancy::{SystemTx, TenantTx};

/// The closed set of event kinds (ADR 0009 §3, amended by this slice for
/// `candidates_changed`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EventKind {
    ApplicationCreated,
    ApplicationsMoved,
    StagesChanged,
    PanelChanged,
    ScorecardsChanged,
    CandidatesChanged,
}

impl EventKind {
    pub const ALL: [Self; 6] = [
        Self::ApplicationCreated,
        Self::ApplicationsMoved,
        Self::StagesChanged,
        Self::PanelChanged,
        Self::ScorecardsChanged,
        Self::CandidatesChanged,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ApplicationCreated => "application_created",
            Self::ApplicationsMoved => "applications_moved",
            Self::StagesChanged => "stages_changed",
            Self::PanelChanged => "panel_changed",
            Self::ScorecardsChanged => "scorecards_changed",
            Self::CandidatesChanged => "candidates_changed",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }
}

/// The most application IDs one event may name (the migration's `CHECK`).
pub const MAX_APPLICATION_IDS: usize = 100;
/// The most stage IDs one event may name: a job's active stages.
pub const MAX_STAGE_IDS: usize = 22;

/// A change to record. It carries IDs and a kind, never a field of the changed
/// rows.
#[derive(Debug, Clone)]
pub struct NewEvent {
    pub kind: EventKind,
    pub stage_ids: Vec<Uuid>,
    pub application_ids: Vec<Uuid>,
}

impl NewEvent {
    pub fn new(kind: EventKind) -> Self {
        Self {
            kind,
            stage_ids: Vec::new(),
            application_ids: Vec::new(),
        }
    }

    pub fn stages(mut self, ids: impl IntoIterator<Item = Uuid>) -> Self {
        self.stage_ids = ids.into_iter().collect();
        self
    }

    pub fn applications(mut self, ids: impl IntoIterator<Item = Uuid>) -> Self {
        self.application_ids = ids.into_iter().collect();
        self
    }

    /// Caps the named IDs so the row satisfies its `CHECK`s: the newest
    /// applications are kept (the client refetches whole columns anyway).
    fn capped(mut self) -> Self {
        if self.stage_ids.len() > MAX_STAGE_IDS {
            self.stage_ids.truncate(MAX_STAGE_IDS);
        }
        if self.application_ids.len() > MAX_APPLICATION_IDS {
            self.application_ids.truncate(MAX_APPLICATION_IDS);
        }
        self
    }
}

const RECORD: &str = "
INSERT INTO pipeline_events (
    organization_id, business_unit_id, job_id, kind, stage_ids, application_ids
) VALUES ($1, $2, $3, $4, $5, $6)";

/// Writes the event in the change's own transaction, so it exists only if the
/// change commits (ADR 0009 §2).
pub async fn record(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    event: NewEvent,
) -> Result<(), DbError> {
    let event = event.capped();
    sqlx::query(RECORD)
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(event.kind.as_str())
        .bind(&event.stage_ids)
        .bind(&event.application_ids)
        .execute(tx.conn())
        .await?;
    Ok(())
}

const CANDIDATE_APPLICATIONS: &str = "
SELECT job_id, id FROM applications
WHERE organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
ORDER BY job_id, id";

/// Records one `candidates_changed` event per job of the candidate that has an
/// application, naming its applications on that job (spec §7.10): after an
/// erasure, or after a change of the candidate's name or email. It carries no
/// field of the candidate and never says which change happened.
///
/// The caller holds the candidate row lock, so an intake into another job
/// either committed before this read or waits for it.
pub async fn record_candidates_changed(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: crate::ids::CandidateId,
) -> Result<(), DbError> {
    let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(CANDIDATE_APPLICATIONS)
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .fetch_all(tx.conn())
        .await?;
    let mut jobs: Vec<(Uuid, Vec<Uuid>)> = Vec::new();
    for (job, application) in rows {
        match jobs.last_mut() {
            Some((last, applications)) if *last == job => applications.push(application),
            _ => jobs.push((job, vec![application])),
        }
    }
    for (job, applications) in jobs {
        record(
            tx,
            unit,
            JobId::from_uuid(job),
            NewEvent::new(EventKind::CandidatesChanged).applications(applications),
        )
        .await?;
    }
    Ok(())
}

/// A position in the installation-wide event order: the writing transaction and
/// the row inside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Position {
    pub tx_id: i64,
    pub id: i64,
}

impl Position {
    /// The position a board read covers: the horizon, before every event that
    /// has not committed yet.
    pub fn at_horizon(horizon: i64) -> Self {
        Self {
            tx_id: horizon,
            id: 0,
        }
    }
}

/// One event row as a poll reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolledEvent {
    pub position: Position,
    pub organization_id: OrganizationId,
    pub job_id: JobId,
    pub kind: EventKind,
    pub stage_ids: Vec<Uuid>,
    pub application_ids: Vec<Uuid>,
    pub created_at: Timestamp,
}

/// What one poll read: the rows after the position and below the horizon, the
/// horizon itself, the stored sweep frontier, and how old the oldest readable
/// row still pending is.
#[derive(Debug, Clone, Default)]
pub struct Poll {
    pub events: Vec<PolledEvent>,
    pub horizon: i64,
    pub frontier: i64,
    /// `now() - min(created_at)` over the rows at or above the horizon, in
    /// seconds, read by the poll's own statement with the database clock.
    pub oldest_pending_secs: Option<f64>,
}

/// The most rows one poll returns.
pub const POLL_LIMIT: usize = 1000;

/// Tuning of the live board, every value a setting (ADR 0009 §2, §4, §6).
#[derive(Debug, Clone)]
pub struct LiveSettings {
    /// How often the poller polls.
    pub poll_interval: Duration,
    /// The quiet-stream keep-alive.
    pub keep_alive: Duration,
    /// How long one stream lives before the browser reconnects.
    pub stream_lifetime: Duration,
    /// How often a running stream re-checks its authorization.
    pub check_interval: Duration,
    /// How old the oldest unreadable event must be to report `delayed`.
    pub delayed_threshold: Duration,
    /// Open streams allowed per session.
    pub max_per_session: usize,
    /// Open streams allowed per user.
    pub max_per_user: usize,
    /// Open streams allowed per organization.
    pub max_per_organization: usize,
    /// Open streams allowed per API instance.
    pub max_per_instance: usize,
    /// The `Retry-After` of a refused connect.
    pub retry_after: Duration,
}

impl LiveSettings {
    pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(200);
    pub const DEFAULT_KEEP_ALIVE: Duration = Duration::from_secs(15);
    pub const DEFAULT_STREAM_LIFETIME: Duration = Duration::from_secs(15 * 60);
    pub const DEFAULT_CHECK_INTERVAL: Duration = Duration::from_secs(30);
    pub const DEFAULT_DELAYED_THRESHOLD: Duration = Duration::from_secs(3);
    pub const DEFAULT_MAX_PER_SESSION: usize = 5;
    pub const DEFAULT_MAX_PER_USER: usize = 10;
    pub const DEFAULT_MAX_PER_ORGANIZATION: usize = 500;
    pub const DEFAULT_MAX_PER_INSTANCE: usize = 5000;
    pub const DEFAULT_RETRY_AFTER: Duration = Duration::from_secs(10);

    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let millis = |name: &'static str, default: Duration| -> Result<Duration, ConfigError> {
            let value: u64 = parse_setting(&lookup, name, default.as_millis() as u64)?;
            if value == 0 {
                return Err(ConfigError::Invalid { name });
            }
            Ok(Duration::from_millis(value))
        };
        let count = |name: &'static str, default: usize| -> Result<usize, ConfigError> {
            let value: u64 = parse_setting(&lookup, name, default as u64)?;
            usize::try_from(value)
                .ok()
                .filter(|value| *value > 0)
                .ok_or(ConfigError::Invalid { name })
        };
        Ok(Self {
            poll_interval: millis("VEYTOR_PIPELINE_LIVE_POLL_MS", Self::DEFAULT_POLL_INTERVAL)?,
            keep_alive: millis(
                "VEYTOR_PIPELINE_LIVE_KEEP_ALIVE_MS",
                Self::DEFAULT_KEEP_ALIVE,
            )?,
            stream_lifetime: millis(
                "VEYTOR_PIPELINE_LIVE_STREAM_LIFETIME_MS",
                Self::DEFAULT_STREAM_LIFETIME,
            )?,
            check_interval: millis(
                "VEYTOR_PIPELINE_LIVE_CHECK_INTERVAL_MS",
                Self::DEFAULT_CHECK_INTERVAL,
            )?,
            delayed_threshold: millis(
                "VEYTOR_PIPELINE_LIVE_DELAYED_MS",
                Self::DEFAULT_DELAYED_THRESHOLD,
            )?,
            max_per_session: count(
                "VEYTOR_PIPELINE_LIVE_MAX_STREAMS_PER_SESSION",
                Self::DEFAULT_MAX_PER_SESSION,
            )?,
            max_per_user: count(
                "VEYTOR_PIPELINE_LIVE_MAX_STREAMS_PER_USER",
                Self::DEFAULT_MAX_PER_USER,
            )?,
            max_per_organization: count(
                "VEYTOR_PIPELINE_LIVE_MAX_STREAMS_PER_ORGANIZATION",
                Self::DEFAULT_MAX_PER_ORGANIZATION,
            )?,
            max_per_instance: count(
                "VEYTOR_PIPELINE_LIVE_MAX_STREAMS_PER_INSTANCE",
                Self::DEFAULT_MAX_PER_INSTANCE,
            )?,
            retry_after: millis(
                "VEYTOR_PIPELINE_LIVE_RETRY_AFTER_MS",
                Self::DEFAULT_RETRY_AFTER,
            )?,
        })
    }

    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(env_lookup)
    }
}

impl Default for LiveSettings {
    fn default() -> Self {
        Self {
            poll_interval: Self::DEFAULT_POLL_INTERVAL,
            keep_alive: Self::DEFAULT_KEEP_ALIVE,
            stream_lifetime: Self::DEFAULT_STREAM_LIFETIME,
            check_interval: Self::DEFAULT_CHECK_INTERVAL,
            delayed_threshold: Self::DEFAULT_DELAYED_THRESHOLD,
            max_per_session: Self::DEFAULT_MAX_PER_SESSION,
            max_per_user: Self::DEFAULT_MAX_PER_USER,
            max_per_organization: Self::DEFAULT_MAX_PER_ORGANIZATION,
            max_per_instance: Self::DEFAULT_MAX_PER_INSTANCE,
            retry_after: Self::DEFAULT_RETRY_AFTER,
        }
    }
}

fn parse_setting<T: std::str::FromStr>(
    lookup: &impl Fn(&str) -> Option<String>,
    name: &'static str,
    default: T,
) -> Result<T, ConfigError> {
    match lookup_var(lookup, name) {
        None => Ok(default),
        Some(raw) => raw
            .trim()
            .parse()
            .map_err(|_| ConfigError::Invalid { name }),
    }
}

const POLL: &str = "
WITH snap AS (
    SELECT pg_snapshot_xmin(pg_current_snapshot())::text::bigint AS horizon,
           (SELECT frontier FROM pipeline_event_frontier) AS frontier,
           (SELECT extract(epoch FROM clock_timestamp() - min(created_at))::float8
              FROM pipeline_events
             WHERE tx_id >= pg_snapshot_xmin(pg_current_snapshot())::text::bigint) AS oldest_pending_secs
)
SELECT e.tx_id, e.id, e.organization_id, e.job_id, e.kind, e.stage_ids, e.application_ids,
       (extract(epoch FROM e.created_at) * 1000000)::bigint AS created_at, snap.horizon, snap.frontier, snap.oldest_pending_secs
FROM snap
LEFT JOIN LATERAL (
    SELECT tx_id, id, organization_id, job_id, kind, stage_ids, application_ids, created_at
    FROM pipeline_events
    WHERE tx_id < snap.horizon AND (tx_id, id) > ($1, $2)
    ORDER BY tx_id, id
    LIMIT $3
) e ON true
ORDER BY e.tx_id, e.id";

#[derive(sqlx::FromRow)]
struct PollRow {
    tx_id: Option<i64>,
    id: Option<i64>,
    organization_id: Option<Uuid>,
    job_id: Option<Uuid>,
    kind: Option<String>,
    stage_ids: Option<Vec<Uuid>>,
    application_ids: Option<Vec<Uuid>>,
    created_at: Option<i64>,
    horizon: i64,
    frontier: i64,
    oldest_pending_secs: Option<f64>,
}

/// The poll of one API instance (ADR 0009 §2): one statement in a system
/// transaction, reading IDs and kinds only.
pub async fn poll_after(pool: &PgPool, after: Position) -> Result<Poll, DbError> {
    let mut tx = SystemTx::begin_read_committed(pool).await?;
    sqlx::query("SET LOCAL statement_timeout = '5s'")
        .execute(tx.conn())
        .await?;
    let rows: Vec<PollRow> = sqlx::query_as(POLL)
        .bind(after.tx_id)
        .bind(after.id)
        .bind(POLL_LIMIT as i64)
        .fetch_all(tx.conn())
        .await?;
    tx.commit().await?;
    decode_rows(rows)
}

fn decode_rows(rows: Vec<PollRow>) -> Result<Poll, DbError> {
    let mut poll = Poll::default();
    for row in rows {
        poll.horizon = row.horizon;
        poll.frontier = row.frontier;
        poll.oldest_pending_secs = row.oldest_pending_secs;
        let (Some(tx_id), Some(id), Some(organization_id), Some(job_id), Some(kind)) =
            (row.tx_id, row.id, row.organization_id, row.job_id, row.kind)
        else {
            continue;
        };
        let Some(kind) = EventKind::parse(&kind) else {
            return Err(DbError::Query("unknown pipeline event kind".into()));
        };
        poll.events.push(PolledEvent {
            position: Position { tx_id, id },
            organization_id: OrganizationId::from_uuid(organization_id),
            job_id: JobId::from_uuid(job_id),
            kind,
            stage_ids: row.stage_ids.unwrap_or_default(),
            application_ids: row.application_ids.unwrap_or_default(),
            created_at: Timestamp::from_microsecond(row.created_at.unwrap_or_default())
                .map_err(|_| DbError::Query("pipeline event time out of range".into()))?,
        });
    }
    Ok(poll)
}

/// A replay read: one job's rows after the position up to and including the
/// delivered position, and the stored frontier from the same snapshot.
#[derive(Debug, Clone, Default)]
pub struct Replay {
    pub events: Vec<PolledEvent>,
    pub frontier: i64,
    /// The requested position is above every transaction of this server: another one issued it.
    pub foreign_position: bool,
}

// A quiet job may have lost every row to the sweep. Keep the singleton
// frontier on the left so this snapshot still returns it in that case.
const REPLAY: &str = "
SELECT e.tx_id, e.id, e.organization_id, e.job_id, e.kind, e.stage_ids, e.application_ids,
       (extract(epoch FROM e.created_at) * 1000000)::bigint AS created_at,
       f.frontier, pg_snapshot_xmax(pg_current_snapshot())::text::bigint AS horizon, NULL::float8 AS oldest_pending_secs
FROM pipeline_event_frontier f
LEFT JOIN LATERAL (
    SELECT tx_id, id, organization_id, job_id, kind, stage_ids, application_ids, created_at
    FROM pipeline_events
    WHERE organization_id = $1 AND job_id = $2
      AND (tx_id, id) > ($3, $4) AND (tx_id, id) <= ($5, $6)
    ORDER BY tx_id, id
    LIMIT $7
) e ON true
ORDER BY e.tx_id, e.id";

/// Replays one job's events after `after` up to `through` (the delivered
/// position), at most `limit` rows, with the sweep frontier of the same
/// snapshot.
pub async fn replay(
    pool: &PgPool,
    organization: OrganizationId,
    job: JobId,
    after: Position,
    through: Position,
    limit: usize,
) -> Result<Replay, DbError> {
    let mut tx = SystemTx::begin_read_committed(pool).await?;
    let rows = sqlx::query_as(REPLAY)
        .bind(organization.as_uuid())
        .bind(job.as_uuid())
        .bind(after.tx_id)
        .bind(after.id)
        .bind(through.tx_id)
        .bind(through.id)
        .bind(limit as i64)
        .fetch_all(tx.conn())
        .await?;
    tx.commit().await?;
    let poll = decode_rows(rows)?;
    Ok(Replay {
        frontier: poll.frontier,
        // A replay reads the snapshot's `xmax` in the place of the horizon. A board read's
        // position can equal it on an idle server, so only a higher one is foreign.
        foreign_position: after.tx_id > poll.horizon,
        events: poll.events,
    })
}

/// The horizon, read as the first statement of the board read (ADR 0009 §2), so
/// every later statement of that read shows every event below it.
pub async fn read_horizon(tx: &mut TenantTx) -> Result<i64, DbError> {
    let (horizon,): (i64,) =
        sqlx::query_as("SELECT pg_snapshot_xmin(pg_current_snapshot())::text::bigint")
            .fetch_one(tx.conn())
            .await?;
    Ok(horizon)
}

/// The stored sweep frontier.
pub async fn read_frontier(pool: &PgPool) -> Result<i64, DbError> {
    let mut tx = SystemTx::begin_read_committed(pool).await?;
    let (frontier,): (i64,) = sqlx::query_as("SELECT frontier FROM pipeline_event_frontier")
        .fetch_one(tx.conn())
        .await?;
    tx.commit().await?;
    Ok(frontier)
}

/// Drops the positions that another PostgreSQL server wrote: after a restore into a new server,
/// the stored transaction numbers can be ahead of its own. A row that a snapshot sees was written
/// by a transaction below the snapshot's `xmax`, so an event or sample at or above it is foreign,
/// and so is a frontier there, which goes back to 0 (ADR 0009 §2).
pub async fn reset_foreign_positions(pool: &PgPool) -> Result<(), DbError> {
    let mut tx = SystemTx::begin_read_committed(pool).await?;
    let events = sqlx::query(
        "DELETE FROM pipeline_events
         WHERE tx_id >= pg_snapshot_xmax(pg_current_snapshot())::text::bigint",
    )
    .execute(tx.conn())
    .await?
    .rows_affected();
    let samples = sqlx::query(
        "DELETE FROM pipeline_event_horizons
         WHERE horizon >= pg_snapshot_xmax(pg_current_snapshot())::text::bigint",
    )
    .execute(tx.conn())
    .await?
    .rows_affected();
    let frontiers = sqlx::query(
        "UPDATE pipeline_event_frontier SET frontier = 0
         WHERE frontier >= pg_snapshot_xmax(pg_current_snapshot())::text::bigint",
    )
    .execute(tx.conn())
    .await?
    .rows_affected();
    tx.commit().await?;
    if events + samples + frontiers > 0 {
        tracing::warn!(
            events,
            samples,
            frontiers,
            "dropped live board positions written by another PostgreSQL server"
        );
    }
    Ok(())
}

/// How long a row must have been readable before the sweep may delete it.
pub const RETENTION: Duration = Duration::from_secs(15 * 60);
/// How long horizon samples are kept.
const SAMPLE_WINDOW: Duration = Duration::from_secs(60 * 60);
const SWEEP_BATCH: i64 = 1000;

/// One pass of `pipeline.events_sweep` (ADR 0009 §2): samples the horizon,
/// advances the stored frontier (committed before any delete), then deletes
/// rows below it in batches. Returns how many rows were deleted.
pub async fn sweep(pool: &PgPool) -> Result<u64, DbError> {
    reset_foreign_positions(pool).await?;
    let mut tx = SystemTx::begin(pool).await?;
    sqlx::query(
        "INSERT INTO pipeline_event_horizons (sampled_at, horizon)
         SELECT clock_timestamp(), pg_snapshot_xmin(pg_current_snapshot())::text::bigint",
    )
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "DELETE FROM pipeline_event_horizons WHERE sampled_at < clock_timestamp() - $1::text::interval",
    )
    .bind(interval(SAMPLE_WINDOW))
    .execute(tx.conn())
    .await?;
    tx.commit().await?;

    let mut tx = SystemTx::begin(pool).await?;
    let candidate: Option<i64> = sqlx::query_scalar(
        "SELECT horizon FROM pipeline_event_horizons
         WHERE sampled_at <= clock_timestamp() - $1::text::interval
         ORDER BY sampled_at DESC LIMIT 1",
    )
    .bind(interval(RETENTION))
    .fetch_optional(tx.conn())
    .await?;
    // The frontier is committed on its own before the delete it announces.
    if let Some(candidate) = candidate {
        sqlx::query("UPDATE pipeline_event_frontier SET frontier = GREATEST(frontier, $1)")
            .bind(candidate)
            .execute(tx.conn())
            .await?;
    }
    tx.commit().await?;

    let mut deleted = 0u64;
    loop {
        let mut tx = SystemTx::begin(pool).await?;
        let rows = sqlx::query(
            "DELETE FROM pipeline_events WHERE id IN (
                 SELECT id FROM pipeline_events e
                 WHERE e.tx_id < (SELECT frontier FROM pipeline_event_frontier)
                 ORDER BY e.tx_id, e.id
                 LIMIT $1
             )",
        )
        .bind(SWEEP_BATCH)
        .execute(tx.conn())
        .await?
        .rows_affected();
        tx.commit().await?;
        deleted += rows;
        if rows < SWEEP_BATCH as u64 {
            return Ok(deleted);
        }
    }
}

fn interval(duration: Duration) -> String {
    format!("{} seconds", duration.as_secs())
}

/// The sealed, opaque cursor of ADR 0009 §5, sealed by [`Sealer`].
///
/// Associated data binds each cursor to its organization and job.
pub struct CursorKeys {
    sealer: Sealer,
}

/// The required setting that holds the cursor key.
pub const CURSOR_KEY_VARIABLE: &str = "PIPELINE_CURSOR_KEY";
/// The key that only opens, during a rotation.
pub const PREVIOUS_CURSOR_KEY_VARIABLE: &str = "PIPELINE_CURSOR_PREVIOUS_KEY";

const CURSOR_FORMAT: u8 = 2;

impl CursorKeys {
    /// Reads `PIPELINE_CURSOR_KEY` (required) and the optional previous key of a
    /// rotation from any variable source.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let current = lookup_var(&lookup, CURSOR_KEY_VARIABLE).ok_or(ConfigError::Missing {
            name: CURSOR_KEY_VARIABLE,
        })?;
        let previous = lookup_var(&lookup, PREVIOUS_CURSOR_KEY_VARIABLE);
        Self::parse(&current, previous.as_deref())
    }

    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(env_lookup)
    }

    /// Parses base64url (no padding) 32-byte keys. The error never contains a
    /// value.
    pub fn parse(current: &str, previous: Option<&str>) -> Result<Self, ConfigError> {
        let decode = |raw: &str, name| {
            URL_SAFE_NO_PAD
                .decode(raw.trim())
                .ok()
                .and_then(|bytes| <[u8; KEY_BYTES]>::try_from(bytes).ok())
                .ok_or(ConfigError::Invalid { name })
        };
        let current = decode(current, CURSOR_KEY_VARIABLE)?;
        let previous = previous
            .map(|raw| decode(raw, PREVIOUS_CURSOR_KEY_VARIABLE))
            .transpose()?;
        Ok(Self {
            sealer: Sealer::new(&current, previous.as_ref()),
        })
    }

    /// A fixed key for tests. Never use outside tests.
    pub fn for_tests(fill: u8) -> Self {
        Self {
            sealer: Sealer::new(&[fill; KEY_BYTES], None),
        }
    }

    fn aad(organization: OrganizationId, job: JobId) -> [u8; 33] {
        let mut aad = [0u8; 33];
        aad[0] = CURSOR_FORMAT;
        aad[1..17].copy_from_slice(organization.as_uuid().as_bytes());
        aad[17..].copy_from_slice(job.as_uuid().as_bytes());
        aad
    }

    /// Seals a position for one board. Two sealings of one position differ.
    pub fn seal(&self, organization: OrganizationId, job: JobId, position: Position) -> String {
        let mut plaintext = [0u8; 16];
        plaintext[..8].copy_from_slice(&position.tx_id.to_be_bytes());
        plaintext[8..].copy_from_slice(&position.id.to_be_bytes());
        self.seal_opaque(&Self::aad(organization, job), &plaintext)
    }

    /// Seals `plaintext` for another surface's cursor, bound to `context`, which names that
    /// surface and its scope and so never equals a board's.
    pub fn seal_opaque(&self, context: &[u8], plaintext: &[u8]) -> String {
        self.sealer
            .seal(plaintext, context)
            .expect("secure randomness required for cursor sealing")
    }

    /// Opens a value [`Self::seal_opaque`] sealed for exactly `context`.
    pub fn open_opaque(&self, context: &[u8], cursor: &str) -> Option<Vec<u8>> {
        self.sealer.open(cursor, context)
    }

    /// Opens a cursor for exactly this board. `None` for a value of another
    /// board, an altered or malformed one, or one sealed with an unknown key.
    pub fn open(&self, organization: OrganizationId, job: JobId, cursor: &str) -> Option<Position> {
        let plaintext = self.open_opaque(&Self::aad(organization, job), cursor)?;
        let plaintext: [u8; 16] = plaintext.try_into().ok()?;
        let tx_id = i64::from_be_bytes(plaintext[..8].try_into().ok()?);
        let id = i64::from_be_bytes(plaintext[8..].try_into().ok()?);
        Some(Position { tx_id, id })
    }
}

#[cfg(test)]
mod tests {
    use chacha20poly1305::aead::{Aead, Payload};
    use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce};

    use super::*;

    fn org() -> OrganizationId {
        OrganizationId::from_uuid(Uuid::from_u128(1))
    }

    fn job() -> JobId {
        JobId::from_uuid(Uuid::from_u128(2))
    }

    #[test]
    fn every_kind_round_trips_through_its_name() {
        for kind in EventKind::ALL {
            assert_eq!(EventKind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(EventKind::parse("names_and_emails"), None);
    }

    #[test]
    fn a_cursor_opens_only_on_the_board_it_was_issued_for() {
        let keys = CursorKeys::for_tests(7);
        let position = Position { tx_id: 42, id: 9 };
        let cursor = keys.seal(org(), job(), position);
        let wire = URL_SAFE_NO_PAD.decode(&cursor).unwrap();
        assert_eq!(wire.len(), 24 + 16 + 16);
        let cipher = XChaCha20Poly1305::new(&[7; 32].into());
        let decoded = cipher
            .decrypt(
                XNonce::from_slice(&wire[..24]),
                Payload {
                    msg: &wire[24..],
                    aad: &CursorKeys::aad(org(), job()),
                },
            )
            .unwrap();
        assert_eq!(
            decoded,
            [42_i64.to_be_bytes(), 9_i64.to_be_bytes()].concat()
        );
        assert_eq!(keys.open(org(), job(), &cursor), Some(position));
        let other_job = JobId::from_uuid(Uuid::from_u128(3));
        assert_eq!(keys.open(org(), other_job, &cursor), None);
        let other_org = OrganizationId::from_uuid(Uuid::from_u128(4));
        assert_eq!(keys.open(other_org, job(), &cursor), None);
    }

    #[test]
    fn two_sealings_of_one_position_differ_and_an_altered_one_does_not_open() {
        let keys = CursorKeys::for_tests(7);
        let position = Position { tx_id: 42, id: 9 };
        let first = keys.seal(org(), job(), position);
        let second = keys.seal(org(), job(), position);
        assert_ne!(first, second);
        let mut altered: Vec<char> = first.chars().collect();
        let index = altered.len() / 2;
        altered[index] = if altered[index] == 'A' { 'B' } else { 'A' };
        assert_eq!(
            keys.open(org(), job(), &altered.into_iter().collect::<String>()),
            None
        );
        assert_eq!(keys.open(org(), job(), "not-a-cursor"), None);
    }

    #[test]
    fn the_previous_key_opens_during_a_rotation_but_never_seals() {
        let old = CursorKeys::for_tests(9);
        let cursor = old.seal(org(), job(), Position { tx_id: 1, id: 2 });
        let old_key = URL_SAFE_NO_PAD.encode([9u8; 32]);
        let new_key = URL_SAFE_NO_PAD.encode([7u8; 32]);
        let rotated = CursorKeys::parse(&new_key, Some(&old_key)).unwrap();
        assert!(rotated.open(org(), job(), &cursor).is_some());
        let fresh = rotated.seal(org(), job(), Position { tx_id: 3, id: 4 });
        assert_eq!(old.open(org(), job(), &fresh), None);
        assert!(rotated.open(org(), job(), &fresh).is_some());
    }

    #[test]
    fn a_board_cursor_sealed_by_an_earlier_release_still_opens() {
        const SEALED: &str =
            "HwdooDwE3NH4CUdc65s_nBGan6wYAiDSKWOHyfHFH1UKbHv8wDs8vX8H0S0NqGqzQ8at377bL3g";
        assert_eq!(
            CursorKeys::for_tests(0x42).open(org(), job(), SEALED),
            Some(Position { tx_id: 42, id: 9 })
        );
    }

    #[test]
    fn a_cursor_does_not_contain_the_raw_position() {
        let keys = CursorKeys::for_tests(7);
        let cursor = keys.seal(org(), job(), Position { tx_id: 42, id: 9 });
        let wire = URL_SAFE_NO_PAD.decode(&cursor).unwrap();
        assert!(!wire.windows(8).any(|window| window == 42i64.to_be_bytes()));
        assert!(!wire.windows(8).any(|window| window == 9i64.to_be_bytes()));
    }

    #[test]
    fn a_missing_or_malformed_key_is_refused_without_its_value() {
        assert!(matches!(
            CursorKeys::from_lookup(|_| None),
            Err(ConfigError::Missing {
                name: CURSOR_KEY_VARIABLE
            })
        ));
        assert!(matches!(
            CursorKeys::from_lookup(|_| Some("short".to_owned())),
            Err(ConfigError::Invalid {
                name: CURSOR_KEY_VARIABLE
            })
        ));
    }
}
