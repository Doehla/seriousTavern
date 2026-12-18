//! Runtime settings, loaded with layered precedence:
//! defaults < config file < environment variables < command-line flags.

use std::path::{Path, PathBuf};

use crate::cli::CliOverrides;

/// Name of the config file looked for beside the executable.
pub const CONFIG_FILE_NAME: &str = "serious-tavern.env";

/// Env var carrying the game store path (task 0011 T5; below the CLI
/// `--store` flag, above nothing — there is no exe-dir default).
pub const ST_STORE_PATH_ENV: &str = "ST_STORE_PATH";

/// Runtime settings for the Serious Tavern backend.
#[derive(Debug, Clone)]
pub struct Settings {
    pub app_name: String,
    pub debug: bool,
    pub host: String,
    pub port: u16,
    /// Game store path (task 0011 T5): CLI `--store` > env
    /// `ST_STORE_PATH` > none. No exe-dir default — runtime data, not
    /// beside-exe config; blank/whitespace-only values count as absent.
    /// Absent ⇒ MCP servers are not spawned.
    pub store_path: Option<PathBuf>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            app_name: "Serious Tavern".to_string(),
            debug: false,
            host: "127.0.0.1".to_string(),
            port: 8000,
            store_path: None,
        }
    }
}

impl Settings {
    /// Build settings by layering, lowest precedence first: defaults,
    /// config file, environment variables, CLI flags. `env` is injected so
    /// tests can supply variables without touching the process environment.
    pub fn resolve(
        config_path: Option<&Path>,
        env: &dyn Fn(&str) -> Result<String, std::env::VarError>,
        cli: &CliOverrides,
    ) -> Self {
        let mut s = Self::default();
        if let Some(path) = config_path
            && let Ok(contents) = std::fs::read_to_string(path)
        {
            apply_vars(&mut s, &parse_env_file(&contents));
        }
        apply_vars(&mut s, &collect_env(env));
        // Store path (task 0011 T5): CLI `--store` > env `ST_STORE_PATH`
        // > none. Blank/whitespace-only counts as absent (trim-non-empty
        // convention, llm/config.rs). No exe-dir default — runtime data,
        // not beside-exe config.
        if let Ok(value) = env(ST_STORE_PATH_ENV)
            && !value.trim().is_empty()
        {
            s.store_path = Some(PathBuf::from(value.trim()));
        }
        apply_cli(&mut s, cli);
        s
    }

    /// Load settings the way the binary does: config file beside the
    /// executable (when found), real process environment, given CLI flags.
    /// Returns the settings plus the config-file path considered, for
    /// startup logging.
    pub fn load(cli: &CliOverrides) -> (Self, Option<PathBuf>) {
        let path = config_path();
        let settings = Self::resolve(path.as_deref(), &|key| std::env::var(key), cli);
        (settings, path)
    }
}

/// Path of the config file beside the running executable, if known.
pub fn config_path() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(CONFIG_FILE_NAME)))
}

fn collect_env(env: &dyn Fn(&str) -> Result<String, std::env::VarError>) -> Vec<(String, String)> {
    [
        "ST_APP_NAME",
        "ST_DEBUG",
        "ST_SERVER_HOST",
        "ST_SERVER_PORT",
    ]
    .iter()
    .filter_map(|key| env(key).ok().map(|v| ((*key).to_string(), v)))
    .collect()
}
/// Apply `KEY=VALUE` pairs onto settings, ignoring unknown keys.
fn apply_vars(s: &mut Settings, vars: &[(String, String)]) {
    for (key, value) in vars {
        match key.as_str() {
            "ST_APP_NAME" => s.app_name = value.clone(),
            "ST_SERVER_HOST" => s.host = value.clone(),
            "ST_DEBUG" => s.debug = parse_bool(value),
            "ST_SERVER_PORT" => {
                if let Ok(port) = value.parse() {
                    s.port = port;
                }
            }
            _ => {}
        }
    }
}

/// Parse dotenv-style content: `KEY=VALUE` lines; `#` comments, blank
/// lines, and unknown keys ignored; surrounding whitespace trimmed.
fn parse_env_file(contents: &str) -> Vec<(String, String)> {
    contents
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(|line| line.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .filter(|(k, _)| !k.is_empty())
        .collect()
}

/// Apply CLI overrides on top of everything else.
fn apply_cli(s: &mut Settings, cli: &CliOverrides) {
    if let Some(v) = &cli.app_name {
        s.app_name = v.clone();
    }
    if let Some(v) = cli.debug {
        s.debug = v;
    }
    if let Some(v) = &cli.host {
        s.host = v.clone();
    }
    if let Some(v) = cli.port {
        s.port = v;
    }
    if let Some(v) = &cli.store {
        s.store_path = Some(v.clone());
    }
}

/// Parse a boolean-ish value: "1" or a case-insensitive "true".
fn parse_bool(v: &str) -> bool {
    v == "1" || v.eq_ignore_ascii_case("true")
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn env_from(vars: &[(&str, &str)]) -> impl Fn(&str) -> Result<String, std::env::VarError> {
        let vars: Vec<(String, String)> = vars
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        move |key: &str| {
            vars.iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone())
                .ok_or(std::env::VarError::NotPresent)
        }
    }

    fn write_temp(name: &str, contents: &str) -> PathBuf {
        let path = std::env::temp_dir().join(name);
        std::fs::write(&path, contents).unwrap();
        path
    }

    #[test]
    fn defaults_match_product_expectations() {
        let s = Settings::default();
        assert_eq!(s.app_name, "Serious Tavern");
        assert!(!s.debug);
        assert_eq!(s.host, "127.0.0.1");
        assert_eq!(s.port, 8000);
        assert!(s.store_path.is_none());
    }

    #[test]
    fn parse_bool_accepts_one_and_true() {
        assert!(parse_bool("1"));
        assert!(parse_bool("TRUE"));
        assert!(parse_bool("True"));
        assert!(!parse_bool("0"));
        assert!(!parse_bool("false"));
        assert!(!parse_bool(""));
    }

    #[test]
    fn parse_env_file_ignores_comments_blanks_and_keeps_unknown() {
        let vars = parse_env_file("# comment\n\nST_APP_NAME= X \nOTHER=1\n");
        assert_eq!(
            vars,
            vec![
                ("ST_APP_NAME".to_string(), "X".to_string()),
                ("OTHER".to_string(), "1".to_string()),
            ]
        );
    }

    #[test]
    fn config_file_overrides_defaults() {
        let path = write_temp(
            "st-cfg-test-defaults.env",
            "ST_SERVER_PORT=9001\nST_DEBUG=1\n",
        );
        let s = Settings::resolve(Some(&path), &env_from(&[]), &CliOverrides::default());
        assert_eq!(s.port, 9001);
        assert!(s.debug);
        assert_eq!(s.app_name, "Serious Tavern");
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn env_overrides_config_file() {
        let path = write_temp(
            "st-cfg-test-env.env",
            "ST_SERVER_PORT=9001\nST_APP_NAME=From\n",
        );
        let s = Settings::resolve(
            Some(&path),
            &env_from(&[("ST_SERVER_PORT", "9002")]),
            &CliOverrides::default(),
        );
        assert_eq!(s.port, 9002);
        assert_eq!(s.app_name, "From");
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn cli_overrides_file_and_env() {
        let path = write_temp("st-cfg-test-cli.env", "ST_SERVER_PORT=9001\n");
        let cli = CliOverrides {
            port: Some(9003),
            host: Some("0.0.0.0".to_string()),
            ..Default::default()
        };
        let s = Settings::resolve(
            Some(&path),
            &env_from(&[("ST_SERVER_HOST", "1.2.3.4")]),
            &cli,
        );
        assert_eq!(s.port, 9003);
        assert_eq!(s.host, "0.0.0.0");
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn store_path_absent_without_cli_or_env() {
        let s = Settings::resolve(None, &env_from(&[]), &CliOverrides::default());
        assert!(s.store_path.is_none());
    }

    #[test]
    fn store_path_env_sets_path() {
        let s = Settings::resolve(
            None,
            &env_from(&[("ST_STORE_PATH", "/data/store")]),
            &CliOverrides::default(),
        );
        assert_eq!(s.store_path, Some(PathBuf::from("/data/store")));
    }

    #[test]
    fn store_path_cli_overrides_env() {
        let cli = CliOverrides {
            store: Some(PathBuf::from("/cli/store")),
            ..Default::default()
        };
        let s = Settings::resolve(None, &env_from(&[("ST_STORE_PATH", "/env/store")]), &cli);
        assert_eq!(s.store_path, Some(PathBuf::from("/cli/store")));
    }

    #[test]
    fn store_path_blank_env_is_absent() {
        let s = Settings::resolve(
            None,
            &env_from(&[("ST_STORE_PATH", "   ")]),
            &CliOverrides::default(),
        );
        assert!(s.store_path.is_none());
    }

    #[test]
    fn store_path_ignores_config_file() {
        // The store path layers CLI > env > none only (task 0011 T5):
        // runtime data, not beside-exe config — the .env file layer
        // does not feed it.
        let path = write_temp("st-cfg-test-store.env", "ST_STORE_PATH=/from-file\n");
        let s = Settings::resolve(Some(&path), &env_from(&[]), &CliOverrides::default());
        assert!(s.store_path.is_none());
        std::fs::remove_file(&path).unwrap();
    }
}
