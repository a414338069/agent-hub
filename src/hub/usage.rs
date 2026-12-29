//! Two-seat token usage ledger and the read-only Antigravity transcript
//! collector.
//!
//! Reports are upserted idempotently by
//! `(initiative_id, COALESCE(work_package_id, 0), seat, session_id, model)`.
//! The aggregator keeps cumulative four-bucket consumption separate from the
//! per-session peak context waterline.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde_json::Value;

use super::{
    Hub, load_initiative, load_work_packages_for_initiative, now_millis, require_non_empty,
};
use crate::error::HubError;
use crate::model::*;

const USAGE_COLUMNS: &str = "id, initiative_id, work_package_id, seat, session_id, harness, model, \
    input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, context_peak_tokens, \
    turns_count, source, updated_at";

/// Attributable architect actions; every other step is initiative overhead.
const ATTRIBUTED_TOOLS: [&str; 3] = [
    "hub_get_work_package",
    "hub_review_work_package",
    "hub_handle_technical_decision",
];

/// Bound the auto-scan cost: inspect only the most recently modified
/// transcripts, newest first.
const MAX_AUTO_SCAN: usize = 50;

/// Aggregation bucket for ledger rows without a harness attribution (NULL).
const UNKNOWN_HARNESS: &str = "unknown";

fn int_to_i64(field: &str, value: u64) -> Result<i64, HubError> {
    i64::try_from(value)
        .map_err(|_| HubError::Validation(format!("{field} exceeds SQLite INTEGER range")))
}

fn map_usage_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<UsageLedgerEntry> {
    let input: i64 = row.get(7)?;
    let output: i64 = row.get(8)?;
    let cache_read: i64 = row.get(9)?;
    let cache_write: i64 = row.get(10)?;
    let context_peak: i64 = row.get(11)?;
    let turns: i64 = row.get(12)?;
    Ok(UsageLedgerEntry {
        id: row.get(0)?,
        initiative_id: row.get(1)?,
        work_package_id: row.get(2)?,
        seat: row.get(3)?,
        session_id: row.get(4)?,
        harness: row.get::<_, Option<String>>(5)?,
        model: row.get(6)?,
        input_tokens: input.max(0) as u64,
        output_tokens: output.max(0) as u64,
        cache_read_tokens: cache_read.max(0) as u64,
        cache_write_tokens: cache_write.max(0) as u64,
        context_peak_tokens: context_peak.max(0) as u64,
        turns_count: turns.max(0) as u64,
        source: row.get(13)?,
        updated_at: row.get(14)?,
    })
}

fn load_usage_rows(
    conn: &rusqlite::Connection,
    initiative_id: i64,
) -> Result<Vec<UsageLedgerEntry>, HubError> {
    let sql = format!(
        "SELECT {USAGE_COLUMNS} FROM token_usage_ledger
          WHERE initiative_id = ?1 ORDER BY id"
    );
    let mut statement = conn.prepare_cached(&sql)?;
    let rows = statement.query_map(params![initiative_id], map_usage_row)?;
    let mut entries = Vec::new();
    for row in rows {
        entries.push(row?);
    }
    Ok(entries)
}

fn load_usage_entry_by_key(
    conn: &rusqlite::Connection,
    initiative_id: i64,
    work_package_id: Option<i64>,
    seat: Seat,
    session_id: &str,
    model: &str,
) -> Result<Option<UsageLedgerEntry>, HubError> {
    let sql = format!(
        "SELECT {USAGE_COLUMNS} FROM token_usage_ledger
          WHERE initiative_id = ?1
            AND COALESCE(work_package_id, 0) = COALESCE(?2, 0)
            AND seat = ?3 AND session_id = ?4 AND model = ?5"
    );
    let entry = conn
        .query_row(
            &sql,
            params![initiative_id, work_package_id, seat.as_str(), session_id, model],
            map_usage_row,
        )
        .optional()?;
    Ok(entry)
}

#[allow(clippy::too_many_arguments)]
fn upsert_usage_row(
    conn: &rusqlite::Connection,
    initiative_id: i64,
    work_package_id: Option<i64>,
    seat: Seat,
    session_id: &str,
    harness: Option<&str>,
    model: &str,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
    context_peak_tokens: u64,
    turns_count: u64,
    source: &str,
    updated_at: i64,
) -> Result<(), HubError> {
    conn.execute(
        "INSERT INTO token_usage_ledger
            (initiative_id, work_package_id, seat, session_id, harness, model,
             input_tokens, output_tokens, cache_read_tokens, cache_write_tokens,
             context_peak_tokens, turns_count, source, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
         ON CONFLICT(initiative_id, COALESCE(work_package_id, 0), seat, session_id, model)
         DO UPDATE SET
             harness = COALESCE(excluded.harness, token_usage_ledger.harness),
             input_tokens = excluded.input_tokens,
             output_tokens = excluded.output_tokens,
             cache_read_tokens = excluded.cache_read_tokens,
             cache_write_tokens = excluded.cache_write_tokens,
             context_peak_tokens = excluded.context_peak_tokens,
             turns_count = excluded.turns_count,
             source = excluded.source,
             updated_at = excluded.updated_at",
        params![
            initiative_id,
            work_package_id,
            seat.as_str(),
            session_id,
            harness,
            model,
            int_to_i64("input_tokens", input_tokens)?,
            int_to_i64("output_tokens", output_tokens)?,
            int_to_i64("cache_read_tokens", cache_read_tokens)?,
            int_to_i64("cache_write_tokens", cache_write_tokens)?,
            int_to_i64("context_peak_tokens", context_peak_tokens)?,
            int_to_i64("turns_count", turns_count)?,
            source,
            updated_at,
        ],
    )?;
    Ok(())
}

impl Hub {
    /// Idempotently upsert one exact four-bucket usage report. Re-reporting
    /// the same key replaces the bucket values instead of adding to them.
    /// `harness` is optional: a missing/blank value is stored as NULL and an
    /// update without one keeps the previously recorded harness.
    pub fn report_usage(&mut self, report: UsageReport) -> Result<UsageLedgerEntry, HubError> {
        require_non_empty("session_id", &report.session_id)?;
        require_non_empty("model", &report.model)?;
        let harness = report
            .harness
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let source = if report.source.trim().is_empty() {
            "exact_events".to_owned()
        } else {
            report.source.trim().to_owned()
        };
        let initiative = load_initiative(&self.conn, report.initiative_id)?;
        if let Some(work_package_id) = report.work_package_id {
            let package = super::load_work_package(&self.conn, work_package_id)?;
            if package.initiative_id != initiative.id {
                return Err(HubError::Validation(format!(
                    "work package {work_package_id} does not belong to initiative {}",
                    initiative.id
                )));
            }
        }
        let now = now_millis();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        upsert_usage_row(
            &tx,
            report.initiative_id,
            report.work_package_id,
            report.seat,
            &report.session_id,
            harness,
            report.model.trim(),
            report.input_tokens,
            report.output_tokens,
            report.cache_read_tokens,
            report.cache_write_tokens,
            report.context_peak_tokens,
            report.turns_count,
            &source,
            now,
        )?;
        let entry = load_usage_entry_by_key(
            &tx,
            report.initiative_id,
            report.work_package_id,
            report.seat,
            &report.session_id,
            report.model.trim(),
        )?
        .ok_or_else(|| HubError::CorruptData("upserted usage ledger row is missing".into()))?;
        tx.commit()?;
        Ok(entry)
    }

    /// Aggregate one initiative's ledger: total, both seats, models, per-work-
    /// package (lead/architect split) and the work-package-less overhead.
    pub fn initiative_usage(&self, initiative_id: i64) -> Result<InitiativeUsage, HubError> {
        let initiative = load_initiative(&self.conn, initiative_id)?;
        let packages = load_work_packages_for_initiative(&self.conn, initiative.id)?;
        let rows = load_usage_rows(&self.conn, initiative.id)?;

        let total = UsageSummary::from_rows(rows.iter());
        let mut by_seat: BTreeMap<String, UsageSummary> = BTreeMap::new();
        by_seat.insert(Seat::Architect.as_str().to_owned(), UsageSummary::default());
        by_seat.insert(Seat::Lead.as_str().to_owned(), UsageSummary::default());
        for (seat, _) in [(Seat::Architect, ()), (Seat::Lead, ())] {
            let seat_rows: Vec<&UsageLedgerEntry> =
                rows.iter().filter(|row| row.seat == seat).collect();
            by_seat.insert(seat.as_str().to_owned(), UsageSummary::from_rows(seat_rows));
        }

        let mut models: BTreeSet<String> = BTreeSet::new();
        for row in &rows {
            models.insert(row.model.clone());
        }
        let mut by_model = BTreeMap::new();
        for model in models {
            let model_rows: Vec<&UsageLedgerEntry> =
                rows.iter().filter(|row| row.model == model).collect();
            by_model.insert(model, UsageSummary::from_rows(model_rows));
        }

        let mut harnesses: BTreeSet<String> = BTreeSet::new();
        for row in &rows {
            harnesses.insert(
                row.harness
                    .clone()
                    .unwrap_or_else(|| UNKNOWN_HARNESS.to_owned()),
            );
        }
        let mut by_harness = BTreeMap::new();
        for harness in harnesses {
            let harness_rows: Vec<&UsageLedgerEntry> = rows
                .iter()
                .filter(|row| row.harness.as_deref().unwrap_or(UNKNOWN_HARNESS) == harness.as_str())
                .collect();
            by_harness.insert(harness, UsageSummary::from_rows(harness_rows));
        }

        let mut by_work_package = Vec::with_capacity(packages.len());
        for package in packages {
            let package_rows: Vec<&UsageLedgerEntry> = rows
                .iter()
                .filter(|row| row.work_package_id == Some(package.id))
                .collect();
            let lead: Vec<&UsageLedgerEntry> = package_rows
                .iter()
                .copied()
                .filter(|row| row.seat == Seat::Lead)
                .collect();
            let architect: Vec<&UsageLedgerEntry> = package_rows
                .iter()
                .copied()
                .filter(|row| row.seat == Seat::Architect)
                .collect();
            by_work_package.push(UsageByWorkPackage {
                work_package_id: package.id,
                work_package_code: package.code,
                work_package_title: package.title,
                total: UsageSummary::from_rows(package_rows),
                lead: UsageSummary::from_rows(lead),
                architect: UsageSummary::from_rows(architect),
            });
        }

        let overhead_rows: Vec<&UsageLedgerEntry> = rows
            .iter()
            .filter(|row| row.work_package_id.is_none())
            .collect();
        let initiative_overhead = UsageSummary::from_rows(overhead_rows);

        Ok(InitiativeUsage {
            initiative_id: initiative.id,
            total,
            by_seat,
            by_model,
            by_harness,
            by_work_package,
            initiative_overhead,
        })
    }

    /// Collect architect usage from the default Antigravity brain directory.
    pub fn sync_architect_usage(
        &mut self,
        initiative_id: i64,
        conversation_id: Option<&str>,
    ) -> Result<SyncArchitectResult, HubError> {
        if let Some(conversation_id) = conversation_id {
            validate_conversation_id(conversation_id)?;
        }
        let root = antigravity_brain_root();
        match root {
            Some(root) => self.sync_architect_usage_at(initiative_id, conversation_id, &root),
            None => Ok(SyncArchitectResult {
                collected: false,
                initiative_id,
                conversations_scanned: 0,
                matched_conversations: Vec::new(),
                entries_written: 0,
                total: UsageSummary::default(),
                reason: Some(
                    "cannot locate the Antigravity brain directory (HOME/USERPROFILE unset)".into(),
                ),
            }),
        }
    }

    /// Read-only transcript parsing with an explicit brain root so tests never
    /// touch the real user profile. Nothing is written when no transcript with
    /// `hub_*` calls for this initiative is found (`collected: false`).
    pub fn sync_architect_usage_at(
        &mut self,
        initiative_id: i64,
        conversation_id: Option<&str>,
        brain_root: &Path,
    ) -> Result<SyncArchitectResult, HubError> {
        let initiative = load_initiative(&self.conn, initiative_id)?;
        let empty_result = |scanned: u32, reason: &str| SyncArchitectResult {
            collected: false,
            initiative_id: initiative.id,
            conversations_scanned: scanned,
            matched_conversations: Vec::new(),
            entries_written: 0,
            total: UsageSummary::default(),
            reason: Some(reason.to_owned()),
        };
        if let Some(conversation_id) = conversation_id {
            validate_conversation_id(conversation_id)?;
        }
        if !brain_root.is_dir() {
            return Ok(empty_result(
                0,
                &format!(
                    "Antigravity brain directory not found: {}",
                    brain_root.display()
                ),
            ));
        }
        let candidates: Vec<(String, PathBuf)> = match conversation_id {
            Some(conversation_id) => {
                let path = transcript_path(brain_root, conversation_id);
                if !path.is_file() {
                    return Ok(empty_result(
                        0,
                        &format!(
                            "transcript.jsonl not found for conversation {conversation_id}"
                        ),
                    ));
                }
                vec![(conversation_id.to_owned(), path)]
            }
            None => recent_transcripts(brain_root),
        };
        if candidates.is_empty() {
            return Ok(empty_result(
                0,
                "no Antigravity transcript.jsonl files were found",
            ));
        }

        let mut scanned = 0_u32;
        let mut matched_conversations: Vec<String> = Vec::new();
        // (conversation_id, work_package_id, model) -> aggregate
        let mut aggregates: BTreeMap<(String, Option<i64>, String), UsageAggregate> =
            BTreeMap::new();
        for (conversation, path) in candidates {
            let steps = match parse_transcript(&path) {
                Ok(steps) => steps,
                Err(_) => continue,
            };
            scanned = scanned.saturating_add(1);
            let references_initiative = steps.iter().any(|step| {
                step.tool_calls.iter().any(|call| {
                    is_hub_tool(&call.name)
                        && args_reference_initiative(&self.conn, &call.name, &call.args, initiative.id)
                            .unwrap_or(false)
                })
            });
            if !references_initiative {
                continue;
            }
            matched_conversations.push(conversation.clone());
            for step in &steps {
                let Some(usage) = step.usage else {
                    continue;
                };
                let model = if step.model.trim().is_empty() {
                    "unknown".to_owned()
                } else {
                    step.model.trim().to_owned()
                };
                let attributed = attributed_work_package(&self.conn, step, initiative.id)?;
                let aggregate = aggregates
                    .entry((conversation.clone(), attributed, model))
                    .or_default();
                aggregate.add(usage);
            }
        }
        if matched_conversations.is_empty() {
            return Ok(empty_result(
                scanned,
                &format!(
                    "no Antigravity transcript with hub_* calls for initiative {} was found",
                    initiative.id
                ),
            ));
        }

        let now = now_millis();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut entries_written = 0_u32;
        for ((conversation, work_package_id, model), aggregate) in &aggregates {
            upsert_usage_row(
                &tx,
                initiative.id,
                *work_package_id,
                Seat::Architect,
                conversation,
                Some("antigravity"),
                model,
                aggregate.input,
                aggregate.output,
                aggregate.cache_read,
                aggregate.cache_write,
                aggregate.context_peak,
                aggregate.turns,
                "antigravity_transcript",
                now,
            )?;
            entries_written = entries_written.saturating_add(1);
        }
        tx.commit()?;
        let rows = load_usage_rows(&self.conn, initiative.id)?;
        let total = UsageSummary::from_rows(rows.iter());
        Ok(SyncArchitectResult {
            collected: true,
            initiative_id: initiative.id,
            conversations_scanned: scanned,
            matched_conversations,
            entries_written,
            total,
            reason: None,
        })
    }
}

fn antigravity_brain_root() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("AGENT_HUB_ANTIGRAVITY_BRAIN_DIR") {
        if !dir.is_empty() {
            return Some(PathBuf::from(dir));
        }
    }
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    if home.is_empty() {
        return None;
    }
    Some(
        PathBuf::from(home)
            .join(".gemini")
            .join("antigravity")
            .join("brain"),
    )
}

fn validate_conversation_id(conversation_id: &str) -> Result<(), HubError> {
    let valid = !conversation_id.is_empty()
        && conversation_id.len() <= 128
        && conversation_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');
    if !valid {
        return Err(HubError::Validation(
            "conversation_id must be 1-128 ASCII letters, digits, '-' or '_'".into(),
        ));
    }
    Ok(())
}

fn transcript_path(brain_root: &Path, conversation_id: &str) -> PathBuf {
    brain_root
        .join(conversation_id)
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl")
}

fn recent_transcripts(brain_root: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(brain_root) else {
        return Vec::new();
    };
    let mut found: Vec<(String, PathBuf, SystemTime)> = Vec::new();
    for entry in entries.flatten() {
        let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
        if !is_dir {
            continue;
        }
        let conversation = entry.file_name().to_string_lossy().into_owned();
        let path = transcript_path(brain_root, &conversation);
        let Ok(metadata) = std::fs::metadata(&path) else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let modified = metadata.modified().unwrap_or(UNIX_EPOCH);
        found.push((conversation, path, modified));
    }
    found.sort_by(|left, right| right.2.cmp(&left.2));
    found.truncate(MAX_AUTO_SCAN);
    found
        .into_iter()
        .map(|(conversation, path, _)| (conversation, path))
        .collect()
}

#[derive(Debug, Clone, Copy, Default)]
struct StepUsage {
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
}

impl StepUsage {
    fn context_tokens(&self) -> u64 {
        self.input
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_write)
    }
}

#[derive(Debug, Default)]
struct UsageAggregate {
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
    context_peak: u64,
    turns: u64,
}

impl UsageAggregate {
    fn add(&mut self, usage: StepUsage) {
        self.input = self.input.saturating_add(usage.input);
        self.output = self.output.saturating_add(usage.output);
        self.cache_read = self.cache_read.saturating_add(usage.cache_read);
        self.cache_write = self.cache_write.saturating_add(usage.cache_write);
        self.context_peak = self.context_peak.max(usage.context_tokens());
        self.turns = self.turns.saturating_add(1);
    }
}

#[derive(Debug, Clone)]
struct ParsedToolCall {
    name: String,
    args: Value,
}

#[derive(Debug, Clone)]
struct ParsedStep {
    model: String,
    usage: Option<StepUsage>,
    tool_calls: Vec<ParsedToolCall>,
}

fn parse_transcript(path: &Path) -> std::io::Result<Vec<ParsedStep>> {
    let file = std::fs::File::open(path)?;
    let reader = BufReader::new(file);
    let mut steps = Vec::new();
    for line in reader.lines() {
        let Ok(line) = line else {
            continue;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        steps.push(parse_step(&value));
    }
    Ok(steps)
}

fn parse_step(value: &Value) -> ParsedStep {
    let model = value
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let usage = parse_step_usage(value);
    let mut tool_calls = Vec::new();
    let raw_calls = value
        .get("tool_calls")
        .or_else(|| value.get("toolCalls"))
        .and_then(Value::as_array);
    if let Some(raw_calls) = raw_calls {
        for call in raw_calls {
            let raw_name = call
                .get("name")
                .and_then(Value::as_str)
                .or_else(|| call.get("tool_name").and_then(Value::as_str))
                .or_else(|| {
                    call.pointer("/function/name")
                        .and_then(Value::as_str)
                })
                .unwrap_or("");
            if raw_name.is_empty() {
                continue;
            }
            let raw_args = call
                .get("args")
                .or_else(|| call.get("arguments"))
                .or_else(|| call.get("input"))
                .map(parse_args)
                .unwrap_or(Value::Null);
            let (name, args) = unwrap_lazy_mcp_call(raw_name, raw_args);
            if name.is_empty() {
                continue;
            }
            tool_calls.push(ParsedToolCall { name, args });
        }
    }
    ParsedStep {
        model,
        usage,
        tool_calls,
    }
}

fn unwrap_json_string(value: &Value) -> Option<String> {
    let text = value.as_str()?.trim();
    if text.is_empty() {
        return None;
    }
    if let Ok(inner) = serde_json::from_str::<String>(text) {
        let trimmed = inner.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    Some(text.to_owned())
}

/// Unwrap Antigravity's lazy-loaded MCP wrapper (`call_mcp_tool`) whose
/// `ToolName` may be double-JSON-encoded (`"\"hub_lock_blueprint\""`) and whose
/// `Arguments` may be a JSON string.
fn unwrap_lazy_mcp_call(name: &str, args: Value) -> (String, Value) {
    if name == "call_mcp_tool" || name.ends_with("_call_mcp_tool") {
        if let Value::Object(ref object) = args {
            let inner_name = object
                .get("ToolName")
                .or_else(|| object.get("tool_name"))
                .or_else(|| object.get("toolName"))
                .and_then(unwrap_json_string);
            if let Some(inner_name) = inner_name {
                let inner_args = object
                    .get("Arguments")
                    .or_else(|| object.get("arguments"))
                    .or_else(|| object.get("args"))
                    .map(parse_args)
                    .unwrap_or(Value::Null);
                return (inner_name, inner_args);
            }
        }
    }
    (name.to_owned(), args)
}

fn parse_args(value: &Value) -> Value {
    match value {
        Value::String(text) => serde_json::from_str::<Value>(text.trim()).unwrap_or(Value::Null),
        other => other.clone(),
    }
}

fn parse_step_usage(value: &Value) -> Option<StepUsage> {
    let mut containers: Vec<&Value> = vec![value];
    for key in ["usage", "token_usage", "usage_metadata"] {
        if let Some(nested) = value.get(key).filter(|nested| nested.is_object()) {
            containers.push(nested);
        }
    }
    for container in containers {
        let input = json_u64(
            container,
            &["input_tokens", "inputTokens", "prompt_tokens"],
        );
        let output = json_u64(
            container,
            &["output_tokens", "outputTokens", "completion_tokens"],
        );
        let cache_read = json_u64(
            container,
            &[
                "cache_read_tokens",
                "cacheReadTokens",
                "cache_read_input_tokens",
            ],
        );
        let cache_write = json_u64(
            container,
            &[
                "cache_write_tokens",
                "cacheWriteTokens",
                "cache_creation_input_tokens",
            ],
        );
        if input.is_some() || output.is_some() || cache_read.is_some() || cache_write.is_some() {
            return Some(StepUsage {
                input: input.unwrap_or(0),
                output: output.unwrap_or(0),
                cache_read: cache_read.unwrap_or(0),
                cache_write: cache_write.unwrap_or(0),
            });
        }
    }
    None
}

fn json_u64(value: &Value, keys: &[&str]) -> Option<u64> {
    for key in keys {
        let Some(raw) = value.get(*key) else {
            continue;
        };
        if let Some(number) = raw.as_u64() {
            return Some(number);
        }
        if let Some(number) = raw.as_f64() {
            if number >= 0.0 {
                return Some(number as u64);
            }
        }
        if let Some(number) = raw.as_str().and_then(|text| text.trim().parse::<u64>().ok()) {
            return Some(number);
        }
    }
    None
}

fn json_i64(value: &Value) -> Option<i64> {
    if let Some(number) = value.as_i64() {
        return Some(number);
    }
    let text = value.as_str()?.trim();
    if let Ok(number) = text.parse::<i64>() {
        return Some(number);
    }
    text.trim_matches('"').trim().parse::<i64>().ok()
}

/// True when the tool name contains a `hub_` segment at a boundary. Handles
/// both bare `hub_get_work_package` and MCP-prefixed names such as
/// `mcp_agent-hub_hub_get_work_package`, without matching `github_*`.
fn is_hub_tool(name: &str) -> bool {
    let bytes = name.as_bytes();
    let mut offset = 0;
    while let Some(position) = name[offset..].find("hub_") {
        let index = offset + position;
        if index == 0
            || matches!(
                bytes[index - 1],
                b'_' | b'-' | b':' | b'.' | b'/' | b' '
            )
        {
            return true;
        }
        offset = index + 1;
    }
    false
}

fn attributed_tool(name: &str) -> Option<&'static str> {
    ATTRIBUTED_TOOLS
        .iter()
        .copied()
        .find(|tool| name == *tool || name.ends_with(&format!("_{tool}")))
}

fn tool_uses_initiative_id(name: &str) -> bool {
    [
        "get_initiative",
        "lock_blueprint",
        "complete_initiative",
        "list_work_packages",
        "upsert_work_packages",
        "create_initiative",
    ]
    .iter()
    .any(|suffix| name.ends_with(suffix))
}

fn work_package_initiative(
    conn: &rusqlite::Connection,
    work_package_id: i64,
) -> Result<Option<i64>, HubError> {
    Ok(conn
        .query_row(
            "SELECT initiative_id FROM work_packages WHERE id = ?1",
            params![work_package_id],
            |row| row.get(0),
        )
        .optional()?)
}

fn decision_work_package(
    conn: &rusqlite::Connection,
    decision_id: i64,
) -> Result<Option<i64>, HubError> {
    Ok(conn
        .query_row(
            "SELECT work_package_id FROM decisions WHERE id = ?1",
            params![decision_id],
            |row| row.get(0),
        )
        .optional()?)
}

fn resolve_tool_work_package(
    conn: &rusqlite::Connection,
    tool: &str,
    args: &Value,
) -> Result<Option<i64>, HubError> {
    let object = match args {
        Value::Object(object) => object,
        _ => return Ok(None),
    };
    if tool == "hub_handle_technical_decision" {
        let Some(decision_id) = object
            .get("decision_id")
            .or_else(|| object.get("id"))
            .and_then(json_i64)
        else {
            return Ok(None);
        };
        return decision_work_package(conn, decision_id);
    }
    let Some(work_package_id) = object
        .get("work_package_id")
        .or_else(|| object.get("work_package"))
        .or_else(|| object.get("id"))
        .and_then(json_i64)
    else {
        return Ok(None);
    };
    Ok(match work_package_initiative(conn, work_package_id)? {
        Some(_) => Some(work_package_id),
        None => None,
    })
}

fn args_reference_initiative(
    conn: &rusqlite::Connection,
    tool: &str,
    args: &Value,
    initiative_id: i64,
) -> Result<bool, HubError> {
    let Value::Object(object) = args else {
        return Ok(false);
    };
    if let Some(value) = object
        .get("initiative_id")
        .or_else(|| object.get("initiative"))
        .and_then(json_i64)
    {
        if value == initiative_id {
            return Ok(true);
        }
    }
    if let Some(work_package_id) = object
        .get("work_package_id")
        .or_else(|| object.get("work_package"))
        .and_then(json_i64)
    {
        if work_package_initiative(conn, work_package_id)? == Some(initiative_id) {
            return Ok(true);
        }
    }
    if let Some(decision_id) = object.get("decision_id").and_then(json_i64) {
        if let Some(work_package_id) = decision_work_package(conn, decision_id)? {
            if work_package_initiative(conn, work_package_id)? == Some(initiative_id) {
                return Ok(true);
            }
        }
    }
    if let Some(id) = object.get("id").and_then(json_i64) {
        if tool_uses_initiative_id(tool) {
            if id == initiative_id {
                return Ok(true);
            }
        } else if work_package_initiative(conn, id)? == Some(initiative_id) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The work package a single step is attributed to. A step is attributed only
/// when all of its attributable hub calls resolve to one unique work package;
/// otherwise the step is initiative-level overhead (`None`).
fn attributed_work_package(
    conn: &rusqlite::Connection,
    step: &ParsedStep,
    initiative_id: i64,
) -> Result<Option<i64>, HubError> {
    let mut referenced: HashSet<i64> = HashSet::new();
    for call in &step.tool_calls {
        let Some(tool) = attributed_tool(&call.name) else {
            continue;
        };
        if let Some(work_package_id) = resolve_tool_work_package(conn, tool, &call.args)? {
            referenced.insert(work_package_id);
        }
    }
    if referenced.len() != 1 {
        return Ok(None);
    }
    let work_package_id = referenced.into_iter().next().expect("one element");
    if work_package_initiative(conn, work_package_id)? == Some(initiative_id) {
        Ok(Some(work_package_id))
    } else {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use serde_json::json;

    use super::*;
    use crate::{HubConfig, NewInitiative, NewWorkPackage};

    fn fixture() -> (tempfile::TempDir, Hub, Initiative, WorkPackage) {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut hub = Hub::in_memory(HubConfig::default()).expect("in-memory hub");
        let initiative = hub
            .create_initiative(NewInitiative::new(
                "usage fixture",
                dir.path().to_string_lossy(),
                "main",
                "# usage fixture",
            ))
            .expect("initiative");
        hub.lock_blueprint(initiative.id).expect("lock blueprint");
        let package = hub
            .create_work_packages(
                initiative.id,
                vec![NewWorkPackage::coded("WP-U1", "usage package")],
            )
            .expect("package")
            .remove(0);
        hub.claim_work_package(package.id).expect("claim");
        (dir, hub, initiative, package)
    }

    fn write_transcript(root: &Path, conversation: &str, lines: &[Value]) {
        let path = transcript_path(root, conversation);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        let mut file = std::fs::File::create(path).expect("create transcript");
        for line in lines {
            writeln!(file, "{}", serde_json::to_string(line).expect("json"))
                .expect("write line");
        }
    }

    fn report(
        initiative_id: i64,
        work_package_id: Option<i64>,
        seat: Seat,
        session_id: &str,
        harness: Option<&str>,
        model: &str,
        input: u64,
        output: u64,
        cache_read: u64,
        cache_write: u64,
        context_peak: u64,
        turns: u64,
    ) -> UsageReport {
        UsageReport {
            initiative_id,
            work_package_id,
            seat,
            session_id: session_id.to_owned(),
            harness: harness.map(str::to_owned),
            model: model.to_owned(),
            input_tokens: input,
            output_tokens: output,
            cache_read_tokens: cache_read,
            cache_write_tokens: cache_write,
            context_peak_tokens: context_peak,
            turns_count: turns,
            source: "exact_events".to_owned(),
        }
    }

    #[test]
    fn usage_report_upserts_idempotently_and_aggregates_two_seats() {
        let (_dir, mut hub, initiative, package) = fixture();
        let first = hub
            .report_usage(report(
                initiative.id,
                Some(package.id),
                Seat::Lead,
                "s-lead",
                Some("dsh"),
                "m-a",
                100,
                50,
                300,
                50,
                500,
                2,
            ))
            .expect("first report");
        let replaced = hub
            .report_usage(report(
                initiative.id,
                Some(package.id),
                Seat::Lead,
                "s-lead",
                Some("dsh"),
                "m-a",
                200,
                60,
                300,
                50,
                550,
                3,
            ))
            .expect("re-report same key");
        assert_eq!(first.id, replaced.id, "same key updates the existing row");
        assert_eq!(replaced.input_tokens, 200, "values are replaced, not summed");
        assert_eq!(replaced.turns_count, 3);

        hub.report_usage(report(
            initiative.id,
            Some(package.id),
            Seat::Architect,
            "s-arch",
            Some("antigravity"),
            "m-b",
            40,
            10,
            60,
            0,
            120,
            1,
        ))
        .expect("architect report");
        let overhead_first = hub
            .report_usage(report(
                initiative.id,
                None,
                Seat::Architect,
                "s-arch",
                Some("antigravity"),
                "m-b",
                10,
                2,
                0,
                0,
                10,
                1,
            ))
            .expect("overhead report");
        let overhead_replaced = hub
            .report_usage(report(
                initiative.id,
                None,
                Seat::Architect,
                "s-arch",
                Some("antigravity"),
                "m-b",
                20,
                4,
                0,
                0,
                20,
                1,
            ))
            .expect("overhead re-report with NULL work package");
        assert_eq!(
            overhead_first.id, overhead_replaced.id,
            "COALESCE(work_package_id, 0) keeps the NULL-key upsert unique"
        );

        let usage = hub.initiative_usage(initiative.id).expect("usage");
        assert_eq!(usage.initiative_id, initiative.id);
        assert_eq!(usage.total.entries, 3);
        assert_eq!(usage.total.input_tokens, 260);
        assert_eq!(usage.total.output_tokens, 74);
        assert_eq!(usage.total.cache_read_tokens, 360);
        assert_eq!(usage.total.cache_write_tokens, 50);
        assert_eq!(usage.total.total_tokens, 744);
        assert_eq!(usage.total.turns_count, 5);
        assert_eq!(
            usage.total.context_peak_tokens, 550,
            "peak context is a maximum, never a sum"
        );
        let expected_hit_rate = 360.0 / (260.0 + 360.0 + 50.0);
        assert!((usage.total.cache_hit_rate - expected_hit_rate).abs() < 1e-9);

        assert_eq!(usage.by_seat.len(), 2);
        let lead = &usage.by_seat["lead"];
        assert_eq!(lead.input_tokens, 200);
        assert_eq!(lead.output_tokens, 60);
        assert_eq!(lead.context_peak_tokens, 550);
        let architect = &usage.by_seat["architect"];
        assert_eq!(architect.input_tokens, 60);
        assert_eq!(architect.output_tokens, 14);
        assert_eq!(architect.cache_read_tokens, 60);
        assert_eq!(architect.turns_count, 2);
        assert_eq!(architect.context_peak_tokens, 120);

        assert_eq!(usage.by_model.len(), 2);
        assert_eq!(usage.by_model["m-a"].input_tokens, 200);
        assert_eq!(usage.by_model["m-b"].input_tokens, 60);

        assert_eq!(usage.by_work_package.len(), 1);
        let wp = &usage.by_work_package[0];
        assert_eq!(wp.work_package_id, package.id);
        assert_eq!(wp.work_package_code, "WP-U1");
        assert_eq!(wp.total.input_tokens, 240);
        assert_eq!(wp.lead.input_tokens, 200);
        assert_eq!(wp.architect.input_tokens, 40);
        assert_eq!(wp.architect.entries, 1);
        assert_eq!(wp.total.context_peak_tokens, 550);
        assert_eq!(
            usage.initiative_overhead.input_tokens, 20,
            "work_package_id IS NULL is initiative overhead"
        );
        assert_eq!(usage.initiative_overhead.entries, 1);
        assert_eq!(usage.initiative_overhead.context_peak_tokens, 20);

        // A work package from another initiative is rejected.
        let other = hub
            .create_initiative(NewInitiative::new(
                "other",
                _dir.path().to_string_lossy(),
                "main",
                "# other",
            ))
            .expect("other initiative");
        let error = hub
            .report_usage(report(
                other.id,
                Some(package.id),
                Seat::Lead,
                "s-lead",
                Some("dsh"),
                "m-a",
                1,
                1,
                0,
                0,
                1,
                1,
            ))
            .expect_err("cross-initiative work package must be rejected");
        assert!(matches!(error, HubError::Validation(_)), "{error}");
        let missing = hub
            .initiative_usage(999_999)
            .expect_err("unknown initiative");
        assert!(matches!(missing, HubError::NotFound { .. }), "{missing}");
    }

    #[test]
    fn sync_architect_usage_attributes_hub_steps_and_reports_missing_logs_honestly() {
        let (dir, mut hub, initiative, package) = fixture();
        let decision = hub
            .report_execution_anomaly(package.id, AnomalyKind::Error, "boom")
            .expect("decision");
        let brain_root = dir.path().join("brain");

        write_transcript(
            &brain_root,
            "conv-good",
            &[
                json!({
                    "step_index": 0,
                    "type": "PLANNER_RESPONSE",
                    "model": "m1",
                    "input_tokens": 100,
                    "cache_read_tokens": 300,
                    "output_tokens": 20,
                    "tool_calls": [{"name": "hub_get_work_package", "args": {"id": package.id}}],
                }),
                json!({
                    "step_index": 1,
                    "type": "GENERIC",
                    "content": "tool result without usage",
                }),
                json!({
                    "step_index": 2,
                    "type": "PLANNER_RESPONSE",
                    "model": "m1",
                    "input_tokens": 200,
                    "cache_read_tokens": 0,
                    "output_tokens": 30,
                    "tool_calls": [{
                        "name": "mcp_agent-hub_hub_review_work_package",
                        "args": {"work_package_id": package.id, "decision": "approve"},
                    }],
                }),
                json!({
                    "step_index": 3,
                    "type": "PLANNER_RESPONSE",
                    "model": "m2",
                    "input_tokens": 50,
                    "output_tokens": 5,
                    "tool_calls": [{
                        "name": "hub_handle_technical_decision",
                        "args": {"decision_id": decision.id, "action": "retry_with_guidance"},
                    }],
                }),
                json!({
                    "step_index": 4,
                    "type": "PLANNER_RESPONSE",
                    "model": "m1",
                    "input_tokens": 10,
                    "output_tokens": 2,
                    "tool_calls": [{"name": "generate_image", "args": {}}],
                }),
                json!({
                    "step_index": 5,
                    "type": "PLANNER_RESPONSE",
                    "model": "m1",
                    "input_tokens": 20,
                    "output_tokens": 1,
                    "tool_calls": [{"name": "hub_get_work_package", "args": {"id": 999999}}],
                }),
            ],
        );
        write_transcript(
            &brain_root,
            "conv-unrelated",
            &[json!({
                "step_index": 0,
                "type": "PLANNER_RESPONSE",
                "model": "m1",
                "input_tokens": 999,
                "output_tokens": 999,
                "tool_calls": [{"name": "github_search", "args": {"q": "x"}}],
            })],
        );

        let first = hub
            .sync_architect_usage_at(initiative.id, None, &brain_root)
            .expect("sync");
        assert!(first.collected);
        assert_eq!(first.conversations_scanned, 2);
        assert_eq!(first.matched_conversations, vec!["conv-good".to_owned()]);
        assert_eq!(first.entries_written, 3);
        assert_eq!(first.reason, None);
        assert_eq!(
            first.total.input_tokens, 380,
            "unrelated conversation is not counted"
        );
        assert_eq!(first.total.output_tokens, 58);
        assert_eq!(first.total.cache_read_tokens, 300);
        assert_eq!(first.total.turns_count, 5);
        assert_eq!(first.total.entries, 3);
        assert_eq!(first.total.context_peak_tokens, 400);

        let usage = hub.initiative_usage(initiative.id).expect("usage");
        let wp = &usage.by_work_package[0];
        assert_eq!(wp.architect.input_tokens, 350);
        assert_eq!(wp.architect.output_tokens, 55);
        assert_eq!(wp.architect.cache_read_tokens, 300);
        assert_eq!(wp.architect.context_peak_tokens, 400);
        assert_eq!(wp.architect.turns_count, 3);
        assert_eq!(wp.architect.entries, 2);
        assert_eq!(wp.lead.entries, 0);
        assert_eq!(usage.initiative_overhead.input_tokens, 30);
        assert_eq!(usage.initiative_overhead.output_tokens, 3);
        assert_eq!(usage.initiative_overhead.turns_count, 2);
        assert_eq!(usage.initiative_overhead.context_peak_tokens, 20);
        assert_eq!(usage.initiative_overhead.entries, 1);

        let rows = load_usage_rows(&hub.conn, initiative.id).expect("rows");
        assert_eq!(rows.len(), 3);
        for row in &rows {
            assert_eq!(row.seat, Seat::Architect);
            assert_eq!(row.harness.as_deref(), Some("antigravity"));
            assert_eq!(row.session_id, "conv-good");
            assert_eq!(row.source, "antigravity_transcript");
        }

        // Re-sync is idempotent until the transcript itself grows.
        let second = hub
            .sync_architect_usage_at(initiative.id, Some("conv-good"), &brain_root)
            .expect("re-sync");
        assert_eq!(second.total.input_tokens, 380);
        assert_eq!(load_usage_rows(&hub.conn, initiative.id).unwrap().len(), 3);

        // Append one more hub step; the upsert replaces the whole aggregate.
        let path = transcript_path(&brain_root, "conv-good");
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("append transcript");
        writeln!(
            file,
            "{}",
            json!({
                "step_index": 6,
                "type": "PLANNER_RESPONSE",
                "model": "m1",
                "input_tokens": 7,
                "output_tokens": 1,
                "tool_calls": [{"name": "hub_get_work_package", "args": {"id": package.id}}],
            })
        )
        .unwrap();
        drop(file);
        let grown = hub
            .sync_architect_usage_at(initiative.id, Some("conv-good"), &brain_root)
            .expect("grown sync");
        assert_eq!(grown.total.input_tokens, 387);
        assert_eq!(grown.total.output_tokens, 59);
        assert_eq!(grown.total.turns_count, 6);
        let usage = hub.initiative_usage(initiative.id).expect("usage");
        assert_eq!(usage.by_work_package[0].architect.input_tokens, 357);
        assert_eq!(usage.by_work_package[0].architect.turns_count, 4);

        // Missing logs are reported honestly, never fabricated.
        let missing_conversation = hub
            .sync_architect_usage_at(initiative.id, Some("does-not-exist"), &brain_root)
            .expect("missing conversation");
        assert!(!missing_conversation.collected);
        assert_eq!(missing_conversation.entries_written, 0);
        assert_eq!(missing_conversation.matched_conversations.len(), 0);
        assert_eq!(missing_conversation.total, UsageSummary::default());
        assert!(missing_conversation.reason.is_some());

        let empty_root = dir.path().join("empty-brain");
        std::fs::create_dir_all(&empty_root).unwrap();
        let empty = hub
            .sync_architect_usage_at(initiative.id, None, &empty_root)
            .expect("empty root");
        assert!(!empty.collected);
        assert_eq!(empty.entries_written, 0);
        assert_eq!(empty.total, UsageSummary::default());

        let absent = hub
            .sync_architect_usage_at(initiative.id, None, &dir.path().join("no-such-brain"))
            .expect("absent root");
        assert!(!absent.collected);
        assert!(absent.reason.unwrap().contains("not found"));

        let traversal = hub
            .sync_architect_usage_at(initiative.id, Some("../escape"), &brain_root)
            .expect_err("path traversal must be rejected");
        assert!(matches!(traversal, HubError::Validation(_)), "{traversal}");
    }

    #[test]
    fn transcript_parser_tolerates_nested_usage_and_prefixed_tool_names() {
        let step = parse_step(&json!({
            "model": "gemini",
            "usage": {
                "prompt_tokens": 5,
                "completion_tokens": 2,
                "cache_read_input_tokens": 3,
                "cache_creation_input_tokens": 1,
            },
            "tool_calls": [{
                "name": "mcp_agent-hub_hub_review_work_package",
                "arguments": "{\"work_package_id\": 7}",
            }],
        }));
        let usage = step.usage.expect("nested usage");
        assert_eq!(usage.input, 5);
        assert_eq!(usage.output, 2);
        assert_eq!(usage.cache_read, 3);
        assert_eq!(usage.cache_write, 1);
        assert_eq!(usage.context_tokens(), 9);
        assert_eq!(step.tool_calls.len(), 1);
        assert_eq!(step.tool_calls[0].args["work_package_id"], 7);
        assert_eq!(
            attributed_tool(&step.tool_calls[0].name),
            Some("hub_review_work_package")
        );

        assert!(is_hub_tool("hub_get_work_package"));
        assert!(is_hub_tool("mcp_agent-hub_hub_review_work_package"));
        assert!(!is_hub_tool("github_search"));
        assert!(!is_hub_tool("generate_image"));
        assert_eq!(attributed_tool("github_search"), None);
    }

    #[test]
    fn sync_architect_usage_unwraps_antigravity_lazy_call_mcp_tool() {
        let (dir, mut hub, initiative, package) = fixture();
        let brain_root = dir.path().join("brain");
        let lock_args = json!({ "id": initiative.id }).to_string();
        let review_args = json!({
            "work_package_id": package.id,
            "decision": "approve",
        })
        .to_string();

        write_transcript(
            &brain_root,
            "conv-lazy-mcp",
            &[
                json!({
                    "step_index": 0,
                    "type": "PLANNER_RESPONSE",
                    "model": "gemini-4-neon-high",
                    "input_tokens": 120,
                    "cache_read_tokens": 480,
                    "output_tokens": 30,
                    "tool_calls": [{
                        "name": "call_mcp_tool",
                        "args": {
                            "ServerName": "\"agent-hub\"",
                            "ToolName": "\"hub_lock_blueprint\"",
                            "Arguments": lock_args,
                        },
                    }],
                }),
                json!({
                    "step_index": 1,
                    "type": "PLANNER_RESPONSE",
                    "model": "gemini-4-neon-high",
                    "input_tokens": 200,
                    "cache_read_tokens": 800,
                    "output_tokens": 40,
                    "tool_calls": [{
                        "name": "call_mcp_tool",
                        "args": {
                            "ServerName": "\"agent-hub\"",
                            "ToolName": "\"hub_review_work_package\"",
                            "Arguments": review_args,
                        },
                    }],
                }),
                json!({
                    "step_index": 2,
                    "type": "PLANNER_RESPONSE",
                    "model": "gemini-4-neon-high",
                    "input_tokens": 50,
                    "output_tokens": 10,
                    "tool_calls": [{
                        "name": "call_mcp_tool",
                        "args": {
                            "ServerName": "\"other-mcp\"",
                            "ToolName": "\"search_docs\"",
                            "Arguments": "{\"q\":\"x\"}",
                        },
                    }],
                }),
            ],
        );

        let result = hub
            .sync_architect_usage_at(initiative.id, None, &brain_root)
            .expect("sync lazy mcp transcript");
        assert!(result.collected);
        assert_eq!(result.matched_conversations, vec!["conv-lazy-mcp".to_owned()]);
        assert_eq!(result.total.input_tokens, 370);
        assert_eq!(result.total.output_tokens, 80);
        assert_eq!(result.total.cache_read_tokens, 1280);
        assert_eq!(result.total.turns_count, 3);
        assert_eq!(result.total.context_peak_tokens, 1000);

        let usage = hub.initiative_usage(initiative.id).expect("usage");
        let wp = &usage.by_work_package[0];
        assert_eq!(wp.architect.input_tokens, 200);
        assert_eq!(wp.architect.output_tokens, 40);
        assert_eq!(wp.architect.cache_read_tokens, 800);
        assert_eq!(wp.architect.turns_count, 1);
        assert_eq!(usage.initiative_overhead.input_tokens, 170);
        assert_eq!(usage.initiative_overhead.output_tokens, 40);
        assert_eq!(usage.initiative_overhead.cache_read_tokens, 480);
        assert_eq!(usage.initiative_overhead.turns_count, 2);
    }
}
