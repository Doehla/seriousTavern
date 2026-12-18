//! Command-line flag parsing — the highest-precedence config layer.

use std::path::PathBuf;

/// Parsed command-line overrides (only flags actually passed).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct CliOverrides {
    pub app_name: Option<String>,
    pub debug: Option<bool>,
    pub host: Option<String>,
    pub port: Option<u16>,
    /// LLM model-config file location (§6.7; overrides ST_MODELS_CONFIG
    /// and the exe-dir default).
    pub models_config: Option<PathBuf>,
    /// Game store path (task 0011 T5; overrides ST_STORE_PATH). No
    /// exe-dir default — runtime data, not beside-exe config; absent
    /// ⇒ MCP servers are not spawned.
    pub store: Option<PathBuf>,
    /// MCP servers.toml location (task 0011 T5; overrides ST_MCP_CONFIG
    /// and the exe-dir default).
    pub mcp_config: Option<PathBuf>,
}

/// Parse CLI arguments (excluding the program name). `-h`/`--help` is
/// handled by the caller; here it would surface as an unknown argument.
pub fn parse_args(args: &[String]) -> Result<CliOverrides, String> {
    let mut out = CliOverrides::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--app-name" => out.app_name = Some(take_value(args, &mut i, "--app-name")?),
            "--debug" => out.debug = Some(true),
            "--host" => out.host = Some(take_value(args, &mut i, "--host")?),
            "--port" => {
                let raw = take_value(args, &mut i, "--port")?;
                out.port = Some(
                    raw.parse()
                        .map_err(|_| format!("invalid port {raw:?} for --port"))?,
                );
            }
            "--models-config" => {
                out.models_config =
                    Some(PathBuf::from(take_value(args, &mut i, "--models-config")?));
            }
            "--store" => {
                out.store = Some(PathBuf::from(take_value(args, &mut i, "--store")?));
            }
            "--mcp-config" => {
                out.mcp_config = Some(PathBuf::from(take_value(args, &mut i, "--mcp-config")?));
            }
            other => return Err(format!("unexpected argument {other:?}")),
        }
        i += 1;
    }
    Ok(out)
}

fn take_value(args: &[String], i: &mut usize, name: &str) -> Result<String, String> {
    *i += 1;
    args.get(*i)
        .cloned()
        .ok_or_else(|| format!("missing value for {name}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_all_flags() {
        let got = parse_args(&args(&[
            "--app-name",
            "X",
            "--debug",
            "--host",
            "h",
            "--port",
            "1",
            "--models-config",
            "/tmp/models.toml",
            "--store",
            "/tmp/store",
            "--mcp-config",
            "/tmp/mcp-servers.toml",
        ]))
        .unwrap();
        assert_eq!(
            got,
            CliOverrides {
                app_name: Some("X".to_string()),
                debug: Some(true),
                host: Some("h".to_string()),
                port: Some(1),
                models_config: Some(PathBuf::from("/tmp/models.toml")),
                store: Some(PathBuf::from("/tmp/store")),
                mcp_config: Some(PathBuf::from("/tmp/mcp-servers.toml")),
            }
        );
    }

    #[test]
    fn empty_args_yield_defaults() {
        assert_eq!(parse_args(&args(&[])).unwrap(), CliOverrides::default());
    }

    #[test]
    fn unknown_argument_is_an_error() {
        assert!(parse_args(&args(&["--nope"])).is_err());
    }

    #[test]
    fn missing_value_is_an_error() {
        assert!(parse_args(&args(&["--port"])).is_err());
    }

    #[test]
    fn missing_value_for_store_and_mcp_config_is_an_error() {
        assert!(parse_args(&args(&["--store"])).is_err());
        assert!(parse_args(&args(&["--mcp-config"])).is_err());
    }

    #[test]
    fn invalid_port_is_an_error() {
        assert!(parse_args(&args(&["--port", "abc"])).is_err());
    }
}
