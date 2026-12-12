//! The LLM client wrapper (task 0004 T4) — the injectable "LLM
//! wrapper" handed to pipeline/stage code as an argument (never
//! constructed inside), per user guidance 2026-12-12. Wraps the
//! registry + transport seam: resolves a role to its candidate chain,
//! tries candidates in order (first success wins), and maps
//! endpoint failures to named errors.

use std::io;
use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::llm::config::{GenParams, Profile, Role};
use crate::llm::registry::{Registry, ResolveError};
use crate::llm::transport::{HttpRequest, Transport};

/// Env lookup injection seam (mirrors `LlmConfig::locate` /
/// `Settings::resolve`): tests supply variables without touching the
/// process environment.
pub type EnvFn = Arc<dyn Fn(&str) -> Result<String, std::env::VarError> + Send + Sync>;

/// One chat message, OpenAI-compatible shape (`role` + `content`).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ChatMsg {
    pub role: String,
    pub content: String,
}

impl ChatMsg {
    pub fn system(content: &str) -> Self {
        Self {
            role: "system".to_string(),
            content: content.to_string(),
        }
    }
    pub fn user(content: &str) -> Self {
        Self {
            role: "user".to_string(),
            content: content.to_string(),
        }
    }
    pub fn assistant(content: &str) -> Self {
        Self {
            role: "assistant".to_string(),
            content: content.to_string(),
        }
    }
}

/// Named errors for the client layer (hand-rolled, repo convention).
#[derive(Debug)]
pub enum LlmError {
    /// Endpoint answered non-2xx.
    Http { status: u16, body: String },
    /// Transport-level failure (connection, timeout, fake exhausted).
    Transport(io::Error),
    /// 2xx response body did not match the expected wire shape.
    Decode(serde_json::Error),
    /// Role has no wiring in `[roles]`.
    UnknownRole(Role),
    /// Resolution failed beyond a missing role (cycle, dangling ref).
    Resolve(ResolveError),
    /// Every candidate in the role's chain failed; `last` is the
    /// final candidate's error.
    AllCandidatesFailed { role: Role, last: Box<LlmError> },
}

impl From<ResolveError> for LlmError {
    fn from(err: ResolveError) -> Self {
        match err {
            ResolveError::UnknownRole(role) => Self::UnknownRole(role),
            other => Self::Resolve(other),
        }
    }
}

impl std::fmt::Display for LlmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Http { status, .. } => write!(f, "endpoint returned HTTP {status}"),
            Self::Transport(err) => write!(f, "transport error: {err}"),
            Self::Decode(err) => write!(f, "response decode error: {err}"),
            Self::UnknownRole(role) => write!(f, "no profile wired for role {}", role.key()),
            Self::Resolve(err) => write!(f, "resolution error: {err}"),
            Self::AllCandidatesFailed { role, last } => {
                write!(f, "all candidates failed for role {}: {last}", role.key())
            }
        }
    }
}

impl std::error::Error for LlmError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Transport(err) => Some(err),
            Self::Decode(err) => Some(err),
            Self::Resolve(err) => Some(err),
            Self::AllCandidatesFailed { last, .. } => Some(last.as_ref()),
            Self::Http { .. } | Self::UnknownRole(_) => None,
        }
    }
}

/// Resolve a profile's API key through an injected env lookup (D5):
/// `api_key_env` unset, env var missing, or empty/whitespace ⇒ `None`
/// ⇒ NO auth header — never an error (policy: keys never required,
/// local servers need none). Unit-tested with injected closures.
pub fn resolve_key(
    profile: &Profile,
    env: &dyn Fn(&str) -> Result<String, std::env::VarError>,
) -> Option<String> {
    let name = profile.api_key_env.as_deref()?;
    let value = env(name).ok()?;
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// The injectable "LLM wrapper": registry + transport + env lookup.
/// Handed to pipeline/stage code as an argument; the same entry point
/// serves fake and real transports (acceptance 5).
pub struct LlmClient {
    registry: Arc<Registry>,
    transport: Arc<dyn Transport>,
    env: EnvFn,
}

impl LlmClient {
    /// Production constructor: env lookup = the process environment.
    pub fn new(registry: Arc<Registry>, transport: Arc<dyn Transport>) -> Self {
        Self {
            registry,
            transport,
            env: Arc::new(|name: &str| std::env::var(name)),
        }
    }

    /// Test seam (D5): inject the env lookup so auth-header behavior
    /// is pinned without touching process env.
    pub fn with_env(env: EnvFn, registry: Arc<Registry>, transport: Arc<dyn Transport>) -> Self {
        Self {
            registry,
            transport,
            env,
        }
    }

    /// Chat completions (D4): POST {base}/chat/completions,
    /// body {model, messages, stream:false, ...params}; response
    /// choices[0].message.content.
    pub async fn chat(&self, role: Role, messages: &[ChatMsg]) -> Result<String, LlmError> {
        self.run(
            role,
            "chat/completions",
            true,
            move |profile| {
                json!({
                    "model": profile.model,
                    "messages": messages,
                    "stream": false,
                })
            },
            parse_chat,
        )
        .await
    }

    /// Text completions (D4): POST {base}/completions,
    /// body {model, prompt, stream:false, ...params}; response
    /// choices[0].text.
    pub async fn complete(&self, role: Role, prompt: &str) -> Result<String, LlmError> {
        let prompt = prompt.to_string();
        self.run(
            role,
            "completions",
            true,
            move |profile| {
                json!({
                    "model": profile.model,
                    "prompt": prompt,
                    "stream": false,
                })
            },
            parse_completion,
        )
        .await
    }

    /// Embeddings (D4): POST {base}/embeddings, body {model, input};
    /// response data[0].embedding. No generation params — the
    /// endpoint takes none.
    pub async fn embed(&self, role: Role, input: &str) -> Result<Vec<f32>, LlmError> {
        let input = input.to_string();
        self.run(
            role,
            "embeddings",
            false,
            move |profile| json!({ "model": profile.model, "input": input }),
            parse_embedding,
        )
        .await
    }
}

impl LlmClient {
    /// Build one outbound request: URL = base + path (no double
    /// slash), auth header only when a key resolves (D5), JSON body.
    fn request(&self, profile: &Profile, path: &str, body: Value) -> HttpRequest {
        let mut headers = Vec::new();
        if let Some(key) = resolve_key(profile, self.env.as_ref()) {
            headers.push(("Authorization".to_string(), format!("Bearer {key}")));
        }
        headers.push(("Content-Type".to_string(), "application/json".to_string()));
        HttpRequest {
            url: format!(
                "{}/{}",
                profile.base_url.trim_end_matches('/'),
                path.trim_start_matches('/')
            ),
            headers,
            body: body.to_string(),
        }
    }

    /// Resolve → walk candidates → first success wins (D3). HTTP-level
    /// failures (transport error, non-2xx) advance to the next
    /// candidate; a 2xx body that fails to parse is terminal (`Decode`)
    /// — a protocol problem, not an availability one, so fallback
    /// would not help and the root cause must stay visible.
    async fn run<T>(
        &self,
        role: Role,
        path: &str,
        with_params: bool,
        make_body: impl Fn(&Profile) -> Value,
        parse: fn(&str) -> Result<T, LlmError>,
    ) -> Result<T, LlmError> {
        let chain = self.registry.chain(role).map_err(LlmError::from)?;
        let mut last: Option<LlmError> = None;
        for profile in chain {
            let mut body = make_body(profile);
            // Generation params apply to text generation endpoints
            // only — embeddings takes none (D4).
            if with_params {
                merge_params(&mut body, profile.params.as_ref());
            }
            let req = self.request(profile, path, body);
            match self.transport.post(req).await {
                Ok(resp) if (200..300).contains(&resp.status) => return parse(&resp.body),
                Ok(resp) => {
                    last = Some(LlmError::Http {
                        status: resp.status,
                        body: resp.body,
                    })
                }
                Err(err) => last = Some(err),
            }
        }
        // Unreachable in practice: `chain` is non-empty whenever the
        // role is wired (T2 validation guarantees the profile exists).
        Err(LlmError::AllCandidatesFailed {
            role,
            last: Box::new(last.unwrap_or_else(|| LlmError::Http {
                status: 0,
                body: "empty candidate chain".to_string(),
            })),
        })
    }
}

/// Merge set generation params into the request body (D4 `...params`).
fn merge_params(body: &mut Value, params: Option<&GenParams>) {
    let Some(params) = params else { return };
    if let Some(v) = params.temperature {
        body["temperature"] = json!(v);
    }
    if let Some(v) = params.max_tokens {
        body["max_tokens"] = json!(v);
    }
    if let Some(v) = params.top_p {
        body["top_p"] = json!(v);
    }
    if let Some(v) = &params.stop {
        body["stop"] = json!(v);
    }
}

// --- response wire shapes (D4) -------------------------------------
// serde ignores unknown fields, so extra endpoint fields are fine;
// missing required fields surface as `Decode` errors.

#[derive(Deserialize)]
struct ChatResponse {
    choices: Vec<ChatChoice>,
}

#[derive(Deserialize)]
struct ChatChoice {
    message: ChatMessage,
}

#[derive(Deserialize)]
struct ChatMessage {
    content: String,
}

#[derive(Deserialize)]
struct CompletionResponse {
    choices: Vec<CompletionChoice>,
}

#[derive(Deserialize)]
struct CompletionChoice {
    text: String,
}

#[derive(Deserialize)]
struct EmbeddingResponse {
    data: Vec<EmbeddingItem>,
}

#[derive(Deserialize)]
struct EmbeddingItem {
    embedding: Vec<f32>,
}

fn parse_chat(body: &str) -> Result<String, LlmError> {
    let resp: ChatResponse = serde_json::from_str(body).map_err(LlmError::Decode)?;
    resp.choices
        .first()
        .map(|choice| choice.message.content.clone())
        .ok_or_else(|| LlmError::Decode(empty_payload("choices")))
}

fn parse_completion(body: &str) -> Result<String, LlmError> {
    let resp: CompletionResponse = serde_json::from_str(body).map_err(LlmError::Decode)?;
    resp.choices
        .first()
        .map(|choice| choice.text.clone())
        .ok_or_else(|| LlmError::Decode(empty_payload("choices")))
}

fn parse_embedding(body: &str) -> Result<Vec<f32>, LlmError> {
    let resp: EmbeddingResponse = serde_json::from_str(body).map_err(LlmError::Decode)?;
    resp.data
        .first()
        .map(|item| item.embedding.clone())
        .ok_or_else(|| LlmError::Decode(empty_payload("data")))
}

fn empty_payload(what: &str) -> serde_json::Error {
    use serde::de::Error as _;
    serde_json::Error::custom(format!("response contained no {what}"))
}
