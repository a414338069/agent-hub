use std::ffi::OsStr;
use std::io::Write;
#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use muda::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
#[cfg(target_os = "macos")]
use muda::Submenu;
use reqwest::Client;
use serde_json::{Value, json};
use tao::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use tao::event::{Event, WindowEvent};
#[cfg(target_os = "macos")]
use tao::event::StartCause;
use tao::event_loop::{ControlFlow, EventLoop, EventLoopBuilder, EventLoopProxy};
#[cfg(windows)]
use tao::platform::windows::WindowBuilderExtWindows;
use tao::window::{Window, WindowBuilder, WindowId};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
#[cfg(windows)]
use windows_sys::Win32::Foundation::{POINT, RECT};
#[cfg(windows)]
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, MB_ICONERROR, MB_OK, MessageBoxW, SPI_GETWORKAREA, SystemParametersInfoW,
};
use wry::{WebContext, WebView, WebViewBuilder};

use super::config::DesktopConfig;
use super::icon::{self, IconState};
use super::ipc::{IpcAction, validate_ipc};
use super::layout::{self, WorkArea};
use super::logging;
use super::runtime::{self, RunningService, RuntimeSnapshot, ServiceMode, SnapshotCallback};
use super::single_instance::{self, AcquireResult, InstanceGuard};

const POPOVER_SIZE: (f64, f64) = (420.0, 600.0);
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const POPOVER_GAP: f64 = 8.0;
const MAIN_SIZE: (f64, f64) = (1280.0, 840.0);
const MAIN_MIN_SIZE: (f64, f64) = (960.0, 640.0);
const BLUR_DEBOUNCE: Duration = Duration::from_millis(180);
const SMOKE_TIMEOUT: Duration = Duration::from_secs(15);
const SMOKE_SETTLE: Duration = Duration::from_millis(350);

type Proxy = Arc<Mutex<EventLoopProxy<UserEvent>>>;

enum UserEvent {
    Snapshot(RuntimeSnapshot),
    Menu(String),
    TrayClick {
        x: f64,
        y: f64,
    },
    Ipc {
        view: &'static str,
        action: IpcAction,
    },
    IpcRejected(String),
    BlurCheck(u64),
    SmokeTimeout,
    SmokeStatus(Result<u16, String>),
    Wake,
    Failure {
        title: String,
        message: String,
    },
}

struct TrayUi {
    tray: TrayIcon,
    pause_item: MenuItem,
    autostart_item: CheckMenuItem,
    icon_state: IconState,
}

/// Field order matters: WebViews and their WebContext are dropped before the
/// windows they are attached to when this struct is taken on shutdown.
struct UiWindows {
    popover_webview: Option<WebView>,
    main_webview: Option<WebView>,
    context: Option<WebContext>,
    popover_window: Window,
    main_window: Window,
}

struct DesktopApp {
    config: DesktopConfig,
    proxy: Proxy,
    runtime: Option<tokio::runtime::Runtime>,
    service: Option<RunningService>,
    client: Client,
    mode: ServiceMode,
    base_url: String,
    windows: Option<UiWindows>,
    tray: Option<TrayUi>,
    snapshot: Option<RuntimeSnapshot>,
    last_tray_anchor: Option<(f64, f64)>,
    popover_focused: bool,
    blur_generation: u64,
    smoke_panel_ready: bool,
    smoke_main_ready: bool,
    smoke_check_sent: bool,
    instance: Option<InstanceGuard>,
}

/// Parse CLI, start (or attach to) the HTTP service, then run the tao loop.
/// Normal exits happen through `DesktopApp::exit`, which cleans resources
/// before calling `std::process::exit`.
pub fn run() -> i32 {
    let smoke_requested = std::env::args_os()
        .skip(1)
        .any(|arg| arg.as_os_str() == OsStr::new("--smoke"));
    let config = match DesktopConfig::parse_from_env() {
        Ok(config) => config,
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "error: {error}");
            if !smoke_requested {
                show_error("Agent Hub 启动失败", &format!("参数错误：{error}"));
            }
            return 2;
        }
    };
    if let Err(error) = config.ensure_directories() {
        let message = format!("无法创建持久化目录：{error}");
        let _ = writeln!(std::io::stderr(), "error: {message}");
        logging::error(&config, "startup_failed", json!({"message": message}));
        if !config.smoke {
            show_error("Agent Hub 启动失败", &message);
        }
        return 2;
    }
    logging::info(
        &config,
        "starting",
        json!({
            "port": config.port,
            "smoke": config.smoke,
            "start_hidden": config.start_hidden,
            "data_dir": config.data_dir.to_string_lossy(),
            "db_path": config.db_path.to_string_lossy(),
            "worktree_root": config.worktree_root.to_string_lossy(),
        }),
    );

    let instance = match single_instance::acquire(config.port) {
        Ok(AcquireResult::Primary(guard)) => guard,
        Ok(AcquireResult::AlreadyRunning { woke }) => {
            logging::info(&config, "already_running", json!({"woke_primary": woke}));
            return 0;
        }
        Err(error) => {
            let message = format!("无法创建单实例锁：{error}");
            logging::error(
                &config,
                "single_instance_failed",
                json!({"message": message}),
            );
            report_startup_error(&config, "Agent Hub 启动失败", &message);
            return 2;
        }
    };

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy: Proxy = Arc::new(Mutex::new(event_loop.create_proxy()));
    if config.smoke {
        let timeout_proxy = proxy.clone();
        if let Err(error) = thread::Builder::new()
            .name("agent-hub-smoke-timeout".to_owned())
            .spawn(move || {
                thread::sleep(SMOKE_TIMEOUT);
                send_event(&timeout_proxy, UserEvent::SmokeTimeout);
            })
        {
            logging::warn(
                &config,
                "smoke_timer_failed",
                json!({"message": error.to_string()}),
            );
        }
    }

    let snapshot_callback: SnapshotCallback = {
        let state_proxy = proxy.clone();
        Arc::new(move |snapshot| send_event(&state_proxy, UserEvent::Snapshot(snapshot)))
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .thread_name("agent-hub-runtime")
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            let message = format!("无法启动 Tokio 运行时：{error}");
            logging::error(&config, "startup_failed", json!({"message": message}));
            report_startup_error(&config, "Agent Hub 启动失败", &message);
            return 2;
        }
    };
    let service = match runtime.block_on(runtime::start(config.clone(), snapshot_callback)) {
        Ok(service) => service,
        Err(error) => {
            let message = error.to_string();
            logging::error(&config, "startup_failed", json!({"message": message}));
            report_startup_error(&config, "Agent Hub 启动失败", &message);
            return 2;
        }
    };
    let mode = service.mode;
    let base_url = service.base_url.clone();
    let initial_snapshot = service.initial_snapshot;
    logging::info(
        &config,
        "service_ready",
        json!({
            "mode": mode.as_str(),
            "url": base_url,
            "initial_snapshot": snapshot_json(initial_snapshot),
        }),
    );

    register_event_handlers(&proxy);
    {
        let wake_proxy = proxy.clone();
        if let Err(error) = instance.spawn_wake_listener(move || {
            send_event(&wake_proxy, UserEvent::Wake);
        }) {
            logging::warn(
                &config,
                "wake_listener_failed",
                json!({"message": error.to_string()}),
            );
        }
    }

    let windows = match build_windows(
        &config,
        &base_url,
        mode,
        service.desktop_write_token.as_deref(),
        &proxy,
        &event_loop,
    ) {
        Ok(windows) => windows,
        Err(error) => {
            logging::error(&config, "ui_failed", json!({"message": error}));
            report_startup_error(&config, "Agent Hub 启动失败", &error);
            runtime.block_on(service.shutdown());
            return 2;
        }
    };
    #[cfg(not(target_os = "macos"))]
    let tray = match create_tray(initial_snapshot) {
        Ok(tray) => tray,
        Err(error) => {
            logging::error(&config, "tray_failed", json!({"message": error}));
            report_startup_error(&config, "Agent Hub 启动失败", &error);
            drop(windows);
            runtime.block_on(service.shutdown());
            return 2;
        }
    };
    #[cfg(not(target_os = "macos"))]
    logging::info(
        &config,
        "tray_ready",
        json!({
            "icon_state": icon_state_for(initial_snapshot).as_str(),
            "menu": ["打开悬浮小窗", "打开主窗口", "在浏览器中打开", "全局急停/恢复运行", "开机自启动", "打开数据目录", "退出 Agent Hub"],
        }),
    );

    let mut app = DesktopApp {
        client: runtime::http_client(),
        config,
        proxy,
        runtime: Some(runtime),
        service: Some(service),
        mode,
        base_url,
        windows: Some(windows),
        #[cfg(not(target_os = "macos"))]
        tray: Some(tray),
        #[cfg(target_os = "macos")]
        tray: None,
        snapshot: Some(initial_snapshot),
        last_tray_anchor: None,
        popover_focused: false,
        blur_generation: 0,
        smoke_panel_ready: false,
        smoke_main_ready: false,
        smoke_check_sent: false,
        instance: Some(instance),
    };
    if !app.config.start_hidden && !app.config.smoke {
        app.show_main();
    }
    logging::info(
        &app.config,
        "ui_ready",
        json!({
            "mode": app.mode.as_str(),
            "panel_url": format!("{}/panel", app.base_url),
            "main_url": format!("{}/", app.base_url),
            "port": app.config.port,
        }),
    );

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        app.handle_event(event);
    });
}

fn register_event_handlers(proxy: &Proxy) {
    let menu_proxy = proxy.clone();
    MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
        send_event(&menu_proxy, UserEvent::Menu(event.id().0.clone()));
    })));
    let tray_proxy = proxy.clone();
    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            position,
            ..
        } = event
        {
            send_event(
                &tray_proxy,
                UserEvent::TrayClick {
                    x: position.x,
                    y: position.y,
                },
            );
        }
    }));
}

fn ipc_handler(
    view: &'static str,
    port: u16,
    smoke: bool,
    proxy: Proxy,
) -> impl Fn(wry::http::Request<String>) + 'static {
    move |request| {
        let origin = request.uri().to_string();
        match validate_ipc(&origin, request.body(), port, smoke) {
            Ok(action) => send_event(&proxy, UserEvent::Ipc { view, action }),
            Err(error) => send_event(&proxy, UserEvent::IpcRejected(format!("{view}: {error}"))),
        }
    }
}

fn is_valid_write_token(token: &str) -> bool {
    !token.is_empty()
        && token
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn navigation_allowed(url: &str, base_url: &str) -> bool {
    if url == "about:blank" || url == base_url {
        return true;
    }
    url.strip_prefix(base_url)
        .and_then(|rest| rest.as_bytes().first())
        .is_some_and(|next| matches!(next, b'/' | b'?' | b'#'))
}

fn navigation_handler(base_url: String) -> impl Fn(String) -> bool + 'static {
    move |url| navigation_allowed(&url, &base_url)
}

fn should_prebuild_webviews(config: &DesktopConfig) -> bool {
    config.smoke || !config.start_hidden
}

fn base_initialization_script(mode: ServiceMode, smoke: bool) -> String {
    let mode_json =
        serde_json::to_string(mode.as_str()).unwrap_or_else(|_| "\"embedded\"".to_owned());
    let smoke_literal = if smoke { "true" } else { "false" };
    format!(
        "window.__AGENT_HUB_SERVICE_MODE__ = {mode_json}; window.__AGENT_HUB_SMOKE__ = {smoke_literal};"
    )
}

fn main_initialization_script(
    config: &DesktopConfig,
    mode: ServiceMode,
    desktop_write_token: Option<&str>,
) -> String {
    let mut script = base_initialization_script(mode, config.smoke);
    if mode == ServiceMode::Embedded
        && let Some(token) = desktop_write_token
    {
        if is_valid_write_token(token) {
            script.push_str(&format!(
                "\nwindow.__AGENT_HUB_DESKTOP_TOKEN__ = \"{token}\";"
            ));
        } else {
            logging::warn(
                config,
                "desktop_token_rejected",
                json!({"reason": "desktop write token is not non-empty lowercase hexadecimal"}),
            );
        }
    }
    if config.smoke {
        script.push_str(
            "window.addEventListener('load', function () { if (window.ipc && window.ipc.postMessage) { window.ipc.postMessage(JSON.stringify({ action: 'smoke_ready', view: 'main' })); } });",
        );
    }
    script
}

fn ipc_port(base_url: &str) -> Result<u16, String> {
    url::Url::parse(base_url)
        .ok()
        .and_then(|url| url.port())
        .ok_or_else(|| format!("无法解析服务地址：{base_url}"))
}

fn build_popover_webview(
    context: &mut WebContext,
    window: &Window,
    config: &DesktopConfig,
    base_url: &str,
    mode: ServiceMode,
    proxy: &Proxy,
) -> Result<WebView, String> {
    let ipc_port = ipc_port(base_url)?;
    WebViewBuilder::new_with_web_context(context)
        .with_url(format!("{base_url}/panel"))
        .with_initialization_script(base_initialization_script(mode, config.smoke))
        .with_navigation_handler(navigation_handler(base_url.to_owned()))
        .with_ipc_handler(ipc_handler("panel", ipc_port, config.smoke, proxy.clone()))
        .build(window)
        .map_err(|error| format!("无法创建 /panel WebView：{error}"))
}

fn build_main_webview(
    context: &mut WebContext,
    window: &Window,
    config: &DesktopConfig,
    base_url: &str,
    mode: ServiceMode,
    desktop_write_token: Option<&str>,
    proxy: &Proxy,
) -> Result<WebView, String> {
    let ipc_port = ipc_port(base_url)?;
    let main_script = main_initialization_script(config, mode, desktop_write_token);
    WebViewBuilder::new_with_web_context(context)
        .with_url(format!("{base_url}/"))
        .with_initialization_script(main_script)
        .with_navigation_handler(navigation_handler(base_url.to_owned()))
        .with_ipc_handler(ipc_handler("main", ipc_port, config.smoke, proxy.clone()))
        .build(window)
        .map_err(|error| format!("无法创建主窗口 WebView：{error}"))
}

fn build_windows(
    config: &DesktopConfig,
    base_url: &str,
    mode: ServiceMode,
    desktop_write_token: Option<&str>,
    proxy: &Proxy,
    event_loop: &EventLoop<UserEvent>,
) -> Result<UiWindows, String> {
    let popover_builder = WindowBuilder::new()
        .with_title("Agent Hub — 悬浮小窗")
        .with_inner_size(LogicalSize::new(POPOVER_SIZE.0, POPOVER_SIZE.1))
        .with_decorations(false)
        .with_always_on_top(true)
        .with_resizable(false)
        .with_window_icon(Some(icon::window_icon()))
        .with_visible(false);
    #[cfg(windows)]
    let popover_builder = popover_builder.with_skip_taskbar(true);
    let popover_window = popover_builder
        .build(event_loop)
        .map_err(|error| format!("无法创建悬浮小窗：{error}"))?;
    let main_window = WindowBuilder::new()
        .with_title("Agent Hub — 本地研发协同中台")
        .with_inner_size(LogicalSize::new(MAIN_SIZE.0, MAIN_SIZE.1))
        .with_min_inner_size(LogicalSize::new(MAIN_MIN_SIZE.0, MAIN_MIN_SIZE.1))
        .with_window_icon(Some(icon::window_icon()))
        .with_visible(false)
        .build(event_loop)
        .map_err(|error| format!("无法创建主窗口：{error}"))?;
    let mut context = None;
    let mut popover_webview = None;
    let mut main_webview = None;
    if should_prebuild_webviews(config) {
        let mut built_context = WebContext::new(Some(config.webview2_dir.clone()));
        popover_webview = Some(build_popover_webview(
            &mut built_context,
            &popover_window,
            config,
            base_url,
            mode,
            proxy,
        )?);
        main_webview = Some(build_main_webview(
            &mut built_context,
            &main_window,
            config,
            base_url,
            mode,
            desktop_write_token,
            proxy,
        )?);
        context = Some(built_context);
    }
    Ok(UiWindows {
        popover_webview,
        main_webview,
        context,
        popover_window,
        main_window,
    })
}

fn create_tray(snapshot: RuntimeSnapshot) -> Result<TrayUi, String> {
    let state = icon_state_for(snapshot);
    let pause_item = MenuItem::with_id(
        "toggle-pause",
        if snapshot.globally_paused {
            "恢复运行"
        } else {
            "全局急停"
        },
        true,
        None,
    );
    let autostart_item = CheckMenuItem::with_id(
        "toggle-autostart",
        "开机自启动",
        true,
        autostart_enabled(),
        None,
    );
    let show_popover = MenuItem::with_id("show-popover", "打开悬浮小窗", true, None);
    let show_main = MenuItem::with_id("show-main", "打开主窗口", true, None);
    let open_browser = MenuItem::with_id("open-browser", "在浏览器中打开", true, None);
    let open_data = MenuItem::with_id("open-data", "打开数据目录", true, None);
    let quit = MenuItem::with_id("quit", "退出 Agent Hub", true, None);
    let menu = Menu::new();
    let separator_a = PredefinedMenuItem::separator();
    let separator_b = PredefinedMenuItem::separator();
    menu.append_items(&[
        &show_popover,
        &show_main,
        &open_browser,
        &separator_a,
        &pause_item,
        &autostart_item,
        &separator_b,
        &open_data,
        &quit,
    ])
    .map_err(|error| format!("无法创建托盘菜单：{error}"))?;
    let tray = TrayIconBuilder::new()
        .with_id("agent-hub-desktop")
        .with_tooltip(tooltip_for(snapshot))
        .with_icon(icon::tray_icon(state))
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .with_menu_on_right_click(true)
        .build()
        .map_err(|error| format!("无法创建托盘图标：{error}"))?;
    Ok(TrayUi {
        tray,
        pause_item,
        autostart_item,
        icon_state: state,
    })
}

fn autostart_enabled() -> bool {
    super::autostart::is_enabled()
}

fn icon_state_for(snapshot: RuntimeSnapshot) -> IconState {
    if snapshot.globally_paused {
        IconState::Paused
    } else if snapshot.open_human_decisions > 0 {
        IconState::Alert
    } else {
        IconState::Normal
    }
}

fn tooltip_for(snapshot: RuntimeSnapshot) -> String {
    if snapshot.globally_paused {
        "Agent Hub — 已全局急停".to_owned()
    } else if snapshot.open_human_decisions > 0 && snapshot.open_architect_decisions > 0 {
        format!(
            "Agent Hub — 待主人拍板 {} 个 · 审阅席处置中 {} 个",
            snapshot.open_human_decisions, snapshot.open_architect_decisions
        )
    } else if snapshot.open_human_decisions > 0 {
        format!(
            "Agent Hub — {} 个待主人拍板",
            snapshot.open_human_decisions
        )
    } else if snapshot.open_architect_decisions > 0 {
        format!(
            "Agent Hub — 运行中 · 审阅席处置中 {} 个",
            snapshot.open_architect_decisions
        )
    } else {
        "Agent Hub — 运行中".to_owned()
    }
}

fn snapshot_json(snapshot: RuntimeSnapshot) -> Value {
    json!({
        "globally_paused": snapshot.globally_paused,
        "open_human_decisions": snapshot.open_human_decisions,
        "open_architect_decisions": snapshot.open_architect_decisions,
    })
}

fn send_event(proxy: &Proxy, event: UserEvent) {
    if let Ok(proxy) = proxy.lock() {
        let _ = proxy.send_event(event);
    }
}

impl DesktopApp {
    fn handle_event(&mut self, event: Event<'_, UserEvent>) {
        match event {
            #[cfg(target_os = "macos")]
            Event::NewEvents(StartCause::Init) => {
                if self.tray.is_none() {
                    init_macos_app_menu();
                    let snapshot = self.snapshot.unwrap_or_default();
                    match create_tray(snapshot) {
                        Ok(tray) => {
                            logging::info(
                                &self.config,
                                "tray_ready",
                                json!({
                                    "icon_state": icon_state_for(snapshot).as_str(),
                                    "menu": ["打开悬浮小窗", "打开主窗口", "在浏览器中打开", "全局急停/恢复运行", "开机自启动", "打开数据目录", "退出 Agent Hub"],
                                }),
                            );
                            self.tray = Some(tray);
                        }
                        Err(error) => {
                            logging::error(&self.config, "tray_failed", json!({"message": error}));
                            report_startup_error(&self.config, "Agent Hub 启动失败", &error);
                            self.exit(2);
                        }
                    }
                }
            }
            #[cfg(target_os = "macos")]
            Event::Reopen { .. } => self.show_main(),
            Event::WindowEvent {
                window_id, event, ..
            } => self.handle_window_event(window_id, event),
            Event::UserEvent(event) => self.handle_user_event(event),
            _ => {}
        }
    }

    fn handle_window_event(&mut self, window_id: WindowId, event: WindowEvent<'_>) {
        match event {
            WindowEvent::CloseRequested => {
                let is_main = self
                    .windows
                    .as_ref()
                    .is_some_and(|windows| windows.main_window.id() == window_id);
                if is_main {
                    if let Some(windows) = self.windows.as_ref() {
                        windows.main_window.set_visible(false);
                    }
                } else {
                    let is_popover = self
                        .windows
                        .as_ref()
                        .is_some_and(|windows| windows.popover_window.id() == window_id);
                    if is_popover {
                        self.hide_popover();
                    }
                }
            }
            WindowEvent::Focused(focused) => {
                let is_popover = self
                    .windows
                    .as_ref()
                    .is_some_and(|windows| windows.popover_window.id() == window_id);
                if !is_popover {
                    return;
                }
                if focused {
                    self.popover_focused = true;
                    self.blur_generation = self.blur_generation.wrapping_add(1);
                } else {
                    self.popover_focused = false;
                    let generation = self.blur_generation.wrapping_add(1);
                    self.blur_generation = generation;
                    let proxy = self.proxy.clone();
                    if let Some(runtime) = self.runtime.as_ref() {
                        runtime.spawn(async move {
                            tokio::time::sleep(BLUR_DEBOUNCE).await;
                            send_event(&proxy, UserEvent::BlurCheck(generation));
                        });
                    }
                }
            }
            _ => {}
        }
    }

    fn handle_user_event(&mut self, event: UserEvent) {
        match event {
            UserEvent::Snapshot(snapshot) => self.apply_snapshot(snapshot),
            UserEvent::Menu(id) => self.handle_menu(&id),
            UserEvent::TrayClick { x, y } => {
                self.last_tray_anchor = Some((x, y));
                let visible = self
                    .windows
                    .as_ref()
                    .is_some_and(|windows| windows.popover_window.is_visible());
                if visible {
                    self.hide_popover();
                } else {
                    self.show_popover(Some((x, y)));
                }
            }
            UserEvent::Ipc { view, action } => self.handle_ipc(view, action),
            UserEvent::IpcRejected(message) => {
                logging::warn(&self.config, "ipc_rejected", json!({"message": message}));
            }
            UserEvent::BlurCheck(generation) => {
                if generation == self.blur_generation
                    && !self.popover_focused
                    && self
                        .windows
                        .as_ref()
                        .is_some_and(|windows| windows.popover_window.is_visible())
                {
                    self.hide_popover();
                }
            }
            UserEvent::SmokeTimeout => {
                if self.config.smoke {
                    logging::error(
                        &self.config,
                        "smoke_timeout",
                        json!({
                            "panel_ready": self.smoke_panel_ready,
                            "main_ready": self.smoke_main_ready,
                        }),
                    );
                    self.exit(1);
                }
            }
            UserEvent::SmokeStatus(result) => self.handle_smoke_status(result),
            UserEvent::Wake => self.show_main(),
            UserEvent::Failure { title, message } => self.fail(&title, &message),
        }
    }

    fn handle_menu(&mut self, id: &str) {
        match id {
            "show-popover" => {
                let anchor = self.last_tray_anchor.or_else(cursor_position);
                self.show_popover(anchor);
            }
            "show-main" => self.show_main(),
            "open-browser" => {
                if let Err(error) = open_in_browser(&self.base_url) {
                    self.fail("无法打开浏览器", &error);
                }
            }
            "toggle-pause" => self.toggle_global_pause(),
            "toggle-autostart" => self.toggle_autostart(),
            "open-data" => {
                if let Err(error) = open_directory(&self.config.data_dir) {
                    self.fail("无法打开数据目录", &error);
                }
            }
            "quit" => self.exit(0),
            other => logging::warn(&self.config, "unknown_menu_action", json!({"id": other})),
        }
    }

    fn handle_ipc(&mut self, view: &'static str, action: IpcAction) {
        match action {
            IpcAction::OpenMain => self.show_main(),
            IpcAction::HidePopover => self.hide_popover(),
            IpcAction::Quit => self.exit(0),
            IpcAction::OpenDataDir => {
                if let Err(error) = open_directory(&self.config.data_dir) {
                    self.fail("无法打开数据目录", &error);
                }
            }
            IpcAction::OpenInBrowser => {
                if let Err(error) = open_in_browser(&self.base_url) {
                    self.fail("无法打开浏览器", &error);
                }
            }
            IpcAction::SmokeReady(reported_view) => {
                if !self.config.smoke || reported_view != view {
                    logging::warn(
                        &self.config,
                        "smoke_ready_rejected",
                        json!({"view": view, "reported_view": reported_view}),
                    );
                    return;
                }
                logging::info(&self.config, "webview_ready", json!({"view": view}));
                match view {
                    "panel" => self.smoke_panel_ready = true,
                    "main" => self.smoke_main_ready = true,
                    _ => {}
                }
                self.maybe_check_smoke();
            }
        }
    }

    fn maybe_check_smoke(&mut self) {
        if !self.config.smoke
            || self.smoke_check_sent
            || !self.smoke_panel_ready
            || !self.smoke_main_ready
        {
            return;
        }
        self.smoke_check_sent = true;
        let Some(runtime) = self.runtime.as_ref() else {
            self.fail("冒烟检查失败", "Tokio 运行时不可用");
            return;
        };
        let client = self.client.clone();
        let base_url = self.base_url.clone();
        let proxy = self.proxy.clone();
        runtime.spawn(async move {
            // Let the freshly created tray icon settle in Explorer before the
            // smoke run checks the service and tears the UI down.
            tokio::time::sleep(SMOKE_SETTLE).await;
            let result = runtime::fetch_status_code(&client, &base_url).await;
            send_event(&proxy, UserEvent::SmokeStatus(result));
        });
    }

    fn handle_smoke_status(&mut self, result: Result<u16, String>) {
        if !self.config.smoke {
            return;
        }
        match result {
            Ok(200) if self.smoke_panel_ready && self.smoke_main_ready => {
                let tray_rect_available = self
                    .tray
                    .as_ref()
                    .and_then(|tray_ui| tray_ui.tray.rect())
                    .is_some();
                if !tray_rect_available {
                    logging::warn(
                        &self.config,
                        "smoke_tray_unavailable",
                        json!({
                            "tray_rect_available": false,
                            "reason": "托盘图标矩形不可用，可能受 Low Mandatory Level / UIPI 拦截或 Explorer 状态影响",
                            "hint": "请将桌面端放到正常 Medium 完整性目录运行，例如 %LOCALAPPDATA%\\Programs\\agent-hub",
                        }),
                    );
                }
                logging::info(
                    &self.config,
                    "smoke_ok",
                    json!({
                        "mode": self.mode.as_str(),
                        "panel_ready": self.smoke_panel_ready,
                        "main_ready": self.smoke_main_ready,
                        "http_status": 200,
                        "tray_rect_available": tray_rect_available,
                    }),
                );
                self.exit(0);
            }
            Ok(status) => {
                logging::error(
                    &self.config,
                    "smoke_failed",
                    json!({"reason": "unexpected /api/status code", "http_status": status}),
                );
                self.exit(1);
            }
            Err(error) => {
                logging::error(&self.config, "smoke_failed", json!({"reason": error}));
                self.exit(1);
            }
        }
    }

    fn apply_snapshot(&mut self, snapshot: RuntimeSnapshot) {
        if self.snapshot == Some(snapshot) {
            return;
        }
        self.snapshot = Some(snapshot);
        let state = icon_state_for(snapshot);
        if let Some(tray_ui) = self.tray.as_mut() {
            if tray_ui.icon_state != state {
                match tray_ui.tray.set_icon(Some(icon::tray_icon(state))) {
                    Ok(()) => tray_ui.icon_state = state,
                    Err(error) => logging::warn(
                        &self.config,
                        "tray_icon_update_failed",
                        json!({"message": error.to_string()}),
                    ),
                }
            }
            tray_ui.pause_item.set_text(if snapshot.globally_paused {
                "恢复运行"
            } else {
                "全局急停"
            });
            let _ = tray_ui.tray.set_tooltip(Some(tooltip_for(snapshot)));
        }
        logging::info(&self.config, "state_changed", snapshot_json(snapshot));
    }

    fn toggle_global_pause(&mut self) {
        let paused = self
            .snapshot
            .is_some_and(|snapshot| snapshot.globally_paused);
        let (path, title) = if paused {
            ("/api/control/resume", "恢复运行失败")
        } else {
            ("/api/control/pause", "全局急停失败")
        };
        let Some(runtime) = self.runtime.as_ref() else {
            return;
        };
        let client = self.client.clone();
        let url = format!("{}{}", self.base_url, path);
        let proxy = self.proxy.clone();
        let title = title.to_owned();
        runtime.spawn(async move {
            if let Err(message) = post_action(&client, &url).await {
                send_event(&proxy, UserEvent::Failure { title, message });
            }
        });
    }

    fn toggle_autostart(&mut self) {
        let target = !autostart_enabled();
        match super::autostart::set_enabled(target) {
            Ok(()) => {
                if let Some(tray_ui) = self.tray.as_ref() {
                    tray_ui.autostart_item.set_checked(target);
                }
                logging::info(
                    &self.config,
                    "autostart_changed",
                    json!({"enabled": target}),
                );
            }
            Err(error) => {
                let actual = autostart_enabled();
                if let Some(tray_ui) = self.tray.as_ref() {
                    tray_ui.autostart_item.set_checked(actual);
                }
                self.fail("开机自启动设置失败", &error);
            }
        }
    }

    fn ensure_popover_webview(&mut self) -> Result<(), String> {
        let webview2_dir = self.config.webview2_dir.clone();
        let Some(windows) = self.windows.as_mut() else {
            return Ok(());
        };
        if windows.popover_webview.is_some() {
            return Ok(());
        }
        let mut context = windows
            .context
            .take()
            .unwrap_or_else(|| WebContext::new(Some(webview2_dir)));
        let result = build_popover_webview(
            &mut context,
            &windows.popover_window,
            &self.config,
            &self.base_url,
            self.mode,
            &self.proxy,
        );
        windows.context = Some(context);
        windows.popover_webview = Some(result?);
        Ok(())
    }

    fn ensure_main_webview(&mut self) -> Result<(), String> {
        let webview2_dir = self.config.webview2_dir.clone();
        let desktop_write_token = self
            .service
            .as_ref()
            .and_then(|service| service.desktop_write_token.clone());
        let Some(windows) = self.windows.as_mut() else {
            return Ok(());
        };
        if windows.main_webview.is_some() {
            return Ok(());
        }
        let mut context = windows
            .context
            .take()
            .unwrap_or_else(|| WebContext::new(Some(webview2_dir)));
        let result = build_main_webview(
            &mut context,
            &windows.main_window,
            &self.config,
            &self.base_url,
            self.mode,
            desktop_write_token.as_deref(),
            &self.proxy,
        );
        windows.context = Some(context);
        windows.main_webview = Some(result?);
        Ok(())
    }

    fn show_popover(&mut self, anchor: Option<(f64, f64)>) {
        if let Err(error) = self.ensure_popover_webview() {
            self.fail("无法创建悬浮小窗", &error);
            return;
        }
        let Some(windows) = self.windows.as_ref() else {
            return;
        };
        let scale = windows.popover_window.scale_factor();
        let work_area = primary_work_area(&windows.popover_window);
        let pointer = anchor
            .or_else(cursor_position)
            .unwrap_or_else(|| fallback_anchor(work_area));
        if anchor.is_some() {
            self.last_tray_anchor = anchor;
        }
        let placement = layout::place_popover(pointer, work_area, POPOVER_SIZE, scale, POPOVER_GAP);
        let current = windows.popover_window.inner_size();
        if current.width != placement.width as u32 || current.height != placement.height as u32 {
            windows.popover_window.set_inner_size(PhysicalSize::new(
                placement.width as u32,
                placement.height as u32,
            ));
        }
        windows
            .popover_window
            .set_outer_position(PhysicalPosition::new(placement.x, placement.y));
        windows.popover_window.set_visible(true);
        windows.popover_window.set_focus();
        self.popover_focused = false;
        self.blur_generation = self.blur_generation.wrapping_add(1);
    }

    fn hide_popover(&mut self) {
        if let Some(windows) = self.windows.as_ref()
            && windows.popover_window.is_visible()
        {
            windows.popover_window.set_visible(false);
        }
        self.popover_focused = false;
        self.blur_generation = self.blur_generation.wrapping_add(1);
    }

    fn show_main(&mut self) {
        self.hide_popover();
        if let Err(error) = self.ensure_main_webview() {
            self.fail("无法创建主窗口", &error);
            return;
        }
        if let Some(windows) = self.windows.as_ref() {
            windows.main_window.set_minimized(false);
            windows.main_window.set_visible(true);
            windows.main_window.set_focus();
        }
    }

    fn fail(&mut self, title: &str, message: &str) {
        logging::error(
            &self.config,
            "desktop_error",
            json!({"title": title, "message": message}),
        );
        if self.config.smoke {
            let _ = writeln!(std::io::stderr(), "error: {title}: {message}");
            self.exit(1);
        }
        show_error(title, message);
    }

    /// Drop the tray, WebViews, and their windows first so SSE connections can
    /// close; then gracefully stop the server/tasks and close SQLite, finally
    /// releasing the single-instance lock. Only then does the process exit.
    fn exit(&mut self, code: i32) -> ! {
        logging::info(&self.config, "shutdown_begin", json!({"exit_code": code}));
        self.tray.take();
        self.windows.take();
        let runtime = self.runtime.take();
        let service = self.service.take();
        if let Some(runtime) = runtime {
            if let Some(service) = service {
                runtime.block_on(service.shutdown());
            }
            runtime.shutdown_timeout(Duration::from_secs(2));
        }
        self.instance.take();
        logging::info(
            &self.config,
            "shutdown_complete",
            json!({"exit_code": code}),
        );
        logging::info(&self.config, "exit", json!({"exit_code": code}));
        std::process::exit(code)
    }
}

fn primary_work_area(window: &Window) -> WorkArea {
    #[cfg(windows)]
    {
        let mut rect: RECT = unsafe { std::mem::zeroed() };
        let success = unsafe {
            SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut rect as *mut RECT).cast(), 0)
        };
        if success != 0 && rect.right > rect.left && rect.bottom > rect.top {
            return WorkArea::new(
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
            );
        }
    }
    window
        .primary_monitor()
        .map(|monitor| {
            let position = monitor.position();
            let size = monitor.size();
            WorkArea::new(
                position.x,
                position.y,
                size.width as i32,
                size.height as i32,
            )
        })
        .unwrap_or_else(|| WorkArea::new(0, 0, 1280, 720))
}

fn fallback_anchor(work_area: WorkArea) -> (f64, f64) {
    #[cfg(target_os = "macos")]
    {
        (
            f64::from(work_area.x) + f64::from(work_area.width) - 90.0,
            f64::from(work_area.y) + 28.0,
        )
    }
    #[cfg(not(target_os = "macos"))]
    {
        (
            f64::from(work_area.x) + f64::from(work_area.width) - 90.0,
            f64::from(work_area.y + work_area.height) + 24.0,
        )
    }
}

fn cursor_position() -> Option<(f64, f64)> {
    #[cfg(windows)]
    {
        let mut point = POINT { x: 0, y: 0 };
        let success = unsafe { GetCursorPos(&mut point) };
        (success != 0).then(|| (f64::from(point.x), f64::from(point.y)))
    }
    #[cfg(not(windows))]
    {
        None
    }
}

fn open_in_browser(base_url: &str) -> Result<(), String> {
    let url = format!("{base_url}/");
    #[cfg(windows)]
    let result = Command::new("cmd")
        .args(["/C", "start", "", &url])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
    #[cfg(target_os = "macos")]
    let result = Command::new("open").arg(&url).spawn();
    #[cfg(not(any(windows, target_os = "macos")))]
    let result = Command::new("xdg-open").arg(&url).spawn();
    result
        .map(|_| ())
        .map_err(|error| format!("无法启动默认浏览器：{error}"))
}

fn open_directory(path: &std::path::Path) -> Result<(), String> {
    #[cfg(windows)]
    let result = Command::new("explorer.exe").arg(path).spawn();
    #[cfg(target_os = "macos")]
    let result = Command::new("open").arg(path).spawn();
    #[cfg(not(any(windows, target_os = "macos")))]
    let result = Command::new("xdg-open").arg(path).spawn();
    result
        .map(|_| ())
        .map_err(|error| format!("无法打开目录 {}：{error}", path.display()))
}

async fn post_action(client: &Client, url: &str) -> Result<(), String> {
    let response = client
        .post(url)
        .send()
        .await
        .map_err(|error| format!("无法连接 Agent Hub：{error}"))?;
    let status = response.status();
    if status.is_success() {
        return Ok(());
    }
    let text = response.text().await.unwrap_or_default();
    let detail = serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|value| {
            value
                .pointer("/error/message")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| text.chars().take(200).collect());
    if detail.is_empty() {
        Err(format!("HTTP {}", status.as_u16()))
    } else {
        Err(format!("{detail}（HTTP {}）", status.as_u16()))
    }
}

/// Startup failures must never block a headless smoke run on a modal dialog.
fn report_startup_error(config: &DesktopConfig, title: &str, message: &str) {
    if config.smoke {
        let _ = writeln!(std::io::stderr(), "error: {title}: {message}");
    } else {
        show_error(title, message);
    }
}

#[cfg(target_os = "macos")]
fn init_macos_app_menu() {
    let menu = Menu::new();
    let app_menu = Submenu::new("Agent Hub", true);
    let _ = app_menu.append(&PredefinedMenuItem::quit(None));
    let edit_menu = Submenu::new("Edit", true);
    let _ = edit_menu.append_items(&[
        &PredefinedMenuItem::undo(None),
        &PredefinedMenuItem::redo(None),
        &PredefinedMenuItem::separator(),
        &PredefinedMenuItem::cut(None),
        &PredefinedMenuItem::copy(None),
        &PredefinedMenuItem::paste(None),
        &PredefinedMenuItem::select_all(None),
    ]);
    let _ = menu.append_items(&[&app_menu, &edit_menu]);
    menu.init_for_nsapp();
}

#[cfg(windows)]
fn show_error(title: &str, message: &str) {
    let title = wide(title);
    let message = wide(message);
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            message.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
}

#[cfg(windows)]
fn wide(text: &str) -> Vec<u16> {
    OsStr::new(text)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(target_os = "macos")]
fn show_error(title: &str, message: &str) {
    let escape = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let script = format!(
        "display alert \"{}\" message \"{}\" as critical",
        escape(title),
        escape(message)
    );
    let shown = Command::new("osascript")
        .args(["-e", &script])
        .status()
        .is_ok_and(|status| status.success());
    if !shown {
        let _ = writeln!(std::io::stderr(), "error: {title}: {message}");
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn show_error(title: &str, message: &str) {
    let _ = writeln!(std::io::stderr(), "error: {title}: {message}");
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{icon_state_for, should_prebuild_webviews, tooltip_for};
    use crate::desktop::config::DesktopConfig;
    use crate::desktop::icon::IconState;
    use crate::desktop::runtime::RuntimeSnapshot;

    #[test]
    fn hidden_start_defers_webviews_except_for_smoke_checks() {
        let root = Path::new(r"D:\Data\agent-hub");
        let parse = |args: &[&str]| {
            DesktopConfig::parse_args_in_dir(args.iter().copied(), root).expect("valid args")
        };
        assert!(!should_prebuild_webviews(&parse(&["--start-hidden"])));
        assert!(should_prebuild_webviews(&parse(&[
            "--start-hidden",
            "--smoke"
        ])));
        assert!(should_prebuild_webviews(&parse(&[])));
    }

    #[test]
    fn tray_alert_only_tracks_owner_facing_decisions_and_tooltip_names_both_tiers() {
        let architect_only = RuntimeSnapshot {
            globally_paused: false,
            open_human_decisions: 0,
            open_architect_decisions: 3,
        };
        assert_eq!(icon_state_for(architect_only), IconState::Normal);
        assert_eq!(
            tooltip_for(architect_only),
            "Agent Hub — 运行中 · 审阅席处置中 3 个"
        );

        let both = RuntimeSnapshot {
            globally_paused: false,
            open_human_decisions: 2,
            open_architect_decisions: 3,
        };
        assert_eq!(icon_state_for(both), IconState::Alert);
        assert_eq!(
            tooltip_for(both),
            "Agent Hub — 待主人拍板 2 个 · 审阅席处置中 3 个"
        );

        let human_only = RuntimeSnapshot {
            globally_paused: false,
            open_human_decisions: 1,
            open_architect_decisions: 0,
        };
        assert_eq!(icon_state_for(human_only), IconState::Alert);
        assert_eq!(tooltip_for(human_only), "Agent Hub — 1 个待主人拍板");

        let paused = RuntimeSnapshot {
            globally_paused: true,
            open_human_decisions: 2,
            open_architect_decisions: 3,
        };
        assert_eq!(icon_state_for(paused), IconState::Paused);
        assert_eq!(tooltip_for(paused), "Agent Hub — 已全局急停");

        let idle = RuntimeSnapshot::default();
        assert_eq!(icon_state_for(idle), IconState::Normal);
        assert_eq!(tooltip_for(idle), "Agent Hub — 运行中");
    }
}
