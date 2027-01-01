//! Local HTTP REST + SSE facade over [`crate::Hub`].
//!
//! Git/worktree/gate operations go through [`crate::GitPhaseEngine`]. Production
//! wiring uses [`crate::LocalGitEngine`]; the public [`app`] builder accepts
//! any shared implementation so WP-02 can be replaced or faked at the seam.

mod error;
mod events;
mod handlers;
mod harness;
mod input;
mod operations;
mod runners;
mod state;
mod web;

use std::path::Path;
use std::sync::Arc;

use axum::{
    Router,
    routing::{get, post, put},
};
use tower_http::compression::CompressionLayer;

pub use error::ApiError;
pub(crate) use state::PublishedEvent;
pub use state::{AppState, EventBus, ServerGitEngine, ServerOptions, SharedGitEngine};

use crate::HubError;

pub fn router(state: AppState) -> Router {
    let api = Router::new()
        .route("/api/health", get(handlers::health))
        .route(
            "/api/initiatives",
            get(handlers::list_initiatives).post(handlers::create_initiative),
        )
        .route(
            "/api/initiatives/{id}",
            get(handlers::get_initiative).patch(handlers::patch_initiative),
        )
        .route(
            "/api/initiatives/{id}/lock-blueprint",
            post(handlers::lock_blueprint),
        )
        .route(
            "/api/initiatives/{id}/blueprint",
            put(handlers::update_blueprint),
        )
        .route(
            "/api/initiatives/{id}/timeline",
            get(handlers::initiative_timeline),
        )
        .route(
            "/api/initiatives/{id}/usage",
            get(handlers::initiative_usage),
        )
        .route(
            "/api/initiatives/{id}/complete",
            post(handlers::complete_initiative),
        )
        .route(
            "/api/initiatives/{id}/cancel",
            post(handlers::cancel_initiative),
        )
        .route(
            "/api/initiatives/{id}/pause",
            post(handlers::pause_initiative),
        )
        .route(
            "/api/initiatives/{id}/resume",
            post(handlers::resume_initiative),
        )
        .route(
            "/api/initiatives/{id}/cleanup",
            post(handlers::cleanup_initiative),
        )
        .route(
            "/api/initiatives/{id}/dsh-sessions/cleanup",
            post(handlers::cleanup_dsh_sessions),
        )
        .route(
            "/api/dsh-sessions/cleanup-result",
            post(handlers::dsh_sessions_cleanup_result),
        )
        .route(
            "/api/initiatives/{id}/work-packages",
            get(handlers::list_work_packages_for_initiative).post(handlers::create_work_packages),
        )
        .route("/api/work-packages", get(handlers::list_all_work_packages))
        .route("/api/sessions", get(handlers::list_sessions))
        .route("/api/work-packages/{id}", get(handlers::get_work_package))
        .route(
            "/api/work-packages/{id}/claim",
            post(handlers::claim_work_package),
        )
        .route(
            "/api/work-packages/{id}/submit",
            post(handlers::submit_work_package),
        )
        .route(
            "/api/work-packages/{id}/review",
            post(handlers::review_work_package),
        )
        .route(
            "/api/work-packages/{id}/escalate",
            post(handlers::escalate_work_package),
        )
        .route(
            "/api/work-packages/{id}/heartbeat",
            post(handlers::heartbeat_work_package),
        )
        .route(
            "/api/work-packages/{id}/pause",
            post(handlers::pause_work_package),
        )
        .route(
            "/api/work-packages/{id}/resume",
            post(handlers::resume_work_package),
        )
        .route(
            "/api/work-packages/{id}/sessions",
            get(handlers::get_sessions).post(handlers::upsert_session),
        )
        .route(
            "/api/work-packages/{id}/handoffs",
            get(handlers::list_handoffs).post(handlers::create_handoff),
        )
        .route(
            "/api/work-packages/{id}/handoffs/latest",
            get(handlers::latest_handoff),
        )
        .route(
            "/api/work-packages/{id}/timeline",
            get(handlers::work_package_timeline),
        )
        .route("/api/decisions", get(handlers::list_decisions))
        .route(
            "/api/decisions/{id}/resolve",
            post(handlers::resolve_decision),
        )
        .route(
            "/api/decisions/{id}/architect-resolve",
            post(handlers::architect_resolve_decision),
        )
        .route(
            "/api/decisions/{id}/escalate",
            post(handlers::escalate_decision),
        )
        .route(
            "/api/config",
            get(handlers::get_config).patch(handlers::patch_config),
        )
        .route("/api/usage/report", post(handlers::report_usage))
        .route(
            "/api/usage/sync-architect",
            post(handlers::sync_architect_usage),
        )
        .route("/api/control/pause", post(handlers::pause_all))
        .route("/api/control/resume", post(handlers::resume_all))
        .route("/api/status", get(handlers::status))
        .route("/api/harness/status", get(harness::status))
        .route("/api/harness/preview", post(harness::preview))
        .route(
            "/api/harness/seats",
            get(harness::get_seats).put(harness::save_seats),
        )
        .route(
            "/api/harness/profiles",
            get(harness::get_profiles).put(harness::save_profiles),
        )
        .route("/api/harness/apply", post(harness::apply))
        .route("/api/harness/uninstall", post(harness::uninstall))
        .route("/api/runners/status", get(runners::status))
        .route("/api/runners/{id}/logs", get(runners::logs))
        .route("/api/runners/{id}/restart", post(runners::restart))
        .route("/api/runners/{id}/toggle", post(runners::toggle))
        .route("/api/events", get(events::events))
        .layer(CompressionLayer::new().gzip(true).br(true));

    Router::new()
        .route("/", get(web::index))
        .route("/panel", get(web::panel))
        .route("/guide", get(web::guide))
        .route("/assets/{*path}", get(web::asset))
        .merge(api)
        .method_not_allowed_fallback(handlers::method_not_allowed)
        .fallback(handlers::not_found)
        .with_state(state)
}

/// Open the SQLite WAL database and construct the HTTP application with an
/// injected Git/worktree/gate engine.
pub fn app(
    db_path: impl AsRef<Path>,
    git: SharedGitEngine,
    options: ServerOptions,
) -> Result<Router, HubError> {
    let state = AppState::open(db_path, git, options)?;
    Ok(router(state))
}

/// Default production state: the real local Git engine.
pub fn local_app(db_path: impl AsRef<Path>) -> Result<Router, HubError> {
    app(
        db_path,
        Arc::new(crate::LocalGitEngine::default()),
        ServerOptions::default(),
    )
}
