//! Task 0011 T5 — `mcp-servers.toml` schema, load/validate, and file
//! discovery for the harness MCP host seam. Mirrors the llm_config.rs
//! test conventions (deterministic temp paths, named-error matches! +
//! Display-substring pins, injected env closures). Zero network.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serious_tavern::cli::CliOverrides;
use serious_tavern::mcp::{McpConfigError, McpDomain, McpServerEntry, McpServersConfig};

const SAMPLE: &str = r#"
[servers.calendar]

[servers.lore]
enabled = false

[servers.rules]
path = "/opt/mcp/mcp-rules"
"#;

static COUNTER: AtomicUsize = AtomicUsize::new(0);

/// Unique temp path (deterministic: pid + counter, no wall clock).
fn temp_path(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("st-mcp-cfg-{}-{n}-{tag}.toml", std::process::id()))
}

fn no_env(_key: &str) -> Result<String, std::env::VarError> {
    Err(std::env::VarError::NotPresent)
}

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

fn write(path: &Path, contents: &str) {
    std::fs::write(path, contents).expect("write fixture");
}

#[test]
fn discovery_precedence_cli_over_env_over_default() {
    let cli = CliOverrides {
        mcp_config: Some(PathBuf::from("/cli/mcp-servers.toml")),
        ..Default::default()
    };
    assert_eq!(
        McpServersConfig::locate(&cli, &no_env),
        PathBuf::from("/cli/mcp-servers.toml")
    );

    let cli = CliOverrides::default();
    assert_eq!(
        McpServersConfig::locate(
            &cli,
            &env_from(&[("ST_MCP_CONFIG", "/env/mcp-servers.toml")])
        ),
        PathBuf::from("/env/mcp-servers.toml")
    );

    // Blank env value falls through to the exe-dir default.
    let default = McpServersConfig::locate(&cli, &env_from(&[("ST_MCP_CONFIG", "  ")]));
    assert_eq!(default.file_name().unwrap(), "mcp-servers.toml");
    assert!(default.is_absolute(), "exe-dir default must be absolute");
}

#[test]
fn missing_file_is_a_named_io_not_found_error() {
    // main.rs keys the "absent = MCP disabled" branch off the io error
    // kind, so the NotFound kind must survive the mapping.
    let err = McpServersConfig::load(&temp_path("does-not-exist")).expect_err("must fail");
    assert!(
        matches!(&err, McpConfigError::Io { source, .. }
            if source.kind() == std::io::ErrorKind::NotFound),
        "got {err:?}"
    );
    assert!(err.to_string().contains("mcp config file"), "got {err}");
}

#[test]
fn parses_sample_config() {
    let path = temp_path("sample");
    write(&path, SAMPLE);
    let config = McpServersConfig::load(&path).expect("load sample");
    assert_eq!(config.servers.len(), 3);
    // Presence = opt-in: an entry with no fields is enabled with no
    // binary override (serde default).
    assert_eq!(
        config.servers[&McpDomain::Calendar],
        McpServerEntry {
            enabled: true,
            path: None,
        }
    );
    assert_eq!(
        config.servers[&McpDomain::Lore],
        McpServerEntry {
            enabled: false,
            path: None,
        }
    );
    // An absolute path override parses (validation accepts it).
    assert_eq!(
        config.servers[&McpDomain::Rules].path,
        Some(PathBuf::from("/opt/mcp/mcp-rules"))
    );
    std::fs::remove_file(&path).ok();
}

#[test]
fn empty_config_is_all_disabled() {
    // Missing file = disabled at the call site; an empty (or comment-
    // only) file parses to the same empty registry.
    let path = temp_path("empty");
    write(&path, "");
    let config = McpServersConfig::load(&path).expect("empty file must load");
    assert!(config.servers.is_empty());
    std::fs::remove_file(&path).ok();
}

#[test]
fn unknown_server_name_is_a_parse_error() {
    // The [roles] precedent: unknown enum keys are parse errors.
    let path = temp_path("unknown-server");
    write(&path, "[servers.dragons]\nenabled = true\n");
    let err = McpServersConfig::load(&path).expect_err("must fail");
    assert!(matches!(err, McpConfigError::Parse { .. }), "got {err:?}");
    assert!(err.to_string().contains("parsing"), "got {err}");
    std::fs::remove_file(&path).ok();
}

#[test]
fn unknown_field_is_a_parse_error() {
    // Entry level: deny_unknown_fields rejects a per-server args field
    // (children parse only --store; an args field would paint T6 into
    // a corner) and any other typo.
    let path = temp_path("unknown-entry-field");
    write(&path, "[servers.calendar]\nargs = []\n");
    let err = McpServersConfig::load(&path).expect_err("must fail");
    assert!(matches!(err, McpConfigError::Parse { .. }), "got {err:?}");
    std::fs::remove_file(&path).ok();

    // Top level: an unknown table is rejected too.
    let path = temp_path("unknown-top-field");
    write(&path, "[extra]\nx = 1\n");
    let err = McpServersConfig::load(&path).expect_err("must fail");
    assert!(matches!(err, McpConfigError::Parse { .. }), "got {err:?}");
    std::fs::remove_file(&path).ok();
}

#[test]
fn domain_handles_are_lowercase_and_all_eight_parse() {
    // Pins the serde naming (all 8 lowercase handles parse to their
    // variants) and the key() handles used in validation error fields —
    // the two must agree.
    let expected = [
        (McpDomain::Calendar, "calendar"),
        (McpDomain::Rules, "rules"),
        (McpDomain::Characters, "characters"),
        (McpDomain::Edges, "edges"),
        (McpDomain::Orgs, "orgs"),
        (McpDomain::Items, "items"),
        (McpDomain::Narrative, "narrative"),
        (McpDomain::Lore, "lore"),
    ];
    let mut body = String::new();
    for (domain, handle) in expected {
        assert_eq!(domain.key(), handle);
        body.push_str(&format!("[servers.{handle}]\n"));
    }
    let path = temp_path("all-domains");
    write(&path, &body);
    let config = McpServersConfig::load(&path).expect("load all domains");
    assert_eq!(config.servers.len(), 8);
    for (domain, _) in expected {
        assert!(config.servers.contains_key(&domain), "{domain:?} missing");
    }
    std::fs::remove_file(&path).ok();
}

#[test]
fn relative_path_override_is_a_validation_error() {
    // Relative paths resolve unpredictably against a spawned child's
    // CWD — the override must be absolute (default locate is T6's,
    // always absolute by construction).
    let path = temp_path("relative-path");
    write(&path, "[servers.calendar]\npath = \"mcp-calendar\"\n");
    let err = McpServersConfig::load(&path).expect_err("must fail");
    assert!(
        matches!(&err, McpConfigError::Validation { field, .. }
            if field == "servers.calendar.path"),
        "got {err:?}"
    );
    assert!(err.to_string().contains("absolute"), "got {err}");
    std::fs::remove_file(&path).ok();
}
