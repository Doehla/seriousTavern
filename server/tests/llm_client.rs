//! Task 0004 T4 — LlmClient wrapper + transport seam: request shapes
//! (URL, headers, JSON bodies per format), key resolution, fallback
//! walking, and error mapping. All through FakeTransport — zero network.

use std::sync::Arc;

use serde_json::{Value, json};

use serious_tavern::llm::{
    ChatMsg, EnvFn, FakeTransport, GenParams, LlmClient, LlmConfig, LlmError, Profile, Registry,
    ResolveError, Role, WireFormat, resolve_key,
};

fn env_from(vars: &[(&'static str, &'static str)]) -> EnvFn {
    let vars: Vec<(String, String)> = vars
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
    Arc::new(move |name: &str| {
        vars.iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
            .ok_or(std::env::VarError::NotPresent)
    })
}

fn prof(base: &str, model: &str, fallback: &[&str], key_env: Option<&str>) -> Profile {
    Profile {
        base_url: base.to_string(),
        model: model.to_string(),
        format: WireFormat::Chat,
        api_key_env: key_env.map(str::to_string),
        source: None,
        fallback: fallback.iter().map(|s| (*s).to_string()).collect(),
        params: Some(GenParams {
            temperature: Some(0.5),
            max_tokens: Some(100),
            top_p: None,
            stop: None,
        }),
    }
}

fn registry(profiles: Vec<(&str, Profile)>, roles: Vec<(Role, &str)>) -> Arc<Registry> {
    let mut config = LlmConfig::default();
    for (name, profile) in profiles {
        config.profiles.insert(name.to_string(), profile);
    }
    for (role, name) in roles {
        config.roles.insert(role, name.to_string());
    }
    Arc::new(Registry::new(config).expect("registry"))
}

#[tokio::test]
async fn chat_pins_url_headers_and_body() {
    let transport = Arc::new(FakeTransport::new(vec![json!({
        "choices": [{"message": {"content": "hello"}}]
    })]));
    let client = LlmClient::with_env(
        env_from(&[("TEST_KEY", "secret")]),
        registry(
            vec![("p", prof("http://x/v1", "m", &[], Some("TEST_KEY")))],
            vec![(Role::Narration, "p")],
        ),
        transport.clone(),
    );
    let out = client
        .chat(Role::Narration, &[ChatMsg::user("hi")])
        .await
        .expect("chat");
    assert_eq!(out, "hello");
    let reqs = transport.requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].url, "http://x/v1/chat/completions");
    assert_eq!(
        reqs[0].headers,
        vec![
            ("Authorization".to_string(), "Bearer secret".to_string()),
            ("Content-Type".to_string(), "application/json".to_string()),
        ]
    );
    let body: Value = serde_json::from_str(&reqs[0].body).expect("json body");
    assert_eq!(
        body,
        json!({
            "model": "m",
            "messages": [{"role": "user", "content": "hi"}],
            "stream": false,
            "temperature": 0.5,
            "max_tokens": 100,
        })
    );
}
#[tokio::test]
async fn complete_pins_completions_shape() {
    let transport = Arc::new(FakeTransport::new(vec![json!({
        "choices": [{"text": "yo"}]
    })]));
    let client = LlmClient::with_env(
        env_from(&[]),
        registry(
            vec![("p", prof("http://x/v1/", "m", &[], None))],
            vec![(Role::Narration, "p")],
        ),
        transport.clone(),
    );
    let out = client
        .complete(Role::Narration, "push")
        .await
        .expect("complete");
    assert_eq!(out, "yo");
    let reqs = transport.requests();
    assert_eq!(reqs.len(), 1);
    // Trailing slash on base_url must not double up.
    assert_eq!(reqs[0].url, "http://x/v1/completions");
    assert_eq!(
        reqs[0].headers,
        vec![("Content-Type".to_string(), "application/json".to_string())]
    );
    let body: Value = serde_json::from_str(&reqs[0].body).expect("json body");
    assert_eq!(
        body,
        json!({
            "model": "m",
            "prompt": "push",
            "stream": false,
            "temperature": 0.5,
            "max_tokens": 100,
        })
    );
}

#[tokio::test]
async fn embed_pins_embeddings_shape() {
    let transport = Arc::new(FakeTransport::new(vec![json!({
        "data": [{"embedding": [0.5, 1.5]}]
    })]));
    let client = LlmClient::with_env(
        env_from(&[]),
        registry(
            vec![("e", prof("http://x/v1", "emb", &[], None))],
            vec![(Role::Embedding, "e")],
        ),
        transport.clone(),
    );
    let out = client.embed(Role::Embedding, "text").await.expect("embed");
    assert_eq!(out, vec![0.5f32, 1.5]);
    let reqs = transport.requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].url, "http://x/v1/embeddings");
    let body: Value = serde_json::from_str(&reqs[0].body).expect("json body");
    // No generation params on the embeddings endpoint.
    assert_eq!(body, json!({"model": "emb", "input": "text"}));
}

#[tokio::test]
async fn empty_or_missing_key_env_means_no_auth_header() {
    // Empty value in env => no header; missing var => no header.
    for env in [env_from(&[("TEST_KEY", "  ")]), env_from(&[])] {
        let transport = Arc::new(FakeTransport::new(vec![json!({
            "choices": [{"message": {"content": "ok"}}]
        })]));
        let client = LlmClient::with_env(
            env,
            registry(
                vec![("p", prof("http://x/v1", "m", &[], Some("TEST_KEY")))],
                vec![(Role::Narration, "p")],
            ),
            transport.clone(),
        );
        client
            .chat(Role::Narration, &[ChatMsg::user("hi")])
            .await
            .expect("chat");
        assert_eq!(
            transport.requests()[0].headers,
            vec![("Content-Type".to_string(), "application/json".to_string())],
            "no Authorization header when key unset/empty"
        );
    }
}

#[test]
fn resolve_key_unit() {
    let mut profile = prof("http://x/v1", "m", &[], None);
    let env = env_from(&[("TEST_KEY", " secret "), ("BLANK", "   ")]);
    // No api_key_env reference => None.
    assert!(resolve_key(&profile, env.as_ref()).is_none());
    profile.api_key_env = Some("TEST_KEY".to_string());
    // Value is trimmed.
    assert_eq!(
        resolve_key(&profile, env.as_ref()).as_deref(),
        Some("secret")
    );
    // Missing var => None, never an error.
    profile.api_key_env = Some("OTHER".to_string());
    assert!(resolve_key(&profile, env.as_ref()).is_none());
    // Whitespace-only => None.
    profile.api_key_env = Some("BLANK".to_string());
    assert!(resolve_key(&profile, env.as_ref()).is_none());
}

#[tokio::test]
async fn fallback_tries_next_candidate_on_http_error() {
    let transport = Arc::new(FakeTransport::with_statuses(vec![
        (500, json!({"error": "down"})),
        (
            200,
            json!({"choices": [{"message": {"content": "backup says hi"}}]}),
        ),
    ]));
    let client = LlmClient::with_env(
        env_from(&[]),
        registry(
            vec![
                ("primary", prof("http://a/v1", "ma", &["backup"], None)),
                ("backup", prof("http://b/v1", "mb", &[], None)),
            ],
            vec![(Role::Narration, "primary")],
        ),
        transport.clone(),
    );
    let out = client
        .chat(Role::Narration, &[ChatMsg::user("hi")])
        .await
        .expect("fallback chat");
    assert_eq!(out, "backup says hi");
    let reqs = transport.requests();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0].url, "http://a/v1/chat/completions");
    assert_eq!(reqs[1].url, "http://b/v1/chat/completions");
}

#[tokio::test]
async fn all_candidates_failed_is_a_named_error() {
    let transport = Arc::new(FakeTransport::with_statuses(vec![
        (500, json!({})),
        (503, json!({})),
    ]));
    let client = LlmClient::with_env(
        env_from(&[]),
        registry(
            vec![
                ("primary", prof("http://a/v1", "ma", &["backup"], None)),
                ("backup", prof("http://b/v1", "mb", &[], None)),
            ],
            vec![(Role::Narration, "primary")],
        ),
        transport.clone(),
    );
    let err = client
        .chat(Role::Narration, &[ChatMsg::user("hi")])
        .await
        .expect_err("must fail");
    match err {
        LlmError::AllCandidatesFailed { role, last } => {
            assert_eq!(role, Role::Narration);
            match *last {
                LlmError::Http { status, .. } => assert_eq!(status, 503),
                other => panic!("expected Http, got {other:?}"),
            }
        }
        other => panic!("expected AllCandidatesFailed, got {other:?}"),
    }
    assert_eq!(transport.requests().len(), 2, "both candidates tried");
}

#[tokio::test]
async fn unknown_role_is_a_named_error() {
    let transport = Arc::new(FakeTransport::new(vec![]));
    let client = LlmClient::with_env(
        env_from(&[]),
        registry(vec![("p", prof("http://x/v1", "m", &[], None))], vec![]),
        transport.clone(),
    );
    let err = client
        .chat(Role::Simulation, &[ChatMsg::user("hi")])
        .await
        .expect_err("must fail");
    assert!(
        matches!(err, LlmError::UnknownRole(Role::Simulation)),
        "got {err:?}"
    );
    assert!(
        transport.requests().is_empty(),
        "no request for unknown role"
    );
}

#[tokio::test]
async fn malformed_2xx_is_a_terminal_decode_error() {
    let transport = Arc::new(FakeTransport::new(vec![json!({"nope": 1})]));
    let client = LlmClient::with_env(
        env_from(&[]),
        registry(
            vec![("p", prof("http://x/v1", "m", &[], None))],
            vec![(Role::Narration, "p")],
        ),
        transport.clone(),
    );
    let err = client
        .chat(Role::Narration, &[ChatMsg::user("hi")])
        .await
        .expect_err("must fail");
    assert!(matches!(err, LlmError::Decode(_)), "got {err:?}");
    assert_eq!(transport.requests().len(), 1);
}

#[tokio::test]
async fn fallback_cycle_surfaces_as_a_named_error() {
    let transport = Arc::new(FakeTransport::new(vec![]));
    let client = LlmClient::with_env(
        env_from(&[]),
        registry(
            vec![("c", prof("http://x/v1", "m", &["c"], None))],
            vec![(Role::Narration, "c")],
        ),
        transport.clone(),
    );
    let err = client
        .chat(Role::Narration, &[ChatMsg::user("hi")])
        .await
        .expect_err("must fail");
    match err {
        LlmError::Resolve(ResolveError::FallbackCycle { chain }) => {
            assert_eq!(chain, vec!["c".to_string(), "c".to_string()]);
        }
        other => panic!("expected FallbackCycle, got {other:?}"),
    }
}

#[tokio::test]
async fn exhausted_fake_is_a_transport_level_failure() {
    let transport = Arc::new(FakeTransport::new(vec![]));
    let client = LlmClient::with_env(
        env_from(&[]),
        registry(
            vec![("p", prof("http://x/v1", "m", &[], None))],
            vec![(Role::Narration, "p")],
        ),
        transport,
    );
    let err = client
        .complete(Role::Narration, "hi")
        .await
        .expect_err("must fail");
    match err {
        LlmError::AllCandidatesFailed { last, .. } => {
            assert!(matches!(*last, LlmError::Transport(_)), "got {last:?}");
        }
        other => panic!("expected AllCandidatesFailed, got {other:?}"),
    }
}

#[tokio::test]
async fn embed_falls_back_on_http_error() {
    let transport = Arc::new(FakeTransport::with_statuses(vec![
        (500, json!({"error": "down"})),
        (200, json!({"data": [{"embedding": [1.0, 2.0]}]})),
    ]));
    let client = LlmClient::with_env(
        env_from(&[]),
        registry(
            vec![
                ("primary", prof("http://a/v1", "emb-a", &["backup"], None)),
                ("backup", prof("http://b/v1", "emb-b", &[], None)),
            ],
            vec![(Role::Embedding, "primary")],
        ),
        transport.clone(),
    );
    let out = client.embed(Role::Embedding, "text").await.expect("embed");
    assert_eq!(out, vec![1.0f32, 2.0]);
    let reqs = transport.requests();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0].url, "http://a/v1/embeddings");
    assert_eq!(reqs[1].url, "http://b/v1/embeddings");
}

#[tokio::test]
async fn complete_merges_top_p_and_stop_params() {
    let mut profile = prof("http://x/v1", "m", &[], None);
    profile.params = Some(GenParams {
        temperature: None,
        max_tokens: None,
        top_p: Some(0.9),
        stop: Some(vec!["END".to_string()]),
    });
    let transport = Arc::new(FakeTransport::new(vec![json!({
        "choices": [{"text": "ok"}]
    })]));
    let client = LlmClient::with_env(
        env_from(&[]),
        registry(vec![("p", profile)], vec![(Role::Narration, "p")]),
        transport.clone(),
    );
    client
        .complete(Role::Narration, "hi")
        .await
        .expect("complete");
    let body: Value = serde_json::from_str(&transport.requests()[0].body).expect("json body");
    assert_eq!(body["top_p"], json!(0.9));
    assert_eq!(body["stop"], json!(["END"]));
    assert!(body.get("temperature").is_none(), "unset params omitted");
    assert!(body.get("max_tokens").is_none(), "unset params omitted");
}
