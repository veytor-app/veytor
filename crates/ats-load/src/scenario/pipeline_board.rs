//! The pipeline board scenario (spec §7.9): 120,000 applications in the large job, 50 other jobs of
//! 1,000. The budgets judge 50 people at work who read the board and move cards, each with one
//! request every 10 seconds; 50 sessions without a pause follow.
//!
//! The scenario, its partition rule, and its choices are in `scenarios/pipeline-board/README.md`.

use std::collections::{BTreeMap, HashSet};
use std::time::Duration;
use tokio::time::Instant;

use ats_core::auth::api_keys::ApiKeyToken;
use ats_core::pipeline::counts;
use ats_core::repo::applications::BOARD_FILTERED_SQL;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::paced;
use crate::report::{HeapFetches, OperationSpec, Tally};
use crate::rng::SeededRng;

pub const NAME: &str = "pipeline-board";
pub const SEED_SQL: &str = include_str!("../../scenarios/pipeline-board/seed.sql");
pub const BUDGETS_JSON: &str = include_str!("../../scenarios/pipeline-board/budgets.json");
pub const DEFAULT_SESSIONS: usize = 50;
/// A fixed number of operations, never a fixed time (spec §7.9).
pub const DEFAULT_OPERATIONS: u64 = 20_000;

/// The sessions' partition count: the session `s` moves the applications of the large job whose
/// row index `i` has `i % 50 = s`. The count is the one of the spec, whatever the session count.
const PARTITIONS: usize = 50;
/// The stage keys of every job, in the order of the default positions.
const STAGE_KEYS: [&str; 6] = [
    "applied",
    "screening",
    "interview",
    "offer",
    "hired",
    "rejected",
];
/// The first four stages are active; moves go only between them.
const ACTIVE_STAGES: usize = 4;
const PAGE_LIMIT: u16 = 50;
const BULK_SIZE: usize = 100;
/// A cursor for every this many cards of a column of the large job, and of an other job.
const LARGE_CURSOR_EVERY: i64 = 250;
const SMALL_CURSOR_EVERY: i64 = 50;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

pub const OPERATIONS: [OperationSpec; 7] = [
    OperationSpec {
        name: "board_load",
        method: "GET",
        route: "/v1/business-units/{business_unit_id}/jobs/{job_id}/pipeline",
    },
    OperationSpec {
        name: "column_page",
        method: "GET",
        route: "/v1/business-units/{business_unit_id}/jobs/{job_id}/applications",
    },
    OperationSpec {
        name: "filtered_board",
        method: "GET",
        route: "/v1/business-units/{business_unit_id}/jobs/{job_id}/pipeline#filtered",
    },
    OperationSpec {
        name: "filtered_column",
        method: "GET",
        route: "/v1/business-units/{business_unit_id}/jobs/{job_id}/applications#filtered",
    },
    OperationSpec {
        name: "live_delivery",
        method: "SSE",
        route: "applications_moved",
    },
    OperationSpec {
        name: "single_move",
        method: "POST",
        route: "/v1/business-units/{business_unit_id}/applications/{application_id}/move-stage",
    },
    OperationSpec {
        name: "bulk_move",
        method: "POST",
        route: "/v1/business-units/{business_unit_id}/jobs/{job_id}/applications/move-stage",
    },
];

/// One job of the dataset and where a column read can start.
#[derive(Debug, Clone)]
pub struct Job {
    pub id: Uuid,
    /// The stage IDs in [`STAGE_KEYS`] order.
    pub stages: [Uuid; 6],
    /// Per stage, the cursors that start a page at a depth of every few hundred cards.
    pub cursors: [Vec<String>; 6],
}

/// What the sessions need to know of the seeded rows.
#[derive(Debug, Clone)]
pub struct Dataset {
    pub organization: Uuid,
    pub unit: Uuid,
    /// The large job.
    pub large: Job,
    pub others: Vec<Job>,
    /// The applications of the large job in row-index order.
    pub large_applications: Vec<Card>,
}

/// An application as a session last saw it, which is what its next move names.
#[derive(Debug, Clone, Copy)]
pub struct Card {
    pub application: Uuid,
    pub stage: usize,
    pub revision: i64,
}

/// The body of a single move. The server refuses a move that names another revision.
pub fn move_body(stages: &[Uuid; 6], card: Card, to: usize) -> String {
    format!(
        r#"{{"from_stage_id":"{}","to_stage_id":"{}","expected_revision":{}}}"#,
        stages[card.stage], stages[to], card.revision
    )
}

/// The body of a bulk move of `cards` to the stage `to`.
pub fn bulk_move_body(stages: &[Uuid; 6], cards: &[Card], to: usize) -> String {
    let items: Vec<String> = cards
        .iter()
        .map(|card| {
            format!(
                r#"{{"application_id":"{}","from_stage_id":"{}","expected_revision":{}}}"#,
                card.application, stages[card.stage], card.revision
            )
        })
        .collect();
    format!(
        r#"{{"to_stage_id":"{}","items":[{}]}}"#,
        stages[to],
        items.join(",")
    )
}

/// The cursor a column page reads after: base64url of the `stage_entered_at` in microseconds
/// (big-endian) and the application ID, and nothing else (spec §7.9, rule 1).
pub fn cursor(entered_at_micros: i64, application: Uuid) -> String {
    let mut bytes = [0u8; 24];
    bytes[..8].copy_from_slice(&entered_at_micros.to_be_bytes());
    bytes[8..].copy_from_slice(application.as_bytes());
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Seeds the dataset, then vacuums so the count starts as an index-only scan. The connection
/// carries `talvoro.system_access`, as the migrations do, because every table forces row-level
/// security.
pub async fn seed(connection: &mut PgConnection) -> Result<(), String> {
    system_access(connection).await?;
    let seeded: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM organizations WHERE slug = 'ats-load-volume')",
    )
    .fetch_one(&mut *connection)
    .await
    .map_err(describe)?;
    if seeded {
        return Err("the database is already seeded; use a new database for every run".to_owned());
    }
    sqlx::raw_sql(SEED_SQL)
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("the seed failed: {}", describe(error)))?;
    for table in [
        "applications",
        "candidates",
        "pipeline_stages",
        "pipeline_stage_count_entries",
        "jobs",
    ] {
        sqlx::raw_sql(&format!("VACUUM (ANALYZE) {table}"))
            .execute(&mut *connection)
            .await
            .map_err(describe)?;
    }
    Ok(())
}

/// Stores the run's key: an administrator of the organization, which every route of the scenario
/// accepts as a Bearer key. Only its hash is stored.
pub async fn issue_key(connection: &mut PgConnection, key: &ApiKeyToken) -> Result<(), String> {
    system_access(connection).await?;
    sqlx::query(
        "INSERT INTO api_keys (id, organization_id, key_id, secret_hash, name, grant_role,
                               business_unit_id, created_by, created_at)
         SELECT $1, o.id, $2, $3, 'volume run', 'admin', NULL, u.id, now()
         FROM organizations o JOIN users u ON u.organization_id = o.id
         WHERE o.slug = 'ats-load-volume'",
    )
    .bind(Uuid::new_v4())
    .bind(key.key_id())
    .bind(key.secret_hash().to_vec())
    .execute(&mut *connection)
    .await
    .map_err(|error| format!("cannot store the key: {}", describe(error)))?;
    Ok(())
}

async fn system_access(connection: &mut PgConnection) -> Result<(), String> {
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', false)")
        .execute(&mut *connection)
        .await
        .map_err(describe)?;
    Ok(())
}

fn describe(error: sqlx::Error) -> String {
    error.to_string()
}

impl Dataset {
    pub async fn load(connection: &mut PgConnection) -> Result<Self, String> {
        system_access(connection).await?;
        let (organization, unit): (Uuid, Uuid) = sqlx::query_as(
            "SELECT o.id, b.id FROM organizations o JOIN business_units b ON b.organization_id = o.id
             WHERE o.slug = 'ats-load-volume'",
        )
        .fetch_one(&mut *connection)
        .await
        .map_err(describe)?;
        let jobs: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT id, title FROM jobs WHERE organization_id = $1
             ORDER BY (title = 'Volume large job') DESC, title",
        )
        .bind(organization)
        .fetch_all(&mut *connection)
        .await
        .map_err(describe)?;
        if jobs.len() != 51 || jobs[0].1 != "Volume large job" {
            return Err(format!("the seed holds {} jobs, not 51", jobs.len()));
        }
        let stages: Vec<(Uuid, String, Uuid)> = sqlx::query_as(
            "SELECT job_id, default_key, id FROM pipeline_stages WHERE organization_id = $1",
        )
        .bind(organization)
        .fetch_all(&mut *connection)
        .await
        .map_err(describe)?;
        let large_id = jobs[0].0;
        // The cursors: every Nth card of every column, by its position in the column's order.
        let positions: Vec<(Uuid, Uuid, i64, Uuid)> = sqlx::query_as(
            "SELECT job_id, current_stage_id, micros, id FROM (
                 SELECT job_id, current_stage_id, id,
                        (extract(epoch FROM stage_entered_at) * 1000000)::bigint AS micros,
                        row_number() OVER (PARTITION BY job_id, current_stage_id
                                           ORDER BY stage_entered_at, id) AS position
                 FROM applications WHERE organization_id = $1
             ) numbered
             WHERE position % (CASE WHEN job_id = $2 THEN $3 ELSE $4 END) = 0",
        )
        .bind(organization)
        .bind(large_id)
        .bind(LARGE_CURSOR_EVERY)
        .bind(SMALL_CURSOR_EVERY)
        .fetch_all(&mut *connection)
        .await
        .map_err(describe)?;
        let mut built = Vec::new();
        for (id, _) in &jobs {
            let mut ids = [Uuid::nil(); 6];
            for (key_index, key) in STAGE_KEYS.iter().enumerate() {
                ids[key_index] = stages
                    .iter()
                    .find(|(job, stage_key, _)| job == id && stage_key == key)
                    .map(|(_, _, stage)| *stage)
                    .ok_or_else(|| format!("a job has no {key} stage"))?;
            }
            let mut cursors: [Vec<String>; 6] = Default::default();
            for (job, stage, micros, application) in &positions {
                if job == id
                    && let Some(index) = ids.iter().position(|candidate| candidate == stage)
                {
                    cursors[index].push(cursor(*micros, *application));
                }
            }
            built.push(Job {
                id: *id,
                stages: ids,
                cursors,
            });
        }
        let large = built.remove(0);
        // Row index = position in `created_at` order (the seed's contract).
        let rows: Vec<(Uuid, Uuid, i64)> = sqlx::query_as(
            "SELECT id, current_stage_id, revision FROM applications WHERE job_id = $1 ORDER BY created_at, id",
        )
        .bind(large.id)
        .fetch_all(&mut *connection)
        .await
        .map_err(describe)?;
        if rows.len() != 120_000 {
            return Err(format!(
                "the large job holds {} applications, not 120000",
                rows.len()
            ));
        }
        let large_applications = rows
            .into_iter()
            .map(|(application, stage, revision)| {
                let index = large
                    .stages
                    .iter()
                    .position(|candidate| *candidate == stage);
                index
                    .map(|stage| Card {
                        application,
                        stage,
                        revision,
                    })
                    .ok_or("an application is in an unknown stage")
            })
            .collect::<Result<_, _>>()?;
        Ok(Self {
            organization,
            unit,
            large,
            others: built,
            large_applications,
        })
    }

    /// The applications session `session` may move: the large job's rows with `i % 50 = session`
    /// that are in an active stage.
    pub fn owned_by(&self, session: usize) -> Vec<Card> {
        self.large_applications
            .iter()
            .enumerate()
            .filter(|(row, card)| {
                row % PARTITIONS == session % PARTITIONS && card.stage < ACTIVE_STAGES
            })
            .map(|(_, card)| *card)
            .collect()
    }
}

/// Runs `operations` operations over `sessions` concurrent closed loops with no think time, and
/// returns what the sessions saw. The split is exact: session `s` runs `operations / sessions`
/// operations, plus one for each of the first `operations % sessions` sessions. With `pace`, each
/// session is a person of the paced mode, whose pass started at that instant.
pub async fn drive(
    dataset: &Dataset,
    base_url: &str,
    key: &str,
    sessions: usize,
    operations: u64,
    seed: u64,
    pace: Option<Instant>,
) -> Result<Tally, String> {
    let client = reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .pool_max_idle_per_host(sessions)
        .build()
        .map_err(|error| format!("cannot build the HTTP client: {error}"))?;
    let dataset = std::sync::Arc::new(dataset.clone());
    let mut handles = Vec::new();
    for index in 0..sessions {
        let share =
            operations / sessions as u64 + u64::from((index as u64) < operations % sessions as u64);
        let mut session = Session {
            reads: index,
            rng: SeededRng::for_session(seed, index as u64),
            client: client.clone(),
            base: format!("{base_url}/v1/business-units/{}", dataset.unit),
            key: key.to_owned(),
            owned: dataset.owned_by(index),
            dataset: std::sync::Arc::clone(&dataset),
            tally: Tally::default(),
            planned: None,
        };
        handles.push(tokio::spawn(async move {
            for turn in 0..share {
                if let Some(start) = pace {
                    session.planned = Some(paced::wait(start, index, turn).await);
                }
                session.step().await;
            }
            session.tally
        }));
    }
    let mut total = Tally::default();
    for handle in handles {
        total.merge(
            handle
                .await
                .map_err(|error| format!("a session panicked: {error}"))?,
        );
    }
    Ok(total)
}

struct Session {
    reads: usize,
    rng: SeededRng,
    client: reqwest::Client,
    base: String,
    key: String,
    dataset: std::sync::Arc<Dataset>,
    /// The applications this session moves, as this session left them.
    owned: Vec<Card>,
    tally: Tally,
    /// The planned start of the request underway, in the paced mode.
    planned: Option<Instant>,
}

/// The target stage of one bulk move and the slots of its cards. A drawn target with fewer than
/// [`BULK_SIZE`] of the session's cards outside it gives way to the next active stage: the moves
/// into a stage use those cards up, and drawing from too few would never end.
fn draw_bulk_move(rng: &mut SeededRng, owned: &[Card]) -> (usize, Vec<usize>) {
    let mut to = rng.below(ACTIVE_STAGES);
    while owned.iter().filter(|card| card.stage != to).count() < BULK_SIZE {
        to = (to + 1) % ACTIVE_STAGES;
    }
    let mut chosen = Vec::with_capacity(BULK_SIZE);
    let mut seen = HashSet::new();
    while chosen.len() < BULK_SIZE {
        let slot = rng.below(owned.len());
        if owned[slot].stage != to && seen.insert(slot) {
            chosen.push(slot);
        }
    }
    (to, chosen)
}

/// The operation a draw selects.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Draw {
    BoardLoad { other_job: bool },
    ColumnPage { other_job: bool },
    SingleMove,
    BulkMove,
}

/// 90% reads (board loads and column pages in equal parts, one in ten on another job) and 10%
/// moves (one in ten of them a bulk move).
pub fn draw(rng: &mut SeededRng) -> Draw {
    if rng.below(100) < 90 {
        let other_job = rng.below(10) == 0;
        if rng.below(2) == 0 {
            Draw::BoardLoad { other_job }
        } else {
            Draw::ColumnPage { other_job }
        }
    } else if rng.below(10) == 0 {
        Draw::BulkMove
    } else {
        Draw::SingleMove
    }
}

impl Session {
    async fn step(&mut self) {
        match draw(&mut self.rng) {
            Draw::BoardLoad { other_job } => {
                let job = self.pick_job(other_job).id;
                let url = format!(
                    "{}/jobs/{job}/pipeline?limit_per_stage={PAGE_LIMIT}",
                    self.base
                );
                self.get("board_load", &url).await;
            }
            Draw::ColumnPage { other_job } => {
                let job = self.pick_job(other_job);
                let stage = self.rng.below(STAGE_KEYS.len());
                let cursors = &job.cursors[stage];
                // Depth 0 (no cursor) or one of the seeded depths, in equal parts.
                let depth = self.rng.below(cursors.len() + 1);
                let mut url = format!(
                    "{}/jobs/{}/applications?stage_id={}&limit={PAGE_LIMIT}",
                    self.base, job.id, job.stages[stage]
                );
                if depth > 0 {
                    url.push_str("&cursor=");
                    url.push_str(&cursors[depth - 1]);
                }
                self.get("column_page", &url).await;
            }
            Draw::SingleMove => self.single_move().await,
            Draw::BulkMove => self.bulk_move().await,
        }
    }

    fn pick_job(&mut self, other_job: bool) -> Job {
        if other_job {
            let index = self.rng.below(self.dataset.others.len());
            self.dataset.others[index].clone()
        } else {
            self.dataset.large.clone()
        }
    }

    async fn single_move(&mut self) {
        let slot = self.rng.below(self.owned.len());
        let card = self.owned[slot];
        // One of the three other active stages.
        let mut to = self.rng.below(ACTIVE_STAGES - 1);
        if to >= card.stage {
            to += 1;
        }
        let stages = self.dataset.large.stages;
        let url = format!("{}/applications/{}/move-stage", self.base, card.application);
        let body = move_body(&stages, card, to);
        if self.post("single_move", &url, body).await {
            self.moved(slot, to);
        }
    }

    async fn bulk_move(&mut self) {
        let (to, chosen) = draw_bulk_move(&mut self.rng, &self.owned);
        let stages = self.dataset.large.stages;
        let cards: Vec<Card> = chosen.iter().map(|&slot| self.owned[slot]).collect();
        let url = format!(
            "{}/jobs/{}/applications/move-stage",
            self.base, self.dataset.large.id
        );
        let body = bulk_move_body(&stages, &cards, to);
        if self.post("bulk_move", &url, body).await {
            for slot in chosen {
                self.moved(slot, to);
            }
        }
    }

    /// A committed move advances the application's revision by one.
    fn moved(&mut self, slot: usize, to: usize) {
        self.owned[slot].stage = to;
        self.owned[slot].revision += 1;
    }

    async fn get(&mut self, operation: &'static str, url: &str) -> bool {
        // Keep the seeded mix and depth draws unchanged. Half of the reads
        // remain unfiltered, alternating search and scorecard filters on the rest.
        self.reads += 1;
        let mut request = self.client.get(url).bearer_auth(&self.key);
        let operation = if self.reads.is_multiple_of(2) {
            let filter = if self.reads.is_multiple_of(4) {
                ("q", "jose")
            } else {
                ("scorecards", "none")
            };
            request = request.query(&[filter]);
            if operation == "board_load" {
                "filtered_board"
            } else {
                "filtered_column"
            }
        } else {
            operation
        };
        self.send(operation, request).await
    }

    async fn post(&mut self, operation: &'static str, url: &str, body: String) -> bool {
        let request = self
            .client
            .post(url)
            .bearer_auth(&self.key)
            .header("content-type", "application/json")
            .body(body);
        self.send(operation, request).await
    }

    /// Sends the request and reads the whole response. `true` for the expected `2xx`.
    async fn send(&mut self, operation: &'static str, request: reqwest::RequestBuilder) -> bool {
        *self.tally.requests.entry(operation).or_default() += 1;
        let outcome = match request.send().await {
            Ok(response) => {
                let status = response.status();
                match response.bytes().await {
                    Ok(body) if status.is_success() => {
                        let _ = body;
                        Ok(())
                    }
                    Ok(body) => Err(format!(
                        "{operation}: status {} {}",
                        status.as_u16(),
                        String::from_utf8_lossy(&body[..body.len().min(200)])
                    )),
                    Err(error) => Err(format!(
                        "{operation}: the body failed: {}",
                        error.without_url()
                    )),
                }
            }
            Err(error) => Err(format!("{operation}: {}", error.without_url())),
        };
        match outcome {
            Ok(()) => {
                if let Some(planned) = self.planned {
                    let micros = planned.elapsed().as_micros() as u64;
                    let times = self.tally.planned_us.entry(operation).or_default();
                    times.push(micros);
                }
                true
            }
            Err(sample) => {
                *self.tally.errors.entry(operation).or_default() += 1;
                if self.tally.samples.len() < 10 && !self.tally.samples.contains(&sample) {
                    self.tally.samples.push(sample);
                }
                false
            }
        }
    }
}

/// How many applications have a scorecard counter that differs from a recount of their rows (§5.2).
/// Moves never change a scorecard row, so after any load this is 0.
pub async fn counter_mismatches(connection: &mut PgConnection) -> Result<i64, String> {
    system_access(connection).await?;
    sqlx::query_scalar(
        "SELECT count(*) FROM applications a
         LEFT JOIN (
             SELECT application_id,
                    count(*) FILTER (WHERE status = 'requested') AS requested,
                    count(*) FILTER (WHERE status = 'submitted') AS submitted
             FROM scorecard_submissions GROUP BY application_id
         ) c ON c.application_id = a.id
         WHERE a.scorecards_requested <> coalesce(c.requested, 0)
            OR a.scorecards_submitted <> coalesce(c.submitted, 0)",
    )
    .fetch_one(&mut *connection)
    .await
    .map_err(describe)
}

/// Why the run fails when the stored count of any job and stage differs from a full recount of
/// `applications` (ADR 0008 §6); `None` when every count is exact.
pub async fn stored_count_failure(connection: &mut PgConnection) -> Result<Option<String>, String> {
    system_access(connection).await?;
    let differences: i64 = sqlx::query_scalar(counts::RECOUNT_DIFFERENCES)
        .fetch_one(&mut *connection)
        .await
        .map_err(describe)?;
    Ok((differences != 0).then(|| {
        format!("{differences} job stages have a stored count that differs from a recount")
    }))
}

/// The time bounds of the first check, in microseconds: 1970 to 2100 includes every application.
const EVERY_TIME: (i64, i64) = (0, 4_102_444_800_000_000);

/// The counts of the board that still read an index: the matched count of the large job for time
/// bounds alone and for `scorecards=pending`. Each is the production filtered board, run as
/// `EXPLAIN (ANALYZE)` after the load: its Heap Fetches against the rows it counted.
pub async fn heap_fetches(
    connection: &mut PgConnection,
    dataset: &Dataset,
) -> Result<(Vec<HeapFetches>, Vec<String>), String> {
    system_access(connection).await?;
    sqlx::query("SET max_parallel_workers_per_gather = 0")
        .execute(&mut *connection)
        .await
        .map_err(describe)?;
    let sql = format!("EXPLAIN (ANALYZE, FORMAT JSON) {BOARD_FILTERED_SQL}");
    let (mut checks, mut failures) = (Vec::new(), Vec::new());
    for (count, index, bounds, scorecards) in [
        (
            "time bounds",
            "applications_board_idx",
            Some(EVERY_TIME),
            None,
        ),
        (
            "scorecards=pending",
            "applications_board_requested_idx",
            None,
            Some("pending"),
        ),
    ] {
        let plan: Value = sqlx::query_scalar(&sql)
            .persistent(false)
            .bind(dataset.organization)
            .bind(dataset.unit)
            .bind(dataset.large.id)
            .bind(i64::from(PAGE_LIMIT))
            .bind(bounds.map(|(after, _)| after))
            .bind(bounds.map(|(_, before)| before))
            .bind(scorecards)
            .fetch_one(&mut *connection)
            .await
            .map_err(describe)?;
        match parse_heap_fetches(&plan, index) {
            Ok((rows_counted, heap_fetches)) => checks.push(HeapFetches {
                count,
                rows_counted,
                heap_fetches,
            }),
            // A finding about the product: the run fails and still writes its report.
            Err(failure) => failures.push(failure),
        }
    }
    Ok((checks, failures))
}

/// The rows an `Index Only Scan` of `index` returned over all its loops, and its `Heap Fetches`,
/// from a JSON plan. A plan without that scan is an error: the count must be index-only.
pub fn parse_heap_fetches(plan: &Value, index: &str) -> Result<(u64, u64), String> {
    fn find<'a>(node: &'a Value, index: &str) -> Option<&'a Value> {
        if node["Node Type"] == "Index Only Scan" && node["Index Name"] == index {
            return Some(node);
        }
        node["Plans"]
            .as_array()?
            .iter()
            .find_map(|child| find(child, index))
    }
    let scan = find(&plan[0]["Plan"], index)
        .ok_or_else(|| format!("the count of the board is not an index-only scan of {index}"))?;
    let number = |key: &str| {
        scan[key]
            .as_f64()
            .ok_or_else(|| format!("the plan has no {key}"))
    };
    let rows = number("Actual Rows")? * number("Actual Loops")?;
    Ok((rows as u64, number("Heap Fetches")? as u64))
}

/// Which operations a draw sequence produced, for tests.
pub fn mix(seed: u64, count: usize) -> BTreeMap<&'static str, usize> {
    let mut rng = SeededRng::for_session(seed, 0);
    let mut counts = BTreeMap::new();
    for _ in 0..count {
        let name = match draw(&mut rng) {
            Draw::BoardLoad { .. } => "board_load",
            Draw::ColumnPage { .. } => "column_page",
            Draw::SingleMove => "single_move",
            Draw::BulkMove => "bulk_move",
        };
        *counts.entry(name).or_default() += 1;
    }
    counts
}

#[cfg(test)]
mod tests {
    use ats_core::repo::applications::Cursor;

    use super::*;

    #[test]
    fn every_move_names_the_revision_it_was_drawn_from() {
        let stages: [Uuid; 6] = std::array::from_fn(|index| Uuid::from_u128(index as u128 + 1));
        let card = |stage, revision| Card {
            application: Uuid::from_u128(9),
            stage,
            revision,
        };
        let single: serde_json::Value =
            serde_json::from_str(&move_body(&stages, card(1, 3), 2)).unwrap();
        assert_eq!(single["expected_revision"], 3);
        let bulk: serde_json::Value =
            serde_json::from_str(&bulk_move_body(&stages, &[card(0, 0), card(1, 7)], 2)).unwrap();
        assert_eq!(bulk["items"][0]["expected_revision"], 0);
        assert_eq!(bulk["items"][1]["expected_revision"], 7);
    }

    #[test]
    fn a_cursor_decodes_with_the_api_decoder() {
        let id = Uuid::from_u128(0x1234_5678_9abc_def0_1122_3344_5566_7788);
        let text = cursor(1_767_225_600_000_000, id);
        assert_eq!(text.len(), 32);
        let decoded = Cursor::decode(&text).expect("the API decodes the harness cursor");
        assert_eq!(decoded.entered_at.as_microsecond(), 1_767_225_600_000_000);
        assert_eq!(decoded.application, id);
    }

    #[test]
    fn the_mix_is_ninety_percent_reads_in_equal_parts_and_one_in_ten_moves_is_bulk() {
        let counts = mix(crate::run::Options::DEFAULT_SEED, 100_000);
        let share = |name: &str| counts[name] as f64 / 100_000.0;
        assert!((share("board_load") - 0.45).abs() < 0.01, "{counts:?}");
        assert!((share("column_page") - 0.45).abs() < 0.01, "{counts:?}");
        assert!((share("single_move") - 0.09).abs() < 0.01, "{counts:?}");
        assert!((share("bulk_move") - 0.01).abs() < 0.005, "{counts:?}");
    }

    fn card_in(stage: usize) -> Card {
        Card {
            application: Uuid::nil(),
            stage,
            revision: 0,
        }
    }

    #[test]
    fn every_session_of_the_default_seed_runs_to_the_end() {
        let share = DEFAULT_OPERATIONS / DEFAULT_SESSIONS as u64;
        for session in 0..DEFAULT_SESSIONS {
            let mut rng = SeededRng::for_session(crate::run::Options::DEFAULT_SEED, session as u64);
            // A session's cards of the large job: 80 applied, 2,000 screening, 80 interview,
            // and 80 offer.
            let mut owned: Vec<Card> = [(0, 80), (1, 2_000), (2, 80), (3, 80)]
                .into_iter()
                .flat_map(|(stage, count)| std::iter::repeat_n(card_in(stage), count))
                .collect();
            for _ in 0..share {
                match draw(&mut rng) {
                    Draw::SingleMove => {
                        let slot = rng.below(owned.len());
                        owned[slot].stage = (owned[slot].stage + 1) % ACTIVE_STAGES;
                    }
                    Draw::BulkMove => {
                        let (to, chosen) = draw_bulk_move(&mut rng, &owned);
                        assert_eq!(chosen.len(), BULK_SIZE);
                        for slot in chosen {
                            assert_ne!(owned[slot].stage, to);
                            owned[slot].stage = to;
                        }
                    }
                    Draw::BoardLoad { .. } | Draw::ColumnPage { .. } => {}
                }
            }
        }
    }

    #[test]
    fn a_target_with_too_few_cards_left_gives_way_to_the_next_stage() {
        // Only 99 cards are outside screening, so screening cannot be the target.
        let owned: Vec<Card> = std::iter::repeat_n(card_in(1), 2_000)
            .chain(std::iter::repeat_n(card_in(0), 99))
            .collect();
        for seed in 0..64 {
            let (to, chosen) = draw_bulk_move(&mut SeededRng::for_session(seed, 0), &owned);
            assert_ne!(to, 1);
            assert_eq!(chosen.len(), BULK_SIZE);
        }
    }

    #[test]
    fn the_same_seed_draws_the_same_operations() {
        assert_eq!(mix(5, 1_000), mix(5, 1_000));
    }

    #[test]
    fn the_count_is_read_from_an_index_only_scan_plan() {
        let plan = serde_json::json!([{ "Plan": {
            "Node Type": "Nested Loop",
            "Plans": [{
                "Node Type": "Aggregate",
                "Plans": [{
                    "Node Type": "Index Only Scan",
                    "Index Name": "applications_board_idx",
                    "Actual Rows": 20000,
                    "Actual Loops": 6,
                    "Heap Fetches": 1234,
                }],
            }],
        }}]);
        assert_eq!(
            parse_heap_fetches(&plan, "applications_board_idx"),
            Ok((120_000, 1_234))
        );
        assert!(parse_heap_fetches(&plan, "applications_board_requested_idx").is_err());
    }
}
