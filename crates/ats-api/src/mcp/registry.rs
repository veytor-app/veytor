//! The tool catalog and dispatch (MCP spec §6.3, §7.4; ADR 0020 B2).
//!
//! Each tool's `inputSchema` is generated from the Rust type its arguments deserialize into, and
//! deserialization is the validation. `openapi/mcp-tools.json` is [`catalog`], with a drift test.

use std::fmt;

use ats_core::auth::permissions::{OrgPermission, UnitPermission};
use ats_core::gate_proposals::Decision;
use ats_core::ids::{ApplicationId, BusinessUnitId, CandidateId, JobApprovalId, JobId};
use ats_core::privacy::audit::{AuditEvent, NewAuditEntry, Subject, TraceId};
use ats_core::repo;
use jiff::Timestamp;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value, json};
use utoipa::{PartialSchema, ToSchema};
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::{AuthContext, BusinessUnitScope};
use crate::error::{ApiError, FieldError, parse_json};
use crate::pipeline_contract::{CandidateApplications, MovePipelineApplication};
use crate::routes::candidates::{self, CandidateBody};
use crate::routes::gate_proposals::{self, JobDecision};
use crate::routes::job_workflow::RejectRequest;
use crate::routes::jobs::{self, CreateJob, JobBody};
use crate::routes::pipeline::{self, DecisionStages};
use crate::routes::talent_pool;
use crate::talent_pool_contract::{StructuredSearchFilter, TalentSearchRequest};

pub const LIST_OPEN_JOBS: &str = "ats_list_open_jobs";
pub const CREATE_JOB_DRAFT: &str = "ats_create_job_draft";
pub const SUBMIT_GATE_DECISION: &str = "ats_submit_human_gate_decision";
pub const GET_CANDIDATE_DOSSIER: &str = "ats_get_candidate_dossier";
pub const MOVE_APPLICATION_STAGE: &str = "ats_move_application_stage";
pub const SEARCH_TALENT_POOL: &str = "ats_search_talent_pool";

const DEFAULT_PAGE: u32 = 20;
const MAX_PAGE: u32 = 50;
/// What a cursor of `ats_list_open_jobs` is sealed for.
const CURSOR_CONTEXT: &[u8] = b"talvoro.mcp.list_open_jobs.v1\0";

/// A page size from 1 to 50.
#[derive(Debug, Clone, Copy)]
struct Limit(u32);

impl<'de> Deserialize<'de> for Limit {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let limit = u32::deserialize(deserializer)?;
        if (1..=MAX_PAGE).contains(&limit) {
            Ok(Self(limit))
        } else {
            Err(serde::de::Error::custom("limit out of range"))
        }
    }
}

/// The arguments of `ats_list_open_jobs`.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct ListOpenJobs {
    /// Only the jobs of this business unit. Without it, every unit where you may read jobs.
    #[serde(default)]
    #[schema(value_type = Option<String>, format = "uuid")]
    business_unit_id: Option<Uuid>,
    /// The `next_cursor` of the previous page.
    #[serde(default)]
    cursor: Option<String>,
    /// 1 to 50. Default 20.
    #[serde(default)]
    #[schema(value_type = Option<u32>, minimum = 1, maximum = 50)]
    limit: Option<Limit>,
}

/// The arguments of `ats_search_talent_pool`, without `business_unit_id`.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct SearchTalentPool {
    /// What to look for, in words: at most 500 characters.
    #[serde(default)]
    #[schema(max_length = 500)]
    semantic_text: String,
    #[serde(default)]
    filter: StructuredSearchFilter,
    /// The `next_cursor` of the previous page.
    #[serde(default)]
    cursor: Option<String>,
    /// 1 to 50. Default 25.
    #[serde(default)]
    #[schema(value_type = Option<u32>, minimum = 1, maximum = 50)]
    limit: Option<Limit>,
}

/// The answer of `ats_list_open_jobs`.
#[derive(Serialize)]
struct OpenJobs {
    items: Vec<JobBody>,
    next_cursor: Option<String>,
}

/// The human gates a decision can be proposed for.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum GateArgument {
    JobApproval,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum DecisionArgument {
    Approve,
    Reject,
}

/// The arguments of `ats_submit_human_gate_decision`, without `business_unit_id`.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct GateDecision {
    gate: GateArgument,
    #[schema(value_type = String, format = "uuid")]
    job_id: Uuid,
    /// The pending approval, as `pending_approval.id` of the job names it.
    #[schema(value_type = String, format = "uuid")]
    approval_id: Uuid,
    decision: DecisionArgument,
    /// Required for `reject`: at most 1,000 characters.
    #[serde(default)]
    comment: Option<String>,
}

/// The arguments of `ats_get_candidate_dossier`, without `business_unit_id`.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct GetDossier {
    #[schema(value_type = String, format = "uuid")]
    candidate_id: Uuid,
}

/// The answer of `ats_get_candidate_dossier`: each part as its REST read answers it, `null`
/// without that read's permission.
#[derive(Serialize)]
struct Dossier {
    candidate: CandidateBody,
    applications: Option<CandidateApplications>,
    /// Shortlists have no read yet.
    shortlist_dossiers: Option<Value>,
}

/// The `tools/list` result: every tool, with no pagination.
pub fn catalog() -> Value {
    json!({
        "tools": [
            {
                "name": LIST_OPEN_JOBS,
                "description": "List open jobs, latest opened first.",
                "inputSchema": input_schema::<ListOpenJobs>(),
                "annotations": { "readOnlyHint": true },
            },
            {
                "name": CREATE_JOB_DRAFT,
                "description": "Create a draft job in a business unit. Only `title` and \
                                `business_unit_id` are required. A draft is not published: a \
                                person submits and approves it.",
                "inputSchema": create_job_draft_schema(),
                "annotations": { "readOnlyHint": false, "destructiveHint": false },
            },
            {
                "name": SEARCH_TALENT_POOL,
                "description": "Search the candidates of a business unit who agreed to be in \
                                its talent pool. Give a text, a filter, or both. Each candidate \
                                returned is recorded in the audit trail.",
                "inputSchema": search_talent_pool_schema(),
                "annotations": { "readOnlyHint": true },
            },
            {
                "name": SUBMIT_GATE_DECISION,
                "description": "Propose the decision on a job that waits for approval. It \
                                decides nothing: the person you act for confirms the proposal \
                                in Veytor within one hour.",
                "inputSchema": gate_decision_schema(),
                "annotations": {
                    "readOnlyHint": false,
                    "destructiveHint": false,
                    "idempotentHint": false,
                },
            },
            {
                "name": GET_CANDIDATE_DOSSIER,
                "description": "Read a candidate's record and applications. The read is \
                                recorded in the audit trail.",
                "inputSchema": get_dossier_schema(),
                "annotations": { "readOnlyHint": true },
            },
            {
                "name": MOVE_APPLICATION_STAGE,
                "description": "Move an application to another stage of its job. The move runs \
                                the automations of the destination stage, which can email the \
                                candidate without another confirmation. A move into or out of a \
                                rejecting or hiring stage is refused: a person does that in \
                                Veytor.",
                "inputSchema": move_stage_schema(),
                "annotations": { "readOnlyHint": false, "destructiveHint": false },
            },
        ]
    })
}

/// The JSON Schema 2020-12 of `T`, with every reference inlined.
fn input_schema<T: ToSchema + PartialSchema>() -> Value {
    let mut referenced = Vec::new();
    T::schemas(&mut referenced);
    let referenced: Map<String, Value> = referenced
        .into_iter()
        .map(|(name, schema)| (name, to_value(&schema)))
        .collect();
    let mut schema = to_value(&T::schema());
    inline(&mut schema, &referenced);
    schema["$schema"] = json!("https://json-schema.org/draft/2020-12/schema");
    schema["additionalProperties"] = json!(false);
    schema
}

/// `createJob`'s body and the unit, which the REST route takes from its path.
fn create_job_draft_schema() -> Value {
    let mut schema = with_unit(
        input_schema::<CreateJob>(),
        "The business unit that gets the job.",
    );
    schema["description"] = json!("A new draft job. Completeness is checked at submission.");
    schema
}

fn gate_decision_schema() -> Value {
    with_unit(
        input_schema::<GateDecision>(),
        "The business unit of the job.",
    )
}

fn get_dossier_schema() -> Value {
    with_unit(
        input_schema::<GetDossier>(),
        "The business unit of the candidate.",
    )
}

fn search_talent_pool_schema() -> Value {
    with_unit(
        input_schema::<SearchTalentPool>(),
        "The business unit to search.",
    )
}

/// `movePipelineApplication`'s body, and the unit and application of its path.
fn move_stage_schema() -> Value {
    let schema = with_id(
        input_schema::<MovePipelineApplication>(),
        "application_id",
        "The application to move.",
    );
    with_unit(schema, "The business unit of the application.")
}

/// Adds `business_unit_id`, which the REST route takes from its path, as a required member.
fn with_unit(schema: Value, description: &str) -> Value {
    with_id(schema, "business_unit_id", description)
}

fn with_id(mut schema: Value, name: &str, description: &str) -> Value {
    schema["properties"][name] = json!({
        "type": "string",
        "format": "uuid",
        "description": description,
    });
    match schema.get_mut("required").and_then(Value::as_array_mut) {
        Some(required) => required.push(json!(name)),
        None => schema["required"] = json!([name]),
    }
    schema
}

fn to_value(schema: &impl Serialize) -> Value {
    let mut value = serde_json::to_value(schema).expect("a schema always serializes");
    crate::openapi::put_null_first(&mut value);
    value
}

/// Replaces each `$ref` by the schema it names, keeping the reference's own siblings, such as a
/// property's description.
fn inline(schema: &mut Value, referenced: &Map<String, Value>) {
    match schema {
        Value::Object(members) => {
            let target = members
                .get("$ref")
                .and_then(Value::as_str)
                .and_then(|name| name.strip_prefix("#/components/schemas/"))
                .and_then(|name| referenced.get(name));
            if let Some(Value::Object(target)) = target {
                members.remove("$ref");
                for (key, value) in target {
                    members.entry(key.clone()).or_insert_with(|| value.clone());
                }
            }
            for value in members.values_mut() {
                inline(value, referenced);
            }
        }
        Value::Array(items) => {
            for item in items {
                inline(item, referenced);
            }
        }
        _ => {}
    }
}

/// The known tool `name`, as a label that is safe to log.
pub fn known(name: &str) -> Option<&'static str> {
    [
        LIST_OPEN_JOBS,
        CREATE_JOB_DRAFT,
        SUBMIT_GATE_DECISION,
        GET_CANDIDATE_DOSSIER,
        MOVE_APPLICATION_STAGE,
        SEARCH_TALENT_POOL,
    ]
    .into_iter()
    .find(|tool| *tool == name)
}

/// Runs a [`known`] tool as the caller: its `structuredContent`, or the error its REST operation
/// answers.
pub async fn call(
    state: &AppState,
    ctx: &AuthContext,
    tool: &str,
    arguments: Map<String, Value>,
    trace_id: &str,
) -> Result<Value, ApiError> {
    match tool {
        LIST_OPEN_JOBS => list_open_jobs(state, ctx, arguments).await,
        CREATE_JOB_DRAFT => create_job_draft(state, ctx, arguments, trace_id).await,
        SUBMIT_GATE_DECISION => submit_gate_decision(state, ctx, arguments, trace_id).await,
        GET_CANDIDATE_DOSSIER => get_candidate_dossier(state, ctx, arguments, trace_id).await,
        MOVE_APPLICATION_STAGE => move_application_stage(state, ctx, arguments, trace_id).await,
        SEARCH_TALENT_POOL => search_talent_pool(state, ctx, arguments, trace_id).await,
        _ => Err(ApiError::internal(UnknownTool)),
    }
}

#[derive(Debug)]
struct UnknownTool;

impl fmt::Display for UnknownTool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the registry has no such tool")
    }
}

impl std::error::Error for UnknownTool {}

/// The arguments as `T`, with the `422` of a REST body that does not deserialize.
fn read<T: serde::de::DeserializeOwned>(arguments: Map<String, Value>) -> Result<T, ApiError> {
    let bytes = serde_json::to_vec(&Value::Object(arguments)).map_err(ApiError::internal)?;
    parse_json(&bytes)
}

fn answer(value: impl Serialize) -> Result<Value, ApiError> {
    serde_json::to_value(value).map_err(ApiError::internal)
}

async fn create_job_draft(
    state: &AppState,
    ctx: &AuthContext,
    mut arguments: Map<String, Value>,
    trace_id: &str,
) -> Result<Value, ApiError> {
    let unit = take_unit(&mut arguments)?;
    let scope = BusinessUnitScope::for_unit(ctx.clone(), BusinessUnitId::from_uuid(unit)).await?;
    let request: CreateJob = read(arguments)?;
    answer(jobs::create_draft(state, &scope, request, trace_id).await?)
}

async fn submit_gate_decision(
    state: &AppState,
    ctx: &AuthContext,
    mut arguments: Map<String, Value>,
    trace_id: &str,
) -> Result<Value, ApiError> {
    let unit = take_unit(&mut arguments)?;
    let scope = BusinessUnitScope::for_unit(ctx.clone(), BusinessUnitId::from_uuid(unit)).await?;
    // `GateDecision` reads a `null` comment as a missing one; the reject route tells them apart.
    let null_comment = arguments.get("comment").is_some_and(Value::is_null);
    let args: GateDecision = read(arguments)?;
    let GateArgument::JobApproval = args.gate;
    // The reject route refuses a body without a string `comment` before it looks at the permission.
    if let (DecisionArgument::Reject, None) = (&args.decision, &args.comment) {
        let mut body = Map::from_iter([("approval_id".to_owned(), json!(args.approval_id))]);
        if null_comment {
            body.insert("comment".to_owned(), Value::Null);
        }
        read::<RejectRequest>(body)?;
    }
    let decision = JobDecision {
        job_id: JobId::from_uuid(args.job_id),
        approval_id: JobApprovalId::from_uuid(args.approval_id),
        decision: match args.decision {
            DecisionArgument::Approve => Decision::Approve,
            DecisionArgument::Reject => Decision::Reject,
        },
        comment: args.comment,
    };
    answer(gate_proposals::propose_job_decision(state, &scope, decision, trace_id).await?)
}

/// The REST route refuses every API key; here the MCP key stands for its user, the only caller
/// `/mcp` lets through besides a session (MCP spec §6.1).
async fn search_talent_pool(
    state: &AppState,
    ctx: &AuthContext,
    mut arguments: Map<String, Value>,
    trace_id: &str,
) -> Result<Value, ApiError> {
    let unit = take_unit(&mut arguments)?;
    let scope = BusinessUnitScope::for_unit(ctx.clone(), BusinessUnitId::from_uuid(unit)).await?;
    let args: SearchTalentPool = read(arguments)?;
    let request = TalentSearchRequest {
        semantic_text: args.semantic_text,
        filter: args.filter,
        cursor: args.cursor,
        limit: args.limit.map(|limit| limit.0),
    };
    answer(talent_pool::search_unit(state, &scope, request, trace_id).await?)
}

async fn get_candidate_dossier(
    state: &AppState,
    ctx: &AuthContext,
    mut arguments: Map<String, Value>,
    trace_id: &str,
) -> Result<Value, ApiError> {
    let unit = take_unit(&mut arguments)?;
    let scope = BusinessUnitScope::for_unit(ctx.clone(), BusinessUnitId::from_uuid(unit)).await?;
    let args: GetDossier = read(arguments)?;
    let id = CandidateId::from_uuid(args.candidate_id);
    let unit = scope.business_unit.id;
    // The parts are of one moment, and commit with the row that records their handover. The row
    // is a plain insert, so no concurrent commit can fail this transaction's serialization.
    let mut tx = scope.ctx.guarded_snapshot_tx(state.lock_timeout).await?;
    let candidate = candidates::read(&mut tx, state, &scope, id).await?;
    let mut sections = vec!["candidate"];
    let applications = if scope
        .ctx
        .permissions()
        .has_in(unit, UnitPermission::ApplicationsRead)
    {
        sections.push("applications");
        Some(pipeline::applications_of(&mut tx, state, &scope, id).await?)
    } else {
        None
    };
    repo::audit_logs::append(
        &mut tx,
        &NewAuditEntry {
            business_unit_id: Some(unit),
            actor: scope.ctx.actor(),
            subject: Subject::Candidate(id),
            event: AuditEvent::CandidateDossierRead { sections },
            trace_id: TraceId::parse(trace_id),
            occurred_at: state.clock.now(),
        },
    )
    .await?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    answer(Dossier {
        candidate,
        applications,
        shortlist_dossiers: None,
    })
}

async fn move_application_stage(
    state: &AppState,
    ctx: &AuthContext,
    mut arguments: Map<String, Value>,
    trace_id: &str,
) -> Result<Value, ApiError> {
    let unit = take_unit(&mut arguments)?;
    let scope = BusinessUnitScope::for_unit(ctx.clone(), BusinessUnitId::from_uuid(unit)).await?;
    let application = ApplicationId::from_uuid(take_id(&mut arguments, "application_id")?);
    let request: MovePipelineApplication = read(arguments)?;
    let decisions = DecisionStages::Closed;
    answer(pipeline::move_one(state, &scope, application, request, decisions, trace_id).await?)
}

/// Removes `business_unit_id`, which the REST route takes from its path, from `arguments`.
fn take_unit(arguments: &mut Map<String, Value>) -> Result<Uuid, ApiError> {
    take_id(arguments, "business_unit_id")
}

/// Removes the ID `name`, which the REST route takes from its path, from `arguments`.
fn take_id(arguments: &mut Map<String, Value>, name: &str) -> Result<Uuid, ApiError> {
    arguments
        .remove(name)
        .as_ref()
        .and_then(Value::as_str)
        .and_then(|id| Uuid::parse_str(id).ok())
        .ok_or_else(|| {
            ApiError::Validation(vec![FieldError::new(
                format!("/{name}"),
                "This value is missing or has the wrong type.",
            )])
        })
}

/// The position after which a page starts: the `(opened_at, id)` of the last job returned. The
/// order over every unit is total, so one position is each unit's keyset position.
fn open_cursor(state: &AppState, context: &[u8], cursor: &str) -> Option<(Timestamp, JobId)> {
    let bytes = state.live.cursor_keys().open_opaque(context, cursor)?;
    let (micros, id) = bytes.split_at_checked(8)?;
    Some((
        Timestamp::from_microsecond(i64::from_be_bytes(micros.try_into().ok()?)).ok()?,
        JobId::from_uuid(Uuid::from_slice(id).ok()?),
    ))
}

fn seal_cursor(state: &AppState, context: &[u8], opened_at: Timestamp, id: JobId) -> String {
    let mut bytes = opened_at.as_microsecond().to_be_bytes().to_vec();
    bytes.extend_from_slice(id.as_uuid().as_bytes());
    state.live.cursor_keys().seal_opaque(context, &bytes)
}

async fn list_open_jobs(
    state: &AppState,
    ctx: &AuthContext,
    arguments: Map<String, Value>,
) -> Result<Value, ApiError> {
    let args: ListOpenJobs = read(arguments)?;
    let limit = args.limit.map_or(DEFAULT_PAGE, |limit| limit.0);
    // One unit answers as its REST list does: `404` or `403`.
    let requested = match args.business_unit_id {
        Some(id) => {
            let id = BusinessUnitId::from_uuid(id);
            let scope = BusinessUnitScope::for_unit(ctx.clone(), id).await?;
            ctx.require_in(scope.business_unit.id, UnitPermission::JobsRead)?;
            Some(scope.business_unit.id)
        }
        None => None,
    };
    // A cursor belongs to its organization and its unit filter.
    let mut context = CURSOR_CONTEXT.to_vec();
    context.extend_from_slice(ctx.organization_id.as_uuid().as_bytes());
    context.extend_from_slice(
        requested
            .map_or(Uuid::nil(), BusinessUnitId::as_uuid)
            .as_bytes(),
    );
    let after = args
        .cursor
        .as_deref()
        .map(|text| open_cursor(state, &context, text).ok_or(ApiError::MalformedRequest))
        .transpose()?;

    let mut tx = ctx.tenant_read_snapshot().await?;
    let units: Vec<BusinessUnitId> = match requested {
        Some(unit) => vec![unit],
        None => repo::business_units::list(
            &mut tx,
            &ctx.visible_business_units(),
            ctx.permissions().has(OrgPermission::BusinessUnitsManage),
        )
        .await?
        .into_iter()
        .map(|unit| unit.id)
        .filter(|&unit| ctx.permissions().has_in(unit, UnitPermission::JobsRead))
        .collect(),
    };
    // Each unit's page, one job more than asked, then the pages merged in the same order.
    let mut found = Vec::new();
    for unit in units {
        found.extend(repo::jobs::list_open(&mut tx, unit, after, limit + 1).await?);
    }
    found.sort_by(|a, b| b.opened_at.cmp(&a.opened_at).then(a.id.cmp(&b.id)));
    let more = found.len() > limit as usize;
    found.truncate(limit as usize);
    let next_cursor = found
        .last()
        .filter(|_| more)
        .and_then(|last| Some(seal_cursor(state, &context, last.opened_at?, last.id)));
    let items = jobs::bodies(&mut tx, found).await?;
    tx.commit().await?;
    answer(OpenJobs { items, next_cursor })
}

#[cfg(test)]
mod tests {
    use ats_core::pipeline::events::CursorKeys;

    use super::*;

    #[test]
    fn a_job_list_cursor_sealed_by_an_earlier_release_still_opens() {
        const SEALED: &str = "vsp9driOx4NCWdg85DSd-uAlC4JiJzkI13-E_qI91JRjBUmaL-I62NMfiVGk4OKHuAgoLF5kDnUX1f26iHu-TA";
        let mut context = CURSOR_CONTEXT.to_vec();
        context.extend_from_slice(Uuid::from_u128(1).as_bytes());
        context.extend_from_slice(Uuid::nil().as_bytes());
        let mut position = 1_700_000_000_000_000_i64.to_be_bytes().to_vec();
        position.extend_from_slice(Uuid::from_u128(2).as_bytes());
        let keys = CursorKeys::for_tests(0x42);
        assert_eq!(keys.open_opaque(&context, SEALED), Some(position));
    }

    /// `tools/list` answers [`catalog`] itself, so it matches the committed catalog in the order
    /// of its arrays too, not only after the canonical rendering.
    #[test]
    fn tools_list_answers_the_committed_catalog() {
        const COMMITTED: &str = include_str!("../../../../openapi/mcp-tools.json");
        let committed: Value = serde_json::from_str(COMMITTED).unwrap();
        assert!(
            catalog() == committed,
            "tools/list differs from openapi/mcp-tools.json"
        );
    }

    /// Whether the catalog's schema of `tool` and its deserialization both say `valid`.
    fn check(tool: &str, arguments: &Value, valid: bool) -> Result<(), String> {
        let catalog = catalog();
        let schema = catalog["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["name"] == tool)
            .map(|entry| &entry["inputSchema"])
            .unwrap();
        let schema = jsonschema::options()
            .should_validate_formats(true)
            .build(schema)
            .expect("every inputSchema compiles");
        let mut members = arguments.as_object().unwrap().clone();
        let deserialized = match tool {
            LIST_OPEN_JOBS => read::<ListOpenJobs>(members).is_ok(),
            SUBMIT_GATE_DECISION => {
                take_unit(&mut members).is_ok() && read::<GateDecision>(members).is_ok()
            }
            GET_CANDIDATE_DOSSIER => {
                take_unit(&mut members).is_ok() && read::<GetDossier>(members).is_ok()
            }
            SEARCH_TALENT_POOL => {
                take_unit(&mut members).is_ok() && read::<SearchTalentPool>(members).is_ok()
            }
            MOVE_APPLICATION_STAGE => {
                take_unit(&mut members).is_ok()
                    && take_id(&mut members, "application_id").is_ok()
                    && read::<MovePipelineApplication>(members).is_ok()
            }
            _ => take_unit(&mut members).is_ok() && read::<CreateJob>(members).is_ok(),
        };
        let accepted = schema.is_valid(arguments);
        if accepted == valid && deserialized == valid {
            Ok(())
        } else {
            Err(format!(
                "{tool} {arguments}: expected {valid}, schema {accepted}, \
                 deserialization {deserialized}"
            ))
        }
    }

    /// ADR 0020 B2: the schema and deserialization accept and refuse the same arguments.
    #[test]
    fn each_input_schema_agrees_with_deserialization() {
        let id = "00000000-0000-4000-8000-000000000001";
        let mut failures = Vec::new();

        for (arguments, valid) in [
            (json!({}), true),
            (
                json!({ "business_unit_id": id, "cursor": "c", "limit": 1 }),
                true,
            ),
            (json!({ "limit": 50 }), true),
            (
                json!({ "business_unit_id": null, "cursor": null, "limit": null }),
                true,
            ),
            (json!({ "limit": 0 }), false),
            (json!({ "limit": 51 }), false),
            (json!({ "limit": "1" }), false),
            (json!({ "limit": 1.5 }), false),
            (json!({ "cursor": 1 }), false),
            (json!({ "business_unit_id": "x" }), false),
            (json!({ "page": 1 }), false),
        ] {
            failures.extend(check(LIST_OPEN_JOBS, &arguments, valid).err());
        }

        let draft = |extra: Value| {
            let mut arguments = json!({ "business_unit_id": id, "title": "Data engineer" });
            for (key, value) in extra.as_object().unwrap() {
                arguments[key] = value.clone();
            }
            arguments
        };
        let criterion = |extra: Value| {
            let mut criterion = json!({ "name": "Rust", "weight": 100 });
            for (key, value) in extra.as_object().unwrap() {
                criterion[key] = value.clone();
            }
            draft(json!({ "requirements_json": { "criteria": [criterion] } }))
        };
        let question = |extra: Value| {
            let mut question = json!({ "question": "Visa?", "disqualifying_answer": "no" });
            for (key, value) in extra.as_object().unwrap() {
                question[key] = value.clone();
            }
            draft(json!({ "knockout_questions": [question] }))
        };
        let attribute = |extra: Value| {
            let mut attribute = json!({ "name": "Design" });
            for (key, value) in extra.as_object().unwrap() {
                attribute[key] = value.clone();
            }
            draft(json!({ "scorecard_template": { "attributes": [attribute] } }))
        };
        let opening = |opening: Value| draft(json!({ "openings": [opening] }));

        let mut cases = vec![
            (draft(json!({})), true),
            (json!({ "title": "x" }), false),
            (json!({ "business_unit_id": id }), false),
            (draft(json!({ "business_unit_id": null })), false),
            (draft(json!({ "business_unit_id": "x" })), false),
            (draft(json!({ "title": null })), false),
            (draft(json!({ "title": 1 })), false),
            (draft(json!({ "unknown": 1 })), false),
            (draft(json!({ "language": "fr-FR" })), false),
            (draft(json!({ "salary_min_cents": "1" })), false),
            (criterion(json!({})), true),
            (
                criterion(json!({ "id": id, "description": "d", "must_have": true })),
                true,
            ),
            (criterion(json!({ "weight": "1" })), false),
            (criterion(json!({ "unknown": 1 })), false),
            (question(json!({})), true),
            (question(json!({ "id": id })), true),
            (question(json!({ "disqualifying_answer": "maybe" })), false),
            (question(json!({ "unknown": 1 })), false),
            (
                attribute(json!({ "id": id, "criterion_id": null, "description": "d" })),
                true,
            ),
            (attribute(json!({ "unknown": 1 })), false),
            (opening(json!({})), true),
            (
                opening(json!({ "id": id, "target_start_date": "2027-01-31" })),
                true,
            ),
            (opening(json!({ "target_start_date": 1 })), false),
            (opening(json!({ "unknown": 1 })), false),
            (
                draft(json!({ "requirements_json": { "unknown": 1 } })),
                false,
            ),
            (
                draft(json!({ "scorecard_template": { "unknown": 1 } })),
                false,
            ),
        ];
        // `null` for every optional member, the nested ones included.
        for member in [
            "language",
            "department",
            "contract_type",
            "workplace_type",
            "location_country_code",
            "location_subdivision_code",
            "location_city",
            "location_postal_code",
            "salary_min_cents",
            "salary_max_cents",
            "currency",
            "salary_period",
            "description",
            "requirements_json",
            "knockout_questions",
            "scorecard_template",
            "autopilot_mode",
            "openings",
        ] {
            cases.push((draft(json!({ member: null })), true));
        }
        cases.push((criterion(json!({ "id": null })), true));
        cases.push((question(json!({ "id": null })), true));
        for member in ["id", "criterion_id"] {
            cases.push((attribute(json!({ member: null })), true));
        }
        for member in ["id", "target_start_date"] {
            cases.push((opening(json!({ member: null })), true));
        }
        // Members with a default may be left out, but are not nullable.
        for member in ["description", "must_have"] {
            cases.push((criterion(json!({ member: null })), false));
        }
        cases.push((attribute(json!({ "description": null })), false));
        cases.push((
            draft(json!({ "requirements_json": { "criteria": null } })),
            false,
        ));
        cases.push((
            draft(json!({ "scorecard_template": { "attributes": null } })),
            false,
        ));

        for (arguments, valid) in cases {
            failures.extend(check(CREATE_JOB_DRAFT, &arguments, valid).err());
        }
        let decision = |extra: Value| {
            let mut arguments = json!({
                "gate": "job_approval", "business_unit_id": id, "job_id": id,
                "approval_id": id, "decision": "approve",
            });
            for (key, value) in extra.as_object().unwrap() {
                arguments[key] = value.clone();
            }
            arguments
        };
        for (arguments, valid) in [
            (decision(json!({})), true),
            (
                decision(json!({ "decision": "reject", "comment": "c" })),
                true,
            ),
            (decision(json!({ "comment": null })), true),
            (decision(json!({ "gate": "shortlist" })), false),
            (
                decision(json!({ "decision": "approve_final_interview" })),
                false,
            ),
            (decision(json!({ "job_id": null })), false),
            (decision(json!({ "approval_id": "x" })), false),
            (decision(json!({ "business_unit_id": null })), false),
            (decision(json!({ "comment": 1 })), false),
            (decision(json!({ "feedback": "x" })), false),
            (
                json!({ "gate": "job_approval", "business_unit_id": id }),
                false,
            ),
        ] {
            failures.extend(check(SUBMIT_GATE_DECISION, &arguments, valid).err());
        }
        for (arguments, valid) in [
            (json!({ "business_unit_id": id, "candidate_id": id }), true),
            (json!({ "business_unit_id": id }), false),
            (json!({ "candidate_id": id }), false),
            (
                json!({ "business_unit_id": id, "candidate_id": "x" }),
                false,
            ),
            (
                json!({ "business_unit_id": id, "candidate_id": id, "other": 1 }),
                false,
            ),
        ] {
            failures.extend(check(GET_CANDIDATE_DOSSIER, &arguments, valid).err());
        }
        let search = |extra: Value| {
            let mut arguments = json!({ "business_unit_id": id });
            for (key, value) in extra.as_object().unwrap() {
                arguments[key] = value.clone();
            }
            arguments
        };
        let filter = json!({
            "skills": [{ "name": "Rust" }],
            "experience": { "min_years": 1, "max_years": null },
            "location": { "country_code": "US", "postal_code": "78701", "radius": 10 },
            "compensation": { "max_cents": 1, "currency": "USD", "period": "year" },
            "contract_types": ["full_time"],
        });
        for (arguments, valid) in [
            (search(json!({})), true),
            (
                search(json!({ "semantic_text": "rust", "filter": filter, "cursor": "c" })),
                true,
            ),
            (search(json!({ "cursor": null, "limit": null })), true),
            (search(json!({ "limit": 50 })), true),
            (search(json!({ "limit": 51 })), false),
            (search(json!({ "semantic_text": null })), false),
            (search(json!({ "filter": null })), false),
            (search(json!({ "filter": { "unknown": 1 } })), false),
            (
                search(json!({ "filter": { "skills": [{ "name": "a", "x": 1 }] } })),
                false,
            ),
            (search(json!({ "other": 1 })), false),
            (json!({ "semantic_text": "rust" }), false),
        ] {
            failures.extend(check(SEARCH_TALENT_POOL, &arguments, valid).err());
        }
        let movement = json!({
            "business_unit_id": id, "application_id": id, "from_stage_id": id,
            "to_stage_id": id, "expected_revision": 1,
        });
        failures.extend(check(MOVE_APPLICATION_STAGE, &movement, true).err());
        for member in movement.as_object().unwrap().keys() {
            for value in [None, Some(json!(null)), Some(json!("x"))] {
                let mut arguments = movement.clone();
                match value {
                    Some(value) => arguments[member] = value,
                    None => {
                        arguments.as_object_mut().unwrap().remove(member);
                    }
                }
                failures.extend(check(MOVE_APPLICATION_STAGE, &arguments, false).err());
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }
}
