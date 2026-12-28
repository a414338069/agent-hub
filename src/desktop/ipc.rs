//! Whitelist validation for messages sent by the embedded WebView2 pages.

use serde_json::Value;
use url::Url;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IpcAction {
    OpenMain,
    HidePopover,
    Quit,
    OpenDataDir,
    OpenInBrowser,
    SmokeReady(String),
}

pub fn validate_ipc(
    origin: &str,
    message: &str,
    port: u16,
    smoke: bool,
) -> Result<IpcAction, String> {
    validate_origin(origin, port)?;
    if message.len() > 4096 {
        return Err("IPC message exceeds 4 KiB".to_owned());
    }
    let value: Value =
        serde_json::from_str(message).map_err(|_| "IPC message is not valid JSON".to_owned())?;
    let action = value
        .get("action")
        .and_then(Value::as_str)
        .ok_or_else(|| "IPC message requires a string action".to_owned())?;
    match action {
        "open_main" => Ok(IpcAction::OpenMain),
        "hide_popover" => Ok(IpcAction::HidePopover),
        "quit" => Ok(IpcAction::Quit),
        "open_data_dir" => Ok(IpcAction::OpenDataDir),
        "open_in_browser" => Ok(IpcAction::OpenInBrowser),
        "smoke_ready" if smoke => {
            let view = value
                .get("view")
                .and_then(Value::as_str)
                .ok_or_else(|| "smoke_ready requires a view".to_owned())?;
            if !matches!(view, "panel" | "main") {
                return Err(format!("unsupported smoke_ready view {view:?}"));
            }
            Ok(IpcAction::SmokeReady(view.to_owned()))
        }
        "smoke_ready" => Err("smoke_ready is only allowed in --smoke mode".to_owned()),
        other => Err(format!("IPC action is not whitelisted: {other:?}")),
    }
}

pub fn validate_origin(origin: &str, port: u16) -> Result<(), String> {
    let url = Url::parse(origin).map_err(|_| "IPC origin URL is invalid".to_owned())?;
    let allowed = url.scheme() == "http"
        && url.host_str() == Some("127.0.0.1")
        && url.port_or_known_default() == Some(port)
        && url.username().is_empty()
        && url.password().is_none();
    if allowed {
        Ok(())
    } else {
        Err(format!("IPC origin is not trusted: {origin}"))
    }
}

#[cfg(test)]
mod tests {
    use super::{IpcAction, validate_ipc, validate_origin};

    const PORT: u16 = 7788;

    #[test]
    fn only_the_exact_loopback_http_origin_for_this_port_is_trusted() {
        for allowed in [
            "http://127.0.0.1:7788/panel",
            "http://127.0.0.1:7788/",
            "http://127.0.0.1:7788",
        ] {
            assert!(validate_origin(allowed, PORT).is_ok(), "{allowed}");
        }
        for rejected in [
            "https://127.0.0.1:7788/panel",
            "http://127.0.0.1:7789/panel",
            "http://localhost:7788/panel",
            "http://127.0.0.1.evil.test:7788/panel",
            "http://user@127.0.0.1:7788/panel",
            "http://127.0.0.2:7788/panel",
            "file:///C:/panel.html",
            "not a url",
        ] {
            assert!(validate_origin(rejected, PORT).is_err(), "{rejected}");
        }
    }

    #[test]
    fn accepts_exactly_the_five_regular_host_actions() {
        let origin = "http://127.0.0.1:7788/panel";
        let cases = [
            ("open_main", IpcAction::OpenMain),
            ("hide_popover", IpcAction::HidePopover),
            ("quit", IpcAction::Quit),
            ("open_data_dir", IpcAction::OpenDataDir),
            ("open_in_browser", IpcAction::OpenInBrowser),
        ];
        for (action, expected) in cases {
            let message = format!(r#"{{"action":"{action}"}}"#);
            assert_eq!(
                validate_ipc(origin, &message, PORT, false).unwrap(),
                expected,
                "{action}"
            );
            assert_eq!(
                validate_ipc(origin, &message, PORT, true).unwrap(),
                expected,
                "{action} in smoke"
            );
        }
        let rejected_messages = [
            r#"{"action":"navigate","url":"http://example.test"}"#.to_owned(),
            r#"{"action":"eval"}"#.to_owned(),
            r#"{"action":"open_main"} }"#.to_owned(),
            r#"{"action":5}"#.to_owned(),
            "open_main".to_owned(),
            String::new(),
        ];
        for rejected in rejected_messages {
            assert!(
                validate_ipc(origin, &rejected, PORT, false).is_err(),
                "{rejected}"
            );
        }
    }

    #[test]
    fn smoke_ready_is_smoke_only_and_limited_to_the_two_views() {
        let origin = "http://127.0.0.1:7788/panel";
        let panel = r#"{"action":"smoke_ready","view":"panel"}"#;
        assert_eq!(
            validate_ipc(origin, panel, PORT, true).unwrap(),
            IpcAction::SmokeReady("panel".to_owned())
        );
        assert!(validate_ipc(origin, panel, PORT, false).is_err());
        assert_eq!(
            validate_ipc(
                origin,
                r#"{"action":"smoke_ready","view":"main"}"#,
                PORT,
                true
            )
            .unwrap(),
            IpcAction::SmokeReady("main".to_owned())
        );
        assert!(
            validate_ipc(
                origin,
                r#"{"action":"smoke_ready","view":"evil"}"#,
                PORT,
                true
            )
            .is_err()
        );
    }

    #[test]
    fn rejects_untrusted_origin_even_for_a_whitelisted_action() {
        assert!(
            validate_ipc(
                "http://127.0.0.1:9999/panel",
                r#"{"action":"quit"}"#,
                PORT,
                false
            )
            .is_err()
        );
    }
}
