use std::fs::OpenOptions;
use std::io::Write;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};

use super::config::DesktopConfig;

/// Write one JSON object per line to stdout (captured by verification tools)
/// and append the same object to `desktop.log`. Standard-handle failures are
/// intentionally ignored so a release GUI launch without a console is safe.
pub fn log_event(config: &DesktopConfig, level: &str, event: &str, fields: Value) {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let mut object = Map::new();
    object.insert("ts_ms".to_owned(), json!(timestamp));
    object.insert("level".to_owned(), json!(level));
    object.insert("event".to_owned(), json!(event));
    if let Value::Object(fields) = fields {
        object.extend(fields);
    } else if !fields.is_null() {
        object.insert("detail".to_owned(), fields);
    }
    let line = Value::Object(object).to_string();
    {
        let mut stdout = std::io::stdout().lock();
        let _ = writeln!(stdout, "{line}");
        let _ = stdout.flush();
    }
    if let Ok(mut file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&config.log_path)
    {
        let _ = writeln!(file, "{line}");
    }
}

pub fn info(config: &DesktopConfig, event: &str, fields: Value) {
    log_event(config, "info", event, fields);
}

pub fn warn(config: &DesktopConfig, event: &str, fields: Value) {
    log_event(config, "warn", event, fields);
}

pub fn error(config: &DesktopConfig, event: &str, fields: Value) {
    log_event(config, "error", event, fields);
}
