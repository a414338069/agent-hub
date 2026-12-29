use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::cli::client::{ApiClient, ClientError};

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
}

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
    name: &str,
    arguments: Value,
) -> Result<Value, ToolError> {
    if !arguments.is_object() {
        return Err(invalid("tools/call arguments must be a JSON object"));
    }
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
            });
            client
                .post("/api/initiatives", Some(&body))
                .await
                .map_err(backend)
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
                        return Err(invalid(
                            "comment is required for retry_with_guidance",
                        ));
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

fn schema_object(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

pub fn definitions() -> Vec<Value> {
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
                "max_concurrency": { "type": "integer", "minimum": 1 }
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
    ]
}
