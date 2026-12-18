//! Application factory for the Serious Tavern backend.
//!
//! A single backend serves both the JSON API (under `/api`) and the built
//! static frontend (from `client/dist` when it exists).

pub mod arcs;
pub mod assembly;
pub mod beliefs;
pub mod calendar;
pub mod campaign;
pub mod chapters;
pub mod characters;
pub mod chronicle;
pub mod cli;
pub mod compaction;
pub mod config;
pub mod edges;
pub mod flow;
pub mod game;
pub mod health;
pub mod ids;
pub mod items;
pub mod llm;
pub mod mcp;
pub mod memory;
pub mod migrations;
pub mod orgs;
pub mod pipeline;
pub mod prompt_config;
pub mod recall;
pub mod reputation;
pub mod rules;
pub mod simulation;
pub mod store;
pub mod threads;
pub mod tombstone;
pub mod visibility;

use std::path::PathBuf;

use axum::{Router, routing::get};
use config::Settings;
use tower_http::services::ServeDir;

/// Build the application router.
///
/// Future: database connections and game-state loading attach here, once
/// the persistence work lands (see docs/architecture.md → Open questions).
pub fn create_app(settings: Settings) -> Router {
    let _ = &settings; // reserved for middleware/logging driven by settings

    let mut app = Router::new().route("/api/health", get(health::health));

    // Serve the built frontend when present (dev and local runs). The
    // distribution task embeds client/dist into the release binary instead.
    let dist = frontend_dist();
    if dist.is_dir() {
        app = app.fallback_service(ServeDir::new(dist));
    }

    app
}

/// Location of the built frontend, relative to the repo root — which is the
/// working directory whenever the app is started via `make`.
fn frontend_dist() -> PathBuf {
    PathBuf::from("client/dist")
}
