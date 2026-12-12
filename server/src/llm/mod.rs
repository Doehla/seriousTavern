//! LLM access layer (game_system.md §6.7; task 0004).
//!
//! - [`config`]: the app-level `models.toml` — connection profiles +
//!   role wiring; load/validate/atomic save-back + file discovery.
//! - [`registry`]: profile registry + role→profile resolution with
//!   fallback-chain walking and cycle detection (T3).
//! - [`transport`]: the injectable transport seam — fake (tests/smoke)
//!   and real HTTP impls (T4).
//! - [`client`]: the `LlmClient` wrapper (the pipeline's "LLM wrapper"
//!   argument) over registry + transport (T4).

pub mod client;
pub mod config;
pub mod registry;
pub mod transport;

pub use client::{ChatMsg, EnvFn, LlmClient, LlmError, resolve_key};
pub use config::{
    GenParams, LlmConfig, LlmConfigError, MODELS_CONFIG_ENV, MODELS_CONFIG_FILE_NAME, Profile,
    Role, SourceClass, WireFormat,
};
pub use registry::{Registry, ResolveError};
pub use transport::{FakeTransport, HttpRequest, HttpResponse, HttpTransport, Transport};
