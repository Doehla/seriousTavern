//! LLM model-config file (`models.toml`, game_system.md §6.7; task 0004).
//!
//! App-level config holding connection **profiles** (one per configured
//! LLM endpoint) and **role wiring** (stable model handles → profile
//! names). Loaded at launch, saveable back to the same file atomically.
//! Secrets are never inline: a profile references an env var by name.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde::{Deserialize, Serialize};

use crate::cli::CliOverrides;

/// Default config file name, looked for beside the executable.
pub const MODELS_CONFIG_FILE_NAME: &str = "models.toml";

/// Env var overriding the config file location (below CLI flags).
pub const MODELS_CONFIG_ENV: &str = "ST_MODELS_CONFIG";

/// Wire format of an OpenAI-compatible endpoint (acceptance §6.7 T2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WireFormat {
    /// POST {base}/chat/completions
    Chat,
    /// POST {base}/completions
    Completions,
}

/// Source class of a profile — both first-class (§6.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SourceClass {
    SelfHosted,
    Web,
}

/// Stable model handles (§6.7 roles). Roles are identifiers, not config:
/// unknown keys in `[roles]` are a parse error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Narration,
    Embedding,
    Summarization,
    SceneTracker,
    Simulation,
}

impl Role {
    /// All known roles, in declaration order.
    pub const ALL: [Role; 5] = [
        Role::Narration,
        Role::Embedding,
        Role::Summarization,
        Role::SceneTracker,
        Role::Simulation,
    ];
}

/// Generation parameters (all optional; §6.7 profile fields).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GenParams {
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub temperature: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub top_p: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub stop: Option<Vec<String>>,
}

/// One configured LLM endpoint connection (§6.7 "profile record").
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    /// Endpoint base URL, e.g. `http://localhost:1234/v1`.
    pub base_url: String,
    /// Model id as the endpoint knows it.
    pub model: String,
    /// Wire format for text generation.
    pub format: WireFormat,
    /// Env var NAME holding the API key — never the key itself.
    /// Unset/empty at call time ⇒ no auth header (§6.7, T2 rule).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub api_key_env: Option<String>,
    /// Self-hosted vs web; switching a role between them is a config
    /// change, not code (§6.7).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub source: Option<SourceClass>,
    /// Ordered fallback profile names (tried in order when the primary
    /// is unavailable; §6.7 "fallback & quality tiers").
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub fallback: Vec<String>,
    /// Generation parameters.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub params: Option<GenParams>,
}

/// Parsed `models.toml`: the profile registry plus role wiring.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct LlmConfig {
    /// Profile registry, keyed by profile name.
    pub profiles: BTreeMap<String, Profile>,
    /// Role wiring: stable handle → profile name (§6.7).
    pub roles: BTreeMap<Role, String>,
}

/// Named errors for the LLM config layer (hand-rolled, per repo
/// convention — no thiserror).
#[derive(Debug)]
pub enum LlmConfigError {
    /// Filesystem failure reading/writing the config file.
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    /// TOML parse failure (syntax, unknown field, bad enum value,
    /// unknown role handle in `[roles]`).
    Parse {
        path: PathBuf,
        source: toml::de::Error,
    },
    /// TOML serialize failure (unreachable for validated shapes).
    Serialize { source: toml::ser::Error },
    /// Structural/wiring validation failure with a field path.
    Validation { field: String, message: String },
}

impl fmt::Display for LlmConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => {
                write!(f, "config file {}: {source}", path.display())
            }
            Self::Parse { path, source } => {
                write!(f, "parsing {}: {source}", path.display())
            }
            Self::Serialize { source } => write!(f, "serializing config: {source}"),
            Self::Validation { field, message } => {
                write!(f, "invalid config at {field}: {message}")
            }
        }
    }
}

impl std::error::Error for LlmConfigError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::Parse { source, .. } => Some(source),
            Self::Serialize { source } => Some(source),
            Self::Validation { .. } => None,
        }
    }
}

impl LlmConfig {
    /// Resolve the config file location with layered precedence:
    /// CLI `--models-config` > env `ST_MODELS_CONFIG` > `models.toml`
    /// beside the executable. The env closure is injected so tests can
    /// supply variables without touching the process environment
    /// (mirrors `config::Settings::resolve`).
    pub fn locate(
        cli: &CliOverrides,
        env: &dyn Fn(&str) -> Result<String, std::env::VarError>,
    ) -> PathBuf {
        if let Some(path) = &cli.models_config {
            return path.clone();
        }
        if let Ok(value) = env(MODELS_CONFIG_ENV)
            && !value.trim().is_empty()
        {
            return PathBuf::from(value.trim());
        }
        let dir = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|p| p.to_path_buf()))
            .unwrap_or_default();
        dir.join(MODELS_CONFIG_FILE_NAME)
    }

    /// Read + parse + validate the config file at `path`.
    pub fn load(path: &Path) -> Result<Self, LlmConfigError> {
        let contents = std::fs::read_to_string(path).map_err(|source| LlmConfigError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let config: Self = toml::from_str(&contents).map_err(|source| LlmConfigError::Parse {
            path: path.to_path_buf(),
            source,
        })?;
        config.validate()?;
        Ok(config)
    }

    /// Validate, then save back to `path` atomically: canonical TOML
    /// rewrite via temp file + fsync + rename in the same directory
    /// (no partial writes; comments are not preserved — D4).
    pub fn save_atomic(&self, path: &Path) -> Result<(), LlmConfigError> {
        self.validate()?;
        let contents =
            toml::to_string_pretty(self).map_err(|source| LlmConfigError::Serialize { source })?;
        let tmp = atomic_tmp_path(path);
        write_fsync(&tmp, &contents)?;
        match std::fs::rename(&tmp, path) {
            Ok(()) => Ok(()),
            Err(source) => {
                let _ = std::fs::remove_file(&tmp);
                Err(LlmConfigError::Io {
                    path: path.to_path_buf(),
                    source,
                })
            }
        }
    }
}

/// Temp path for atomic save: sibling of the target, made unique with
/// the process id + a monotonic counter so concurrent writers never
/// clobber each other's half-written file (review nit 1).
fn atomic_tmp_path(path: &Path) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(format!(".{}.{}.tmp", std::process::id(), n));
    PathBuf::from(tmp)
}

/// Write `contents` to `path`, fsync, and close — the pre-rename step
/// of an atomic save. On failure the temp file is removed so no garbage
/// is left behind (review nit 2). Errors surface as Io with the path.
fn write_fsync(path: &Path, contents: &str) -> Result<(), LlmConfigError> {
    use std::io::Write;
    let mut file = std::fs::File::create(path).map_err(|source| LlmConfigError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let result = file
        .write_all(contents.as_bytes())
        .and_then(|()| file.sync_all());
    if let Err(source) = result {
        let _ = std::fs::remove_file(path);
        return Err(LlmConfigError::Io {
            path: path.to_path_buf(),
            source,
        });
    }
    Ok(())
}

impl LlmConfig {
    /// Structural + wiring validation (T2 scope: fields, enums via
    /// serde, reference integrity). Graph properties of fallback
    /// chains (cycles) are resolution-time concerns (T3).
    pub fn validate(&self) -> Result<(), LlmConfigError> {
        for (name, profile) in &self.profiles {
            validate_profile(name, profile)?;
            for (i, target) in profile.fallback.iter().enumerate() {
                if !self.profiles.contains_key(target) {
                    return Err(LlmConfigError::Validation {
                        field: format!("profiles.{name}.fallback[{i}]"),
                        message: format!("unknown profile {target:?}"),
                    });
                }
            }
        }
        for (role, profile_name) in &self.roles {
            if !self.profiles.contains_key(profile_name) {
                return Err(LlmConfigError::Validation {
                    field: format!("roles.{}", role.key()),
                    message: format!("unknown profile {profile_name:?}"),
                });
            }
        }
        Ok(())
    }
}

impl Role {
    /// Stable snake_case handle used in `[roles]` keys and error
    /// messages, derived from the serde naming so config keys and
    /// messages can never drift apart.
    pub fn key(&self) -> String {
        serde_json::to_value(self)
            .ok()
            .and_then(|value| value.as_str().map(str::to_string))
            .unwrap_or_default()
    }
}

/// Env var name grammar: `[A-Za-z_][A-Za-z0-9_]*` (non-empty).
fn is_valid_env_var_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Field-level validation of one profile (reference checks live in
/// `LlmConfig::validate`, which has the registry in scope).
fn validate_profile(name: &str, profile: &Profile) -> Result<(), LlmConfigError> {
    let invalid = |field: String, message: String| LlmConfigError::Validation { field, message };
    if name.trim().is_empty() {
        return Err(invalid(
            "profiles.<name>".into(),
            "empty profile name".into(),
        ));
    }
    if profile.base_url.trim().is_empty() {
        return Err(invalid(
            format!("profiles.{name}.base_url"),
            "empty base URL".into(),
        ));
    }
    if !(profile.base_url.starts_with("http://") || profile.base_url.starts_with("https://")) {
        return Err(invalid(
            format!("profiles.{name}.base_url"),
            format!(
                "must start with http:// or https://, got {:?}",
                profile.base_url
            ),
        ));
    }
    // Review nit 3: the scheme alone is not a URL — require a host.
    let after_scheme = profile.base_url.split_once("://").map(|(_, rest)| rest);
    if after_scheme.map(str::trim).unwrap_or("").is_empty() {
        return Err(invalid(
            format!("profiles.{name}.base_url"),
            format!("missing host after scheme, got {:?}", profile.base_url),
        ));
    }
    if profile.model.trim().is_empty() {
        return Err(invalid(
            format!("profiles.{name}.model"),
            "empty model id".into(),
        ));
    }
    if let Some(key_env) = &profile.api_key_env
        && !is_valid_env_var_name(key_env)
    {
        return Err(invalid(
            format!("profiles.{name}.api_key_env"),
            format!("{key_env:?} is not a valid env var name"),
        ));
    }
    if let Some(params) = &profile.params {
        validate_params(name, params)?;
    }
    Ok(())
}

/// Generation-parameter ranges (§6.7): temperature 0..=2, top_p (0, 1],
/// max_tokens >= 1, stop entries non-empty. NaN fails range checks.
fn validate_params(name: &str, params: &GenParams) -> Result<(), LlmConfigError> {
    let invalid = |field: String, message: String| LlmConfigError::Validation { field, message };
    if let Some(t) = params.temperature
        && !(0.0..=2.0).contains(&t)
    {
        return Err(invalid(
            format!("profiles.{name}.params.temperature"),
            format!("{t} outside 0..=2"),
        ));
    }
    if let Some(p) = params.top_p
        && !(p > 0.0 && p <= 1.0)
    {
        return Err(invalid(
            format!("profiles.{name}.params.top_p"),
            format!("{p} outside (0, 1]"),
        ));
    }
    if let Some(max) = params.max_tokens
        && max == 0
    {
        return Err(invalid(
            format!("profiles.{name}.params.max_tokens"),
            "must be >= 1".into(),
        ));
    }
    if let Some(stop) = &params.stop
        && stop.iter().any(|s| s.trim().is_empty())
    {
        return Err(invalid(
            format!("profiles.{name}.params.stop"),
            "empty stop sequence".into(),
        ));
    }
    Ok(())
}
