//! Manual smoke for the LLM layer (task 0004 T5; game_system.md §6.7).
//!
//! Exercises the SAME call entry twice: first through `FakeTransport`
//! (deterministic, zero network), then — with `--real` — through
//! `HttpTransport` against the live endpoint wired for the role.
//! `--save-back` additionally demonstrates atomic config save-back
//! (edit -> canonical rewrite -> reparse -> revert).
//!
//! Usage (from repo root):
//!   cargo run --manifest-path server/Cargo.toml --example llm_smoke -- [PATH] [--real] [--save-back]
//!
//! PATH defaults to layered discovery: CLI/env/exe-dir (see
//! `LlmConfig::locate`).

use std::sync::Arc;

use serde_json::json;

use serious_tavern::cli::CliOverrides;
use serious_tavern::llm::{
    ChatMsg, FakeTransport, HttpTransport, LlmClient, LlmConfig, LlmError, Registry, Role,
};

const DEMO_PROMPT: &str = "The tavern door creaks open...";

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let real = args.iter().any(|a| a == "--real");
    let save_back = args.iter().any(|a| a == "--save-back");
    let path_arg = args.iter().find(|a| !a.starts_with("--"));

    let config_path = match path_arg {
        Some(p) => std::path::PathBuf::from(p),
        None => LlmConfig::locate(&CliOverrides::default(), &|name| std::env::var(name)),
    };
    println!("models config: {}", config_path.display());
    let config = match LlmConfig::load(&config_path) {
        Ok(config) => config,
        Err(err) => {
            eprintln!("cannot load config: {err}");
            eprintln!("expected shape:");
            eprintln!(
                "[profiles.main]\nbase_url = \"https://api.example.com/v1\"\nmodel = \"some-model\"\nformat = \"chat\"\n\n[roles]\nnarration = \"main\""
            );
            std::process::exit(1);
        }
    };

    // First wired role in deterministic (BTreeMap) order.
    let Some(role) = config.roles.keys().next().copied() else {
        println!("no [roles] wired — nothing to smoke; exiting");
        std::process::exit(0);
    };
    let profile_name = config.roles[&role].clone();
    println!("smoke role: {role:?} -> profile {profile_name:?}");

    let registry =
        Arc::new(Registry::new(config.clone()).expect("wired config must build a registry"));

    // --- phase 1: fake transport (always; deterministic, no network) --
    let fake = Arc::new(FakeTransport::new(vec![
        json!({"choices": [{"message": {"content": "[fake] the door creaks open"}}]}),
        json!({"choices": [{"text": "[fake] you step into the tavern"}]}),
        json!({"data": [{"embedding": [0.1, 0.2, 0.3]}]}),
    ]));
    let fake_client = LlmClient::new(registry.clone(), fake.clone());
    println!("\n[phase 1] fake transport");
    let mut ok = true;
    ok &= report(
        "chat",
        fake_client.chat(role, &[ChatMsg::user(DEMO_PROMPT)]).await,
    );
    ok &= report("complete", fake_client.complete(role, DEMO_PROMPT).await);
    ok &= report("embed", fake_client.embed(role, DEMO_PROMPT).await);
    for (i, req) in fake.requests().iter().enumerate() {
        let body: String = req.body.chars().take(80).collect();
        println!("  request {i}: {} {body}", req.url);
    }

    real_phase(&registry, role, real).await;
    save_back_phase(&config, &config_path, save_back);

    if !ok {
        std::process::exit(1);
    }
}

/// Phase 2: the same entries over real HTTP (opt-in). Embedding is
/// skipped here — a chat profile need not serve `/embeddings`; the
/// fake phase already demonstrates that call shape.
async fn real_phase(registry: &Arc<Registry>, role: Role, enabled: bool) {
    if !enabled {
        println!("\n[phase 2] skipped (pass --real to hit the live endpoint)");
        return;
    }
    println!("\n[phase 2] real HTTP transport");
    let client = LlmClient::new(registry.clone(), Arc::new(HttpTransport::new()));
    let ok_chat = report(
        "chat",
        client.chat(role, &[ChatMsg::user(DEMO_PROMPT)]).await,
    );
    let ok_complete = report("complete", client.complete(role, DEMO_PROMPT).await);
    if !(ok_chat && ok_complete) {
        std::process::exit(1);
    }
}

/// Save-back demo: edit one profile, atomically rewrite the file,
/// reparse, then revert — the file ends semantically unchanged.
fn save_back_phase(config: &LlmConfig, path: &std::path::Path, enabled: bool) {
    if !enabled {
        println!("\n[save-back] skipped (pass --save-back to demo atomic rewrite)");
        return;
    }
    println!("\n[save-back] edit -> atomic rewrite -> reparse -> revert");
    let Some((name, mut profile)) = config
        .profiles
        .iter()
        .next()
        .map(|(k, v)| (k.clone(), v.clone()))
    else {
        println!("  no profiles configured — nothing to save back");
        return;
    };
    let original = profile.model.clone();
    profile.model = format!("{original}-smoke");
    let mut edited = config.clone();
    edited.profiles.insert(name.clone(), profile);
    edited.save_atomic(path).expect("atomic save");
    let reloaded = LlmConfig::load(path).expect("reparse after save");
    assert_eq!(reloaded.profiles[&name].model, format!("{original}-smoke"));
    println!("  wrote + reparsed: profile {name:?} model -> {original}-smoke");

    let mut restored = reloaded;
    restored
        .profiles
        .get_mut(&name)
        .expect("profile survived")
        .model = original.clone();
    restored.save_atomic(path).expect("atomic revert");
    let final_check = LlmConfig::load(path).expect("final reparse");
    assert_eq!(final_check.profiles[&name].model, original);
    println!(
        "  reverted: profile {name:?} model -> {original:?} (canonical rewrite drops comments)"
    );
}

fn report<T: std::fmt::Debug>(name: &str, result: Result<T, LlmError>) -> bool {
    match result {
        Ok(value) => {
            println!("  {name}: ok {value:?}");
            true
        }
        Err(err) => {
            println!("  {name}: FAILED {err}");
            false
        }
    }
}
