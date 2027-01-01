use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::cli::client::{ApiClient, ClientError};
use crate::harness::HarnessId;

use super::{LeadBinding, McpRole};

/// The only tools a `--role lead` proxy exposes, in pi-hub-bridge order.
pub const LEAD_TOOL_NAMES: [&str; 4] = [
    "hub_get_context",
    "hub_submit",
    "hub_save_handoff",
    "hub_escalate",
];

/// Timeline events surfaced to the delivery seat as review/gate/conflict
/// feedback; kept isomorphic with pi-hub-bridge `selectFeedback`.
const FEEDBACK_EVENT_TYPES: [&str; 5] = [
    "review_rejected",
    "gate_failed",
    "merge_conflict",
    "decision_created",
    "decision_resolved",
];

const MAX_FEEDBACK_EVENTS: usize = 12;

#[derive(Debug)]
pub enum ToolError {
    InvalidParams(String),
    Backend(ClientError),
}

fn parse_args<T: for<'de> Deserialize<'de>>(arguments: Value) -> Result<T, ToolError> {
    serde_json::from_value(arguments)
        .map_err(|error| ToolError::InvalidParams(format!("invalid tool arguments: {error}")))
}

fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::InvalidParams(message.into())
}

fn backend(error: ClientError) -> ToolError {
    ToolError::Backend(error)
}

fn normalize_token(raw: &str) -> String {
    raw.trim().to_ascii_lowercase().replace('-', "_")
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateInitiativeArgs {
    #[serde(default)]
    code: Option<String>,
    title: String,
    repo_path: String,
    base_branch: String,
    #[serde(default)]
    integration_branch: Option<String>,
    blueprint_markdown: String,
    #[serde(default)]
    max_concurrency: Option<u32>,
    #[serde(default)]
    profile_id: Option<String>,
    #[serde(default)]
    delivery_harnesses: Option<Vec<HarnessId>>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct ListProfilesArgs {}

#[derive(Debug, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct WorkPackageToolInput {
    #[serde(default)]
    code: Option<String>,
    title: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    scope: String,
    #[serde(default)]
    non_goals: String,
    #[serde(default)]
    verify_cmd: Option<String>,
    #[serde(default)]
    is_high_risk: bool,
    #[serde(default, alias = "dependencies")]
    depends_on: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UpsertWorkPackagesArgs {
    #[serde(alias = "initiative")]
    initiative_id: i64,
    work_packages: Vec<WorkPackageToolInput>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct InitiativeIdArgs {
    #[serde(alias = "initiative_id")]
    id: i64,
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct ListWorkPackagesArgs {
    #[serde(default, alias = "initiative")]
    initiative_id: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkPackageIdArgs {
    #[serde(alias = "work_package_id")]
    id: i64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkPackageTimelineArgs {
    #[serde(alias = "id")]
    work_package_id: i64,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewToolArgs {
    #[serde(alias = "id")]
    work_package_id: i64,
    #[serde(default, alias = "verdict", alias = "action")]
    decision: Option<String>,
    #[serde(default)]
    approve: Option<bool>,
    #[serde(default)]
    comment: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateDecisionToolArgs {
    #[serde(alias = "id")]
    work_package_id: i64,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    background: Option<String>,
    #[serde(default)]
    options: Option<Vec<String>>,
    #[serde(default)]
    architect_advice: Option<String>,
    #[serde(default)]
    seat: Option<String>,
    #[serde(default)]
    anomaly: Option<String>,
    #[serde(default)]
    detail: Option<String>,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct ListDecisionsArgs {
    #[serde(default)]
    status: Option<String>,
    #[serde(default, alias = "work_package")]
    work_package_id: Option<i64>,
    #[serde(default)]
    owner_tier: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct HandleTechnicalDecisionArgs {
    decision_id: i64,
    action: String,
    #[serde(default)]
    comment: Option<String>,
    #[serde(default)]
    human_summary: Option<String>,
    #[serde(default)]
    impact: Option<String>,
    #[serde(default)]
    why_human: Option<String>,
    #[serde(default)]
    options: Option<Vec<String>>,
    #[serde(default)]
    architect_advice: Option<String>,
}

/// Lead mode rejects every extra property, including forged binding ids.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LeadNoArgs {}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LeadSubmitArgs {
    summary: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LeadSaveHandoffArgs {
    progress_summary: String,
    #[serde(default)]
    changed_files: Vec<String>,
    #[serde(default)]
    key_decisions: String,
    #[serde(default)]
    remaining_risks: String,
    next_actions: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct LeadEscalateArgs {
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    background: Option<String>,
    #[serde(default)]
    options: Option<Vec<String>>,
    #[serde(default)]
    architect_advice: Option<String>,
    #[serde(default)]
    anomaly: Option<String>,
    #[serde(default)]
    detail: Option<String>,
    #[serde(default)]
    reason: Option<String>,
}

/// Build the POST /api/work-packages/:id/escalate body. Kept isomorphic with
/// pi-hub-bridge `escalationBody`: the bound work package comes from the host
/// and a blueprint-boundary escalation always identifies the lead seat.
fn lead_escalation_body(args: LeadEscalateArgs) -> Value {
    match args.kind.as_deref() {
        Some("execution_anomaly" | "anomaly") => json!({
            "kind": "execution_anomaly",
            "anomaly": args.anomaly.unwrap_or_else(|| "error".to_owned()),
            "detail": args.detail.or(args.background).unwrap_or_default(),
        }),
        Some("high_risk" | "risk") => json!({
            "kind": "high_risk",
            "reason": args.reason.or(args.background).unwrap_or_default(),
        }),
        _ => json!({
            "kind": "blueprint_boundary",
            "seat": "lead",
            "background": args.background.unwrap_or_default(),
            "options": args.options.unwrap_or_default(),
            "architect_advice": args.architect_advice.unwrap_or_default(),
        }),
    }
}

/// Keep only review/gate/conflict/decision feedback, newest last, capped at
/// the same 12 events pi-hub-bridge exposes.
fn select_feedback(timeline: &Value) -> Vec<Value> {
    let Some(events) = timeline.as_array() else {
        return Vec::new();
    };
    let mut feedback: Vec<Value> = events
        .iter()
        .filter(|event| {
            event
                .get("event_type")
                .and_then(Value::as_str)
                .is_some_and(|kind| FEEDBACK_EVENT_TYPES.contains(&kind))
        })
        .cloned()
        .collect();
    let start = feedback.len().saturating_sub(MAX_FEEDBACK_EVENTS);
    feedback.drain(..start);
    feedback
}

fn review_decision(args: &ReviewToolArgs) -> Result<&'static str, ToolError> {
    let from_text = match args.decision.as_deref().map(normalize_token) {
        None => None,
        Some(token) => match token.as_str() {
            "approve" | "approved" | "pass" | "passed" | "accept" | "accepted" => Some(true),
            "reject" | "rejected" | "fail" | "failed" | "changes_requested" => Some(false),
            other => {
                return Err(invalid(format!(
                    "decision must be approve or reject, got {other:?}"
                )));
            }
        },
    };
    let flag = match (from_text, args.approve) {
        (Some(text), Some(flag)) if text != flag => {
            return Err(invalid("decision and approve disagree"));
        }
        (Some(flag), _) | (None, Some(flag)) => flag,
        (None, None) => {
            return Err(invalid(
                "decision is required (use decision=approve or decision=reject)",
            ));
        }
    };
    Ok(if flag { "approve" } else { "reject" })
}

fn insert_optional_string(map: &mut Map<String, Value>, key: &str, value: Option<String>) {
    if let Some(value) = value {
        map.insert(key.to_owned(), Value::String(value));
    }
}

pub async fn call_tool(
    client: &ApiClient,
    role: McpRole,
    binding: Option<&LeadBinding>,
    name: &str,
    arguments: Value,
) -> Result<Value, ToolError> {
    if !arguments.is_object() {
        return Err(invalid("tools/call arguments must be a JSON object"));
    }
    match role {
        McpRole::Architect => call_architect_tool(client, name, arguments).await,
        McpRole::Lead => call_lead_tool(client, binding, name, arguments).await,
    }
}

async fn call_architect_tool(
    client: &ApiClient,
    name: &str,
    arguments: Value,
) -> Result<Value, ToolError> {
    match name {
        "hub_create_initiative" => {
            let args: CreateInitiativeArgs = parse_args(arguments)?;
            let body = json!({
                "code": args.code,
                "title": args.title,
                "repo_path": args.repo_path,
                "base_branch": args.base_branch,
                "integration_branch": args.integration_branch,
                "blueprint_markdown": args.blueprint_markdown,
                "max_concurrency": args.max_concurrency,
                "profile_id": args.profile_id,
                "delivery_harnesses": args.delivery_harnesses,
            });
            client
                .post("/api/initiatives", Some(&body))
                .await
                .map_err(backend)
        }
        "hub_list_profiles" => {
            let _: ListProfilesArgs = parse_args(arguments)?;
            client.get("/api/harness/profiles").await.map_err(backend)
        }
        "hub_upsert_work_packages" => {
            let args: UpsertWorkPackagesArgs = parse_args(arguments)?;
            let body = json!({ "work_packages": args.work_packages });
            client
                .post(
                    &format!("/api/initiatives/{}/work-packages", args.initiative_id),
                    Some(&body),
                )
                .await
                .map_err(backend)
        }
        "hub_get_initiative" => {
            let args: InitiativeIdArgs = parse_args(arguments)?;
            client
                .get(&format!("/api/initiatives/{}", args.id))
                .await
                .map_err(backend)
        }
        "hub_lock_blueprint" => {
            let args: InitiativeIdArgs = parse_args(arguments)?;
            client
                .post(
                    &format!("/api/initiatives/{}/lock-blueprint", args.id),
                    None,
                )
                .await
                .map_err(backend)
        }
        "hub_list_work_packages" => {
            let args: ListWorkPackagesArgs = parse_args(arguments)?;
            let path = match args.initiative_id {
                Some(initiative_id) => {
                    format!("/api/initiatives/{initiative_id}/work-packages")
                }
                None => "/api/work-packages".to_owned(),
            };
            client.get(&path).await.map_err(backend)
        }
        "hub_get_work_package" => {
            let args: WorkPackageIdArgs = parse_args(arguments)?;
            client
                .get(&format!("/api/work-packages/{}", args.id))
                .await
                .map_err(backend)
        }
        "hub_get_work_package_timeline" => {
            let args: WorkPackageTimelineArgs = parse_args(arguments)?;
            let timeline = client
                .get(&format!(
                    "/api/work-packages/{}/timeline",
                    args.work_package_id
                ))
                .await
                .map_err(backend)?;
            let mut all_events = timeline
                .as_array()
                .cloned()
                .ok_or_else(|| invalid("work package timeline response must be a JSON array"))?;
            all_events
                .sort_by_key(|event| event.get("id").and_then(Value::as_i64).unwrap_or_default());
            let latest_submission = all_events
                .iter()
                .rev()
                .find(|event| {
                    event.get("event_type").and_then(Value::as_str) == Some("submission_received")
                })
                .and_then(|event| event.get("payload"))
                .cloned()
                .unwrap_or(Value::Null);
            let limit = args.limit.unwrap_or(20).min(100);
            let start = all_events.len().saturating_sub(limit);
            Ok(json!({
                "work_package_id": args.work_package_id,
                "latest_submission": latest_submission,
                "events": all_events[start..].to_vec(),
            }))
        }
        "hub_review_work_package" => {
            let args: ReviewToolArgs = parse_args(arguments)?;
            let decision = review_decision(&args)?;
            let body = json!({ "decision": decision, "comment": args.comment });
            client
                .post(
                    &format!("/api/work-packages/{}/review", args.work_package_id),
                    Some(&body),
                )
                .await
                .map_err(backend)
        }
        "hub_create_decision" => {
            let args: CreateDecisionToolArgs = parse_args(arguments)?;
            let mut body = Map::new();
            insert_optional_string(&mut body, "kind", args.kind);
            insert_optional_string(&mut body, "background", args.background);
            if let Some(options) = args.options {
                body.insert("options".into(), json!(options));
            }
            insert_optional_string(&mut body, "architect_advice", args.architect_advice);
            insert_optional_string(&mut body, "seat", args.seat);
            insert_optional_string(&mut body, "anomaly", args.anomaly);
            insert_optional_string(&mut body, "detail", args.detail);
            insert_optional_string(&mut body, "reason", args.reason);
            client
                .post(
                    &format!("/api/work-packages/{}/escalate", args.work_package_id),
                    Some(&Value::Object(body)),
                )
                .await
                .map_err(backend)
        }
        "hub_list_decisions" => {
            let args: ListDecisionsArgs = parse_args(arguments)?;
            let mut query = url::form_urlencoded::Serializer::new(String::new());
            if let Some(status) = args.status {
                query.append_pair("status", &status);
            }
            if let Some(work_package_id) = args.work_package_id {
                query.append_pair("work_package_id", &work_package_id.to_string());
            }
            if let Some(owner_tier) = args.owner_tier {
                query.append_pair("owner_tier", &owner_tier);
            }
            let query = query.finish();
            let path = if query.is_empty() {
                "/api/decisions".to_owned()
            } else {
                format!("/api/decisions?{query}")
            };
            client.get(&path).await.map_err(backend)
        }
        "hub_handle_technical_decision" => {
            let args: HandleTechnicalDecisionArgs = parse_args(arguments)?;
            match normalize_token(&args.action).as_str() {
                "retry_with_guidance" | "reset_retries_and_continue" => {
                    let comment = args.comment.unwrap_or_default();
                    if comment.trim().is_empty() {
                        return Err(invalid("comment is required for retry_with_guidance"));
                    }
                    let body = json!({
                        "action": "RESET_RETRIES_AND_CONTINUE",
                        "comment": comment,
                    });
                    client
                        .post(
                            &format!("/api/decisions/{}/architect-resolve", args.decision_id),
                            Some(&body),
                        )
                        .await
                        .map_err(backend)
                }
                "escalate_to_human" | "escalate" => {
                    let mut body = Map::new();
                    insert_optional_string(&mut body, "comment", args.comment);
                    insert_optional_string(&mut body, "human_summary", args.human_summary);
                    insert_optional_string(&mut body, "impact", args.impact);
                    insert_optional_string(&mut body, "why_human", args.why_human);
                    if let Some(options) = args.options {
                        body.insert("options".into(), json!(options));
                    }
                    insert_optional_string(&mut body, "architect_advice", args.architect_advice);
                    client
                        .post(
                            &format!("/api/decisions/{}/escalate", args.decision_id),
                            Some(&Value::Object(body)),
                        )
                        .await
                        .map_err(backend)
                }
                other => Err(invalid(format!(
                    "action must be retry_with_guidance or escalate_to_human, got {other:?}"
                ))),
            }
        }
        "hub_complete_initiative" => {
            let args: InitiativeIdArgs = parse_args(arguments)?;
            client
                .post(&format!("/api/initiatives/{}/complete", args.id), None)
                .await
                .map_err(backend)
        }
        other => Err(invalid(format!("unknown tool: {other}"))),
    }
}

async fn call_lead_tool(
    client: &ApiClient,
    binding: Option<&LeadBinding>,
    name: &str,
    arguments: Value,
) -> Result<Value, ToolError> {
    // Hard isolation: an allowlist check before any argument parsing or HTTP.
    // Review-seat tools (and unknown names) can never reach the HTTP API.
    if !LEAD_TOOL_NAMES.contains(&name) {
        return Err(invalid(format!(
            "tool {name:?} is not available in lead role; lead mode only exposes {}",
            LEAD_TOOL_NAMES.join(", ")
        )));
    }
    let Some(binding) = binding else {
        return Err(invalid(
            "lead mode requires a bound work package (--role lead --work-package-id <id>)",
        ));
    };
    let work_package_id = binding.work_package_id;
    match name {
        "hub_get_context" => {
            let _: LeadNoArgs = parse_args(arguments)?;
            lead_get_context(client, binding).await
        }
        "hub_submit" => {
            let args: LeadSubmitArgs = parse_args(arguments)?;
            let body = json!({ "summary": args.summary });
            client
                .post(
                    &format!("/api/work-packages/{work_package_id}/submit"),
                    Some(&body),
                )
                .await
                .map_err(backend)
        }
        "hub_save_handoff" => {
            let args: LeadSaveHandoffArgs = parse_args(arguments)?;
            let Some(session_id) = binding.session_id.as_deref() else {
                return Err(invalid(
                    "no bound session id: start `agent-hub mcp --role lead --work-package-id <id> --session-id <sid>` or set AGENT_HUB_SESSION_ID",
                ));
            };
            let body = json!({
                "source_session_id": session_id,
                "progress_summary": args.progress_summary,
                "changed_files": args.changed_files,
                "key_decisions": args.key_decisions,
                "remaining_risks": args.remaining_risks,
                "next_actions": args.next_actions,
            });
            client
                .post(
                    &format!("/api/work-packages/{work_package_id}/handoffs"),
                    Some(&body),
                )
                .await
                .map_err(backend)
        }
        "hub_escalate" => {
            let args: LeadEscalateArgs = parse_args(arguments)?;
            let body = lead_escalation_body(args);
            client
                .post(
                    &format!("/api/work-packages/{work_package_id}/escalate"),
                    Some(&body),
                )
                .await
                .map_err(backend)
        }
        _ => unreachable!("lead tool allowlist checked above"),
    }
}

async fn lead_get_context(client: &ApiClient, binding: &LeadBinding) -> Result<Value, ToolError> {
    let work_package_id = binding.work_package_id;
    let work_package = client
        .get(&format!("/api/work-packages/{work_package_id}"))
        .await
        .map_err(backend)?;
    let initiative_id = work_package
        .get("initiative_id")
        .and_then(Value::as_i64)
        .ok_or_else(|| {
            backend(ClientError::Decode(
                "work package response is missing initiative_id".into(),
            ))
        })?;
    let initiative = client
        .get(&format!("/api/initiatives/{initiative_id}"))
        .await
        .map_err(backend)?;
    let latest_handoff = match client
        .get(&format!(
            "/api/work-packages/{work_package_id}/handoffs/latest"
        ))
        .await
    {
        Ok(handoff) => handoff,
        Err(ClientError::Http { status: 404, .. }) => Value::Null,
        Err(error) => return Err(backend(error)),
    };
    let timeline = client
        .get(&format!("/api/work-packages/{work_package_id}/timeline"))
        .await
        .map_err(backend)?;
    let feedback = select_feedback(&timeline);
    Ok(json!({
        "work_package": work_package,
        "blueprint": {
            "read_only": true,
            "initiative_id": initiative.get("id").cloned().unwrap_or(Value::Null),
            "initiative_code": initiative.get("code").cloned().unwrap_or(Value::Null),
            "initiative_title": initiative.get("title").cloned().unwrap_or(Value::Null),
            "version": initiative.get("blueprint_version").cloned().unwrap_or(Value::Null),
            "locked": initiative.get("blueprint_locked").cloned().unwrap_or(Value::Null),
            "markdown": initiative.get("blueprint_markdown").cloned().unwrap_or(Value::Null),
        },
        "latest_handoff": latest_handoff,
        "feedback": feedback,
    }))
}

fn schema_object(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

pub fn definitions(role: McpRole) -> Vec<Value> {
    match role {
        McpRole::Architect => architect_definitions(),
        McpRole::Lead => lead_definitions(),
    }
}

fn architect_definitions() -> Vec<Value> {
    let work_package_item = json!({
        "type": "object",
        "properties": {
            "code": { "type": "string", "description": "Optional unique code such as WP-001; auto-allocated when omitted" },
            "title": { "type": "string" },
            "description": { "type": "string" },
            "scope": { "type": "string" },
            "non_goals": { "type": "string" },
            "verify_cmd": { "type": ["string", "null"] },
            "is_high_risk": { "type": "boolean" },
            "depends_on": { "type": "array", "items": { "type": "string" } }
        },
        "required": ["title"],
        "additionalProperties": false
    });
    vec![
        json!({
            "name": "hub_create_initiative",
            "description": "Create a new Agent Hub initiative with its blueprint and optional concurrency cap.",
            "inputSchema": schema_object(json!({
                "code": { "type": "string", "description": "Optional initiative code; auto-allocated when omitted" },
                "title": { "type": "string" },
                "repo_path": { "type": "string", "description": "Absolute path to the target Git repository" },
                "base_branch": { "type": "string" },
                "integration_branch": { "type": "string" },
                "blueprint_markdown": { "type": "string" },
                "max_concurrency": { "type": "integer", "minimum": 1 },
                "profile_id": { "type": "string", "description": "Optional workflow profile id or display name to snapshot onto the initiative" },
                "delivery_harnesses": {
                    "type": "array",
                    "minItems": 1,
                    "items": { "type": "string", "enum": ["antigravity", "dsh_desktop", "claude_code", "codex_cli", "pi_agent"] },
                    "description": "Optional allowed delivery-seat harnesses; overrides the profile's delivery_harnesses when both are given"
                }
            }), &["title", "repo_path", "base_branch", "blueprint_markdown"])
        }),
        json!({
            "name": "hub_upsert_work_packages",
            "description": "Create-only atomic batch: inserts a batch of new work packages with dependency edges, or fails without creating anything. It does not update existing packages; duplicate codes return HTTP 409 Conflict.",
            "inputSchema": schema_object(json!({
                "initiative_id": { "type": "integer" },
                "work_packages": { "type": "array", "minItems": 1, "items": work_package_item }
            }), &["initiative_id", "work_packages"])
        }),
        json!({
            "name": "hub_get_initiative",
            "description": "Read an initiative, including its blueprint and status.",
            "inputSchema": schema_object(json!({
                "id": { "type": "integer" }
            }), &["id"])
        }),
        json!({
            "name": "hub_lock_blueprint",
            "description": "Lock an initiative's blueprint and start scheduling its draft work packages.",
            "inputSchema": schema_object(json!({
                "id": { "type": "integer" }
            }), &["id"])
        }),
        json!({
            "name": "hub_list_work_packages",
            "description": "List work packages. Pass initiative_id to filter to one initiative; omit it to list all work packages.",
            "inputSchema": schema_object(json!({
                "initiative_id": { "type": "integer" }
            }), &[])
        }),
        json!({
            "name": "hub_get_work_package",
            "description": "Read a work package, including status, counters, dependencies, and worktree binding.",
            "inputSchema": schema_object(json!({
                "id": { "type": "integer" }
            }), &["id"])
        }),
        json!({
            "name": "hub_get_work_package_timeline",
            "description": "Read a compact work package timeline: the latest submission evidence payload plus the last N chronological timeline events. Limit defaults to 20 and is capped at 100.",
            "inputSchema": schema_object(json!({
                "work_package_id": { "type": "integer" },
                "limit": { "type": "integer", "minimum": 0, "maximum": 100, "default": 20 }
            }), &["work_package_id"])
        }),
        json!({
            "name": "hub_review_work_package",
            "description": "Review a work package. Approve merges when the Git gate engine is available; reject opens the next round or raises the rework redline.",
            "inputSchema": schema_object(json!({
                "work_package_id": { "type": "integer" },
                "decision": { "type": "string", "enum": ["approve", "reject"] },
                "comment": { "type": "string" }
            }), &["work_package_id", "decision"])
        }),
        json!({
            "name": "hub_create_decision",
            "description": "Raise a human decision. Default kind is blueprint_boundary; execution_anomaly and high_risk are also accepted.",
            "inputSchema": schema_object(json!({
                "work_package_id": { "type": "integer" },
                "kind": { "type": "string", "enum": ["blueprint_boundary", "execution_anomaly", "high_risk"] },
                "background": { "type": "string" },
                "options": { "type": "array", "items": { "type": "string" } },
                "architect_advice": { "type": "string" },
                "seat": { "type": "string", "enum": ["architect", "lead"] },
                "anomaly": { "type": "string", "enum": ["error", "blocked", "timeout"] },
                "detail": { "type": "string" },
                "reason": { "type": "string" }
            }), &["work_package_id"])
        }),
        json!({
            "name": "hub_list_decisions",
            "description": "List decisions, optionally filtered by status, work package or owner tier.",
            "inputSchema": schema_object(json!({
                "status": { "type": "string", "enum": ["OPEN", "RESOLVED"] },
                "work_package_id": { "type": "integer" },
                "owner_tier": { "type": "string", "enum": ["HUMAN", "ARCHITECT"] }
            }), &[])
        }),
        json!({
            "name": "hub_handle_technical_decision",
            "description": "Architect seat handling of an ARCHITECT-tier technical decision: retry the work package with guidance (RESET_RETRIES_AND_CONTINUE, requires comment) or escalate the decision to the owner with a human-friendly brief. Human-only triggers and decisions over the intervention limit are rejected with HTTP 403.",
            "inputSchema": schema_object(json!({
                "decision_id": { "type": "integer" },
                "action": { "type": "string", "enum": ["retry_with_guidance", "escalate_to_human"] },
                "comment": { "type": "string" },
                "human_summary": { "type": "string" },
                "impact": { "type": "string" },
                "why_human": { "type": "string" },
                "options": { "type": "array", "items": { "type": "string" } },
                "architect_advice": { "type": "string" }
            }), &["decision_id", "action"])
        }),
        json!({
            "name": "hub_complete_initiative",
            "description": "Close an initiative after all work packages are DONE/CANCELLED and no decisions remain open, with Git fallback cleanup.",
            "inputSchema": schema_object(json!({
                "id": { "type": "integer" }
            }), &["id"])
        }),
        json!({
            "name": "hub_list_profiles",
            "description": "List the stored workflow profiles (named formations of one reviewer seat plus one or more delivery seats) from GET /api/harness/profiles.",
            "inputSchema": schema_object(json!({}), &[])
        }),
    ]
}

/// The four hard-bound delivery tools. Their schemas are isomorphic with
/// pi-hub-bridge: no work_package_id / session_id / source_session_id and
/// `additionalProperties: false` everywhere, so binding ids can never be
/// forged through tool arguments.
fn lead_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "hub_get_context",
            "description": "Read the Agent Hub work package bound to this lead MCP process: package details, the read-only blueprint, the latest handoff, and the latest review rejection, gate failure, merge conflict, and decision feedback.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        }),
        json!({
            "name": "hub_submit",
            "description": "Submit the bound work package to the Agent Hub mechanical gate. Returns the gate outcome, real evidence, the updated work package, and an optional escalation decision.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "summary": {
                        "type": "string",
                        "description": "Concise delivery summary for this submission."
                    }
                },
                "required": ["summary"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "hub_save_handoff",
            "description": "Save a structured handoff for the bound Agent Hub work package. The Hub archives the calling delivery session as ROTATED in the same transaction so a successor session can continue from the handoff.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "progress_summary": {
                        "type": "string",
                        "description": "What has been completed and where the work currently stands."
                    },
                    "changed_files": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Files already changed or created in the worktree."
                    },
                    "key_decisions": {
                        "type": "string",
                        "description": "Important implementation choices, tradeoffs, and constraints discovered."
                    },
                    "remaining_risks": {
                        "type": "string",
                        "description": "Open risks, known failures, or unresolved questions."
                    },
                    "next_actions": {
                        "type": "string",
                        "description": "Concrete ordered steps for the successor delivery session."
                    }
                },
                "required": ["progress_summary", "next_actions"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "hub_escalate",
            "description": "Escalate the bound work package to its owner: blueprint gap or out-of-bounds decision (default), execution anomaly, or high-risk notice. Returns the created Agent Hub decision.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "kind": {
                        "type": "string",
                        "enum": ["blueprint_boundary", "execution_anomaly", "high_risk"],
                        "description": "Decision kind. Defaults to blueprint_boundary when omitted."
                    },
                    "background": {
                        "type": "string",
                        "description": "For blueprint_boundary: why the blueprint is insufficient; for anomaly/high_risk it is a fallback for detail/reason."
                    },
                    "options": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Blueprint-boundary candidate options for the owner."
                    },
                    "architect_advice": {
                        "type": "string",
                        "description": "Blueprint-boundary recommendation from the delivery seat (lead) submitting the escalation: the suggested option and its tradeoff for the owner."
                    },
                    "anomaly": {
                        "type": "string",
                        "enum": ["error", "blocked", "timeout"],
                        "description": "Anomaly category for execution_anomaly. Defaults to error."
                    },
                    "detail": {
                        "type": "string",
                        "description": "Concrete execution anomaly detail when kind is execution_anomaly."
                    },
                    "reason": {
                        "type": "string",
                        "description": "Reason for a high_risk escalation."
                    }
                },
                "additionalProperties": false
            }
        }),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::McpOptions;
    use std::collections::BTreeSet;

    fn tool<'a>(tools: &'a [Value], name: &str) -> &'a Value {
        tools
            .iter()
            .find(|tool| tool["name"] == name)
            .unwrap_or_else(|| panic!("missing tool {name}"))
    }

    #[test]
    fn mcp_lead_definitions_expose_only_four_hard_bound_tools() {
        let tools = definitions(McpRole::Lead);
        let names: Vec<&str> = tools
            .iter()
            .map(|tool| tool["name"].as_str().expect("tool name"))
            .collect();
        assert_eq!(names, LEAD_TOOL_NAMES);
        assert_eq!(names.len(), 4);

        for tool in &tools {
            let name = tool["name"].as_str().unwrap();
            let schema = &tool["inputSchema"];
            assert_eq!(schema["type"], "object", "{name}");
            assert_eq!(schema["additionalProperties"], false, "{name}");
            let properties = schema["properties"]
                .as_object()
                .unwrap_or_else(|| panic!("{name} properties must be an object"));
            for forbidden in ["work_package_id", "session_id", "source_session_id", "id"] {
                assert!(
                    !properties.contains_key(forbidden),
                    "{name} must not expose {forbidden}"
                );
            }
            // The raw schema must not mention binding fields anywhere either.
            let rendered = serde_json::to_string(schema).unwrap();
            for forbidden in ["work_package_id", "session_id", "source_session_id"] {
                assert!(
                    !rendered.contains(forbidden),
                    "{name} schema leaks {forbidden}: {rendered}"
                );
            }
        }

        let context = tool(&tools, "hub_get_context");
        assert_eq!(context["inputSchema"]["properties"], json!({}));
        assert!(context["inputSchema"].get("required").is_none());

        let submit = tool(&tools, "hub_submit");
        assert_eq!(submit["inputSchema"]["required"], json!(["summary"]));
        assert_eq!(
            submit["inputSchema"]["properties"]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            vec!["summary"]
        );

        let handoff = tool(&tools, "hub_save_handoff");
        assert_eq!(
            handoff["inputSchema"]["required"],
            json!(["progress_summary", "next_actions"])
        );
        let handoff_properties: BTreeSet<&str> = handoff["inputSchema"]["properties"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            handoff_properties,
            BTreeSet::from([
                "progress_summary",
                "changed_files",
                "key_decisions",
                "remaining_risks",
                "next_actions"
            ])
        );
        assert_eq!(
            handoff["inputSchema"]["properties"]["changed_files"]["items"],
            json!({"type": "string"})
        );

        let escalate = tool(&tools, "hub_escalate");
        assert!(escalate["inputSchema"].get("required").is_none());
        let escalate_properties: BTreeSet<&str> = escalate["inputSchema"]["properties"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            escalate_properties,
            BTreeSet::from([
                "kind",
                "background",
                "options",
                "architect_advice",
                "anomaly",
                "detail",
                "reason"
            ])
        );
        assert_eq!(
            escalate["inputSchema"]["properties"]["kind"]["enum"],
            json!(["blueprint_boundary", "execution_anomaly", "high_risk"])
        );
        assert_eq!(
            escalate["inputSchema"]["properties"]["anomaly"]["enum"],
            json!(["error", "blocked", "timeout"])
        );
    }

    #[test]
    fn mcp_architect_definitions_expose_thirteen_tools_with_profile_arguments() {
        let tools = definitions(McpRole::Architect);
        assert_eq!(tools.len(), 13);
        let names: Vec<&str> = tools
            .iter()
            .map(|tool| tool["name"].as_str().expect("tool name"))
            .collect();
        assert_eq!(
            names,
            vec![
                "hub_create_initiative",
                "hub_upsert_work_packages",
                "hub_get_initiative",
                "hub_lock_blueprint",
                "hub_list_work_packages",
                "hub_get_work_package",
                "hub_get_work_package_timeline",
                "hub_review_work_package",
                "hub_create_decision",
                "hub_list_decisions",
                "hub_handle_technical_decision",
                "hub_complete_initiative",
                "hub_list_profiles",
            ]
        );
        let profiles = tool(&tools, "hub_list_profiles");
        assert_eq!(
            profiles["inputSchema"],
            json!({
                "type": "object",
                "properties": {},
                "required": [],
                "additionalProperties": false
            })
        );
        let create = tool(&tools, "hub_create_initiative");
        let create_properties = create["inputSchema"]["properties"]
            .as_object()
            .expect("create initiative properties");
        assert!(create_properties.contains_key("profile_id"));
        assert!(create_properties.contains_key("delivery_harnesses"));
        assert_eq!(
            create["inputSchema"]["required"],
            json!(["title", "repo_path", "base_branch", "blueprint_markdown"])
        );
        assert_eq!(
            create_properties["delivery_harnesses"]["items"]["enum"],
            json!(["antigravity", "dsh_desktop", "claude_code", "codex_cli", "pi_agent"])
        );
        let review = tool(&tools, "hub_review_work_package");
        assert_eq!(
            review["inputSchema"]["required"],
            json!(["work_package_id", "decision"])
        );
        let timeline = tool(&tools, "hub_get_work_package_timeline");
        assert_eq!(
            timeline["inputSchema"]["properties"]["limit"]["default"],
            20
        );
        assert_eq!(
            timeline["inputSchema"]["properties"]["limit"]["maximum"],
            100
        );
    }

    #[tokio::test]
    async fn mcp_lead_denies_review_and_unknown_tools_before_http() {
        // Port 1 is unreachable; any leaked HTTP call would surface as a
        // Backend error instead of the JSON-RPC InvalidParams rejection.
        let client = ApiClient::new("http://127.0.0.1:1").expect("api client");
        let binding = LeadBinding {
            work_package_id: 41,
            session_id: Some("sid-bound".into()),
        };
        for name in [
            "hub_review_work_package",
            "hub_create_initiative",
            "hub_handle_technical_decision",
            "hub_upsert_work_packages",
            "hub_get_work_package",
            "hub_list_work_packages",
            "hub_get_initiative",
            "hub_lock_blueprint",
            "hub_get_work_package_timeline",
            "hub_create_decision",
            "hub_list_decisions",
            "hub_complete_initiative",
            "hub_list_profiles",
            "hub_unknown_tool",
        ] {
            let error = call_tool(&client, McpRole::Lead, Some(&binding), name, json!({}))
                .await
                .expect_err("non-lead tool must be rejected");
            match error {
                ToolError::InvalidParams(message) => {
                    assert!(message.contains("not available in lead role"), "{message}");
                    assert!(message.contains(name), "{message}");
                }
                other => panic!("expected InvalidParams for {name}, got {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn mcp_lead_rejects_forged_binding_arguments_before_http() {
        let client = ApiClient::new("http://127.0.0.1:1").expect("api client");
        let binding = LeadBinding {
            work_package_id: 41,
            session_id: Some("sid-bound".into()),
        };
        let cases = [
            ("hub_get_context", json!({"work_package_id": 7})),
            ("hub_get_context", json!({"session_id": "forged"})),
            ("hub_submit", json!({"summary": "x", "work_package_id": 7})),
            (
                "hub_submit",
                json!({"summary": "x", "source_session_id": "forged"}),
            ),
            (
                "hub_save_handoff",
                json!({
                    "progress_summary": "p",
                    "next_actions": "n",
                    "source_session_id": "forged"
                }),
            ),
            (
                "hub_save_handoff",
                json!({
                    "progress_summary": "p",
                    "next_actions": "n",
                    "session_id": "forged"
                }),
            ),
            (
                "hub_escalate",
                json!({"kind": "high_risk", "reason": "r", "work_package_id": 7}),
            ),
            (
                "hub_escalate",
                json!({"kind": "high_risk", "reason": "r", "session_id": "forged"}),
            ),
            ("hub_submit", json!({})),
            ("hub_save_handoff", json!({"progress_summary": "p"})),
        ];
        for (name, arguments) in cases {
            let error = call_tool(
                &client,
                McpRole::Lead,
                Some(&binding),
                name,
                arguments.clone(),
            )
            .await
            .expect_err(&format!("expected rejection for {name} {arguments}"));
            match error {
                ToolError::InvalidParams(message) => {
                    assert!(
                        message.contains("invalid tool arguments"),
                        "{name}: {message}"
                    );
                }
                other => panic!("expected InvalidParams for {name}, got {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn mcp_lead_save_handoff_requires_bound_session_id() {
        let client = ApiClient::new("http://127.0.0.1:1").expect("api client");
        let binding = LeadBinding {
            work_package_id: 41,
            session_id: None,
        };
        let error = call_tool(
            &client,
            McpRole::Lead,
            Some(&binding),
            "hub_save_handoff",
            json!({"progress_summary": "p", "next_actions": "n"}),
        )
        .await
        .expect_err("missing bound session id must be rejected");
        match error {
            ToolError::InvalidParams(message) => {
                assert!(message.contains("no bound session id"), "{message}");
                assert!(message.contains("AGENT_HUB_SESSION_ID"), "{message}");
            }
            other => panic!("expected InvalidParams, got {other:?}"),
        }
    }

    #[test]
    fn mcp_lead_escalation_body_matches_pi_bridge_contract() {
        let blueprint = lead_escalation_body(LeadEscalateArgs {
            kind: Some("blueprint_boundary".into()),
            background: Some("gap".into()),
            options: Some(vec!["A".into(), "B".into()]),
            architect_advice: Some("pick B".into()),
            ..LeadEscalateArgs::default()
        });
        assert_eq!(
            blueprint,
            json!({
                "kind": "blueprint_boundary",
                "seat": "lead",
                "background": "gap",
                "options": ["A", "B"],
                "architect_advice": "pick B"
            })
        );

        let default = lead_escalation_body(LeadEscalateArgs::default());
        assert_eq!(
            default,
            json!({
                "kind": "blueprint_boundary",
                "seat": "lead",
                "background": "",
                "options": [],
                "architect_advice": ""
            })
        );

        let anomaly = lead_escalation_body(LeadEscalateArgs {
            kind: Some("execution_anomaly".into()),
            background: Some("tool crashed".into()),
            ..LeadEscalateArgs::default()
        });
        assert_eq!(
            anomaly,
            json!({
                "kind": "execution_anomaly",
                "anomaly": "error",
                "detail": "tool crashed"
            })
        );
        let anomaly_explicit = lead_escalation_body(LeadEscalateArgs {
            kind: Some("execution_anomaly".into()),
            anomaly: Some("blocked".into()),
            detail: Some("waiting on fixture".into()),
            background: Some("ignored".into()),
            ..LeadEscalateArgs::default()
        });
        assert_eq!(
            anomaly_explicit,
            json!({
                "kind": "execution_anomaly",
                "anomaly": "blocked",
                "detail": "waiting on fixture"
            })
        );

        let high_risk = lead_escalation_body(LeadEscalateArgs {
            kind: Some("high_risk".into()),
            background: Some("touches schema".into()),
            reason: Some("needs owner release".into()),
            ..LeadEscalateArgs::default()
        });
        assert_eq!(
            high_risk,
            json!({
                "kind": "high_risk",
                "reason": "needs owner release"
            })
        );
    }

    #[test]
    fn mcp_lead_feedback_filters_event_types_and_caps_at_twelve() {
        let mut timeline = vec![
            json!({"id": 1, "event_type": "work_package_created", "payload": {}}),
            json!({"id": 2, "event_type": "gate_passed", "payload": {}}),
            json!({"id": 3, "event_type": "submission_received", "payload": {}}),
            json!({"id": 4, "event_type": "handoff_saved", "payload": {}}),
        ];
        for index in 0..18 {
            let event_type = if index % 2 == 0 {
                "review_rejected"
            } else {
                "gate_failed"
            };
            timeline.push(json!({
                "id": 100 + index,
                "event_type": event_type,
                "payload": {"index": index}
            }));
        }
        timeline.push(json!({"id": 200, "event_type": "merge_conflict", "payload": {}}));
        timeline.push(json!({"id": 201, "event_type": "decision_created", "payload": {}}));
        timeline.push(json!({"id": 202, "event_type": "decision_resolved", "payload": {}}));
        let feedback = select_feedback(&Value::Array(timeline));
        assert_eq!(feedback.len(), 12);
        assert_eq!(feedback[0]["id"], 109);
        assert_eq!(feedback[9]["event_type"], "merge_conflict");
        assert_eq!(feedback[10]["event_type"], "decision_created");
        assert_eq!(feedback[11]["event_type"], "decision_resolved");
        assert!(feedback.iter().all(|event| {
            FEEDBACK_EVENT_TYPES.contains(&event["event_type"].as_str().unwrap())
        }));

        assert!(select_feedback(&json!({"not": "an array"})).is_empty());
        assert!(select_feedback(&json!([])).is_empty());
    }

    #[test]
    fn mcp_options_expose_bound_client_kind() {
        assert_eq!(
            McpOptions::from_parts(McpRole::Lead, Some(1), None)
                .unwrap()
                .client_kind(),
            "mcp-lead"
        );
        assert_eq!(
            McpOptions::from_parts(McpRole::Architect, None, None)
                .unwrap()
                .client_kind(),
            "mcp-architect"
        );
    }
}
