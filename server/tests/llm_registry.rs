//! Task 0004 T3 — profile registry + role→profile resolution:
//! fallback chains, cycle detection, unknown roles, missing wiring.

use serious_tavern::llm::{LlmConfig, Profile, Registry, ResolveError, Role, WireFormat};

/// Fixture profile whose `model` field doubles as its name, so chains
/// can be asserted by exact order.
fn prof(name: &str, fallback: &[&str]) -> Profile {
    Profile {
        base_url: "http://x/v1".to_string(),
        model: name.to_string(),
        format: WireFormat::Chat,
        api_key_env: None,
        source: None,
        fallback: fallback.iter().map(|s| (*s).to_string()).collect(),
        params: None,
    }
}

fn fixture() -> LlmConfig {
    let mut config = LlmConfig::default();
    config.profiles.insert(
        "primary".to_string(),
        prof("primary", &["backup1", "backup2"]),
    );
    config
        .profiles
        .insert("backup1".to_string(), prof("backup1", &[]));
    config
        .profiles
        .insert("backup2".to_string(), prof("backup2", &[]));
    config
        .profiles
        .insert("cyclic".to_string(), prof("cyclic", &["cyclic"]));
    config
        .profiles
        .insert("loop_a".to_string(), prof("loop_a", &["loop_b"]));
    config
        .profiles
        .insert("loop_b".to_string(), prof("loop_b", &["loop_a"]));
    config.roles.insert(Role::Narration, "primary".to_string());
    config.roles.insert(Role::Embedding, "backup1".to_string());
    config.validate().expect("fixture validates");
    config
}

#[test]
fn chain_is_wired_profile_then_fallbacks_in_order() {
    let registry = Registry::new(fixture()).expect("registry");
    let chain = registry.chain(Role::Narration).expect("chain");
    let names: Vec<&str> = chain.iter().map(|p| p.model.as_str()).collect();
    assert_eq!(names, vec!["primary", "backup1", "backup2"]);
}

#[test]
fn chain_without_fallbacks_is_just_the_wired_profile() {
    let registry = Registry::new(fixture()).expect("registry");
    let chain = registry.chain(Role::Embedding).expect("chain");
    let names: Vec<&str> = chain.iter().map(|p| p.model.as_str()).collect();
    assert_eq!(names, vec!["backup1"]);
}

#[test]
fn self_fallback_is_a_cycle() {
    let registry = Registry::new(fixture()).expect("registry");
    let mut config = registry.config().clone();
    config.roles.insert(Role::Simulation, "cyclic".to_string());
    let registry = Registry::new(config).expect("registry");
    let err = registry.chain(Role::Simulation).expect_err("must fail");
    match err {
        ResolveError::FallbackCycle { chain } => {
            assert_eq!(chain, vec!["cyclic".to_string(), "cyclic".to_string()]);
        }
        other => panic!("expected cycle, got {other:?}"),
    }
}

#[test]
fn two_node_fallback_cycle_is_detected() {
    let mut config = fixture();
    config.roles.insert(Role::Simulation, "loop_a".to_string());
    let registry = Registry::new(config).expect("registry");
    let err = registry.chain(Role::Simulation).expect_err("must fail");
    match err {
        ResolveError::FallbackCycle { chain } => {
            assert_eq!(chain.len(), 3, "path ends with the repeated name");
            assert_eq!(chain[0], "loop_a");
            assert_eq!(chain[1], "loop_b");
            assert_eq!(chain[2], chain[0]);
        }
        other => panic!("expected cycle, got {other:?}"),
    }
}

#[test]
fn shared_fallback_is_deduped_not_a_cycle() {
    // Diamond graph: top → [left, right], both → shared. Acyclic;
    // `shared` is emitted once at first occurrence (dedup), not a cycle.
    let mut config = LlmConfig::default();
    config
        .profiles
        .insert("top".to_string(), prof("top", &["left", "right"]));
    config
        .profiles
        .insert("left".to_string(), prof("left", &["shared"]));
    config
        .profiles
        .insert("right".to_string(), prof("right", &["shared"]));
    config
        .profiles
        .insert("shared".to_string(), prof("shared", &[]));
    config.roles.insert(Role::Narration, "top".to_string());
    config.validate().expect("diamond validates");
    let registry = Registry::new(config).expect("registry");
    let chain = registry.chain(Role::Narration).expect("chain");
    let names: Vec<&str> = chain.iter().map(|p| p.model.as_str()).collect();
    assert_eq!(names, vec!["top", "left", "shared", "right"]);
}

#[test]
fn registry_rejects_dangling_references_at_construction() {
    let mut config = LlmConfig::default();
    config.roles.insert(Role::Narration, "ghost".to_string());
    let err = Registry::new(config).expect_err("must fail");
    assert!(err.to_string().contains("ghost"));
}

#[test]
fn profile_lookup_returns_profiles_and_errors_on_unknown() {
    let registry = Registry::new(fixture()).expect("registry");
    assert_eq!(registry.profile("backup1").expect("known").model, "backup1");
    let err = registry.profile("ghost").expect_err("must fail");
    assert_eq!(
        err,
        ResolveError::UnknownProfile {
            field: "profiles".to_string(),
            name: "ghost".to_string(),
        }
    );
}

#[test]
fn duplicate_role_key_in_toml_is_a_parse_error() {
    let path = std::env::temp_dir().join(format!("st-llm-reg-dup-{}.toml", std::process::id()));
    std::fs::write(&path, "[roles]\nnarration = \"a\"\nnarration = \"b\"\n").expect("write");
    let err = LlmConfig::load(&path);
    std::fs::remove_file(&path).ok();
    assert!(
        matches!(err, Err(serious_tavern::llm::LlmConfigError::Parse { .. })),
        "got {err:?}"
    );
}
