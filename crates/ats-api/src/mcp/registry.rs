//! The tool catalog and dispatch (MCP spec §6.3, §7.4; ADR 0020 B2).
//!
//! Each tool's `inputSchema` is generated from the Rust type its arguments deserialize into, and
//! deserialization is the validation. `openapi/mcp-tools.json` is [`catalog`], with a drift test.

use std::fmt;

use ats_core::auth::permissions::{OrgPermission, UnitPermission};
use ats_core::ids::{BusinessUnitId, JobId};
use ats_core::repo;
use jiff::Timestamp;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value, json};
use utoipa::{PartialSchema, ToSchema};
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::{AuthContext, BusinessUnitScope};
use crate::error::{ApiError, FieldError, parse_json};
use crate::routes::jobs::{self, CreateJob, JobBody};

pub const LIST_OPEN_JOBS: &str = "ats_list_open_jobs";
pub const CREATE_JOB_DRAFT: &str = "ats_create_job_draft";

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

/// The answer of `ats_list_open_jobs`.
#[derive(Serialize)]
struct OpenJobs {
    items: Vec<JobBody>,
    next_cursor: Option<String>,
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
    let mut schema = input_schema::<CreateJob>();
    schema["description"] = json!("A new draft job. Completeness is checked at submission.");
    schema["properties"]["business_unit_id"] = json!({
        "type": "string",
        "format": "uuid",
        "description": "The business unit that gets the job.",
    });
    if let Some(required) = schema["required"].as_array_mut() {
        required.push(json!("business_unit_id"));
    }
    schema
}

fn to_value(schema: &impl Serialize) -> Value {
    serde_json::to_value(schema).expect("a schema always serializes")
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
    [LIST_OPEN_JOBS, CREATE_JOB_DRAFT]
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
    let unit = arguments
        .remove("business_unit_id")
        .as_ref()
        .and_then(Value::as_str)
        .and_then(|id| Uuid::parse_str(id).ok())
        .ok_or_else(|| {
            ApiError::Validation(vec![FieldError::new(
                "/business_unit_id",
                "This value is missing or has the wrong type.",
            )])
        })?;
    let scope = BusinessUnitScope::for_unit(ctx.clone(), BusinessUnitId::from_uuid(unit)).await?;
    let request: CreateJob = read(arguments)?;
    answer(jobs::create_draft(state, &scope, request, trace_id).await?)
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
