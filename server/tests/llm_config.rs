//! Task 0004 T2 — LLM config (`models.toml`) schema, load/validate,
//! atomic save-back, and file discovery. All tests deterministic,
//! zero network (game_system.md §6.7).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serious_tavern::cli::CliOverrides;
use serious_tavern::llm::{LlmConfig, LlmConfigError, WireFormat};

const SAMPLE: &str = r#"
[profiles.lmstudio]
base_url = "http://localhost:1234/v1"
model = "qwen2.5-72b-instruct"
format = "chat"
api_key_env = "LMS_API_KEY"
source = "self-hosted"

[profiles.lmstudio.params]
temperature = 0.7
max_tokens = 2048

[profiles.web]
base_url = "https://api.example.com/v1"
model = "big-model"
format = "completions"
fallback = ["lmstudio"]

[roles]
narration = "lmstudio"
embedding = "web"
"#;

static COUNTER: AtomicUsize = AtomicUsize::new(0);

/// Unique temp path (deterministic: pid + counter, no wall clock).
fn temp_path(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("st-llm-cfg-{}-{n}-{tag}.toml", std::process::id()))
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

/// Any temp siblings of `path` (unique `.tmp` names, review nit 1).
fn tmp_leftovers(path: &Path) -> Vec<PathBuf> {
    let stem = path
        .file_stem()
        .expect("file stem")
        .to_string_lossy()
        .into_owned();
    std::fs::read_dir(path.parent().expect("parent"))
        .expect("read dir")
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy().starts_with(&stem))
                .unwrap_or(false)
                && p.extension().map(|e| e == "tmp").unwrap_or(false)
        })
        .collect()
}

#[test]
fn round_trip_parse_edit_save_parse_is_equal() {
    let path = temp_path("roundtrip");
    write(&path, SAMPLE);

    let mut loaded = LlmConfig::load(&path).expect("load sample");
    // Edit: retune a param and add a profile + wiring.
    let profile = loaded.profiles.get_mut("lmstudio").expect("lmstudio");
    profile.params.as_mut().expect("params").temperature = Some(0.3);
    loaded.profiles.insert(
        "extra".to_string(),
        serious_tavern::llm::Profile {
            base_url: "http://127.0.0.1:9/v1".to_string(),
            model: "m".to_string(),
            format: WireFormat::Chat,
            api_key_env: None,
            source: None,
            fallback: vec![],
            params: None,
        },
    );
    loaded
        .roles
        .insert(serious_tavern::llm::Role::Simulation, "extra".to_string());

    loaded.save_atomic(&path).expect("save");
    let reloaded = LlmConfig::load(&path).expect("reload");
    assert_eq!(loaded, reloaded, "round-trip must be lossless");
    assert_eq!(reloaded.profiles.len(), 3);
    assert_eq!(reloaded.roles.len(), 3);
    std::fs::remove_file(&path).ok();
}

#[test]
fn missing_file_is_a_named_io_error() {
    let err = LlmConfig::load(&temp_path("does-not-exist")).expect_err("must fail");
    assert!(matches!(err, LlmConfigError::Io { .. }), "got {err:?}");
    assert!(err.to_string().contains("config file"));
}

#[test]
fn unknown_field_is_a_parse_error() {
    let path = temp_path("unknown-field");
    write(
        &path,
        "[profiles.a]\nbase_url = \"http://x/v1\"\nmodel = \"m\"\nformat = \"chat\"\ntypo = 1\n",
    );
    let err = LlmConfig::load(&path).expect_err("must fail");
    assert!(matches!(err, LlmConfigError::Parse { .. }), "got {err:?}");
    std::fs::remove_file(&path).ok();
}

#[test]
fn unknown_role_handle_is_a_parse_error() {
    let path = temp_path("unknown-role");
    write(&path, "[roles]\nnarrator = \"web\"\n");
    let err = LlmConfig::load(&path).expect_err("must fail");
    assert!(matches!(err, LlmConfigError::Parse { .. }), "got {err:?}");
    std::fs::remove_file(&path).ok();
}

#[test]
fn unknown_fallback_reference_is_a_validation_error() {
    let path = temp_path("bad-fallback");
    write(
        &path,
        "[profiles.a]\nbase_url = \"http://x/v1\"\nmodel = \"m\"\nformat = \"chat\"\nfallback = [\"ghost\"]\n",
    );
    let err = LlmConfig::load(&path).expect_err("must fail");
    assert!(
        matches!(&err, LlmConfigError::Validation { field, .. } if field == "profiles.a.fallback[0]"),
        "got {err:?}"
    );
    std::fs::remove_file(&path).ok();
}

#[test]
fn unknown_role_profile_reference_is_a_validation_error() {
    let path = temp_path("bad-role-ref");
    write(&path, "[roles]\nnarration = \"ghost\"\n");
    let err = LlmConfig::load(&path).expect_err("must fail");
    assert!(
        matches!(&err, LlmConfigError::Validation { field, .. } if field == "roles.narration"),
        "got {err:?}"
    );
    std::fs::remove_file(&path).ok();
}

#[test]
fn inline_api_key_is_rejected() {
    // AC(3) "never inline": deny_unknown_fields must reject an inline
    // api_key field at parse time (review nit 4).
    let path = temp_path("inline-key");
    write(
        &path,
        "[profiles.a]\nbase_url = \"http://x/v1\"\nmodel = \"m\"\nformat = \"chat\"\napi_key = \"sk-secret\"\n",
    );
    let err = LlmConfig::load(&path).expect_err("must fail");
    assert!(matches!(err, LlmConfigError::Parse { .. }), "got {err:?}");
    std::fs::remove_file(&path).ok();
}

#[test]
fn invalid_fields_are_validation_errors() {
    let cases = [
        // (toml body fragment, expected error field suffix)
        (
            "base_url = \"ftp://x\"\nmodel = \"m\"\nformat = \"chat\"",
            "base_url",
        ),
        (
            "base_url = \"http://x/v1\"\nmodel = \"\"\nformat = \"chat\"",
            "model",
        ),
        (
            "base_url = \"http://x/v1\"\nmodel = \"m\"\nformat = \"chat\"\napi_key_env = \"9BAD\"",
            "api_key_env",
        ),
        (
            "base_url = \"http://x/v1\"\nmodel = \"m\"\nformat = \"chat\"\n[profiles.a.params]\ntemperature = 2.5",
            "temperature",
        ),
        (
            "base_url = \"http://x/v1\"\nmodel = \"m\"\nformat = \"chat\"\n[profiles.a.params]\ntop_p = 0.0",
            "top_p",
        ),
        (
            "base_url = \"http://x/v1\"\nmodel = \"m\"\nformat = \"chat\"\n[profiles.a.params]\nmax_tokens = 0",
            "max_tokens",
        ),
        (
            "base_url = \"http://x/v1\"\nmodel = \"m\"\nformat = \"chat\"\n[profiles.a.params]\nstop = [\"ok\", \"\"]",
            "stop",
        ),
    ];
    for (body, field) in cases {
        let path = temp_path("invalid-field");
        write(&path, &format!("[profiles.a]\n{body}\n"));
        let err = LlmConfig::load(&path).expect_err("must fail");
        assert!(
            matches!(&err, LlmConfigError::Validation { field: f, .. } if f.ends_with(field)),
            "case {field:?}: got {err:?}"
        );
        std::fs::remove_file(&path).ok();
    }
}

#[test]
fn atomic_save_leaves_no_partial_file() {
    let path = temp_path("atomic");
    write(&path, SAMPLE);
    let config = LlmConfig::load(&path).expect("load");

    config.save_atomic(&path).expect("save");

    // No temp sibling survives a successful save.
    let leftovers = tmp_leftovers(&path);
    assert!(
        leftovers.is_empty(),
        "temp file must not survive: {leftovers:?}"
    );
    // The saved file is canonical TOML that re-parses to the same value.
    let reloaded = LlmConfig::load(&path).expect("reparse saved file");
    assert_eq!(reloaded, config);
    let contents = std::fs::read_to_string(&path).expect("read");
    assert!(contents.contains("[profiles.lmstudio]"), "TOML table shape");

    // A failing save (invalid config) leaves the original file untouched
    // and writes no temp file.
    let mut broken = config.clone();
    broken.profiles.insert(
        "bad".to_string(),
        serious_tavern::llm::Profile {
            base_url: String::new(),
            model: "m".to_string(),
            format: WireFormat::Chat,
            api_key_env: None,
            source: None,
            fallback: vec![],
            params: None,
        },
    );
    // Review nit 5: this arm fails at validate() BEFORE any write, so
    // it pins the pre-write guarantee; mid-write failure cleanup is
    // write_fsync's job (removes the tmp file on I/O error).
    assert!(broken.save_atomic(&path).is_err(), "invalid save must fail");
    assert_eq!(
        std::fs::read_to_string(&path).expect("read"),
        contents,
        "original must be untouched"
    );
    let leftovers = tmp_leftovers(&path);
    assert!(
        leftovers.is_empty(),
        "failed save must not leave a temp file: {leftovers:?}"
    );
    std::fs::remove_file(&path).ok();
}

#[test]
fn discovery_precedence_cli_over_env_over_default() {
    let cli = CliOverrides {
        models_config: Some(PathBuf::from("/cli/models.toml")),
        ..Default::default()
    };
    assert_eq!(
        LlmConfig::locate(&cli, &no_env),
        PathBuf::from("/cli/models.toml")
    );

    let cli = CliOverrides::default();
    assert_eq!(
        LlmConfig::locate(&cli, &env_from(&[("ST_MODELS_CONFIG", "/env/models.toml")])),
        PathBuf::from("/env/models.toml")
    );

    // Blank env value falls through to the exe-dir default.
    let default = LlmConfig::locate(&cli, &env_from(&[("ST_MODELS_CONFIG", "  ")]));
    assert_eq!(default.file_name().unwrap(), "models.toml");
    assert!(default.is_absolute(), "exe-dir default must be absolute");
}
