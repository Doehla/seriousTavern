//! Transport seam for the LLM client layer (task 0004 T4).
//!
//! [`Transport`] is the injectable seam *below* the [`LlmClient`]
//! wrapper (design docs/tasks/0004-t4-design.md D1–D2): a
//! deterministic [`FakeTransport`] for tests/smoke, and a real
//! [`HttpTransport`] for live endpoints. Pipeline/stage code receives
//! the wrapper as an argument; the transport is how it reaches the
//! network — or not.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;

use serde_json::Value;

use super::client::LlmError;

/// Boxed future helper — async trait methods without async-trait (D1).
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// One outbound HTTP request, transport-agnostic (tests pin these).
/// Note: `Debug` includes headers, which may carry the `Authorization`
/// bearer token — redact before logging.
#[derive(Debug, Clone, PartialEq)]
pub struct HttpRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
    /// JSON body.
    pub body: String,
}

/// One inbound HTTP response.
#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub body: String,
}

/// The injectable transport seam (D2): fake for tests/smoke, real for
/// live. Async without async-trait: the method returns a boxed future.
pub trait Transport: Send + Sync {
    fn post(&self, req: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, LlmError>>;
}

/// Deterministic transport for tests and smoke runs (D2): serves
/// canned JSON responses in order and records every request so tests
/// can pin URL, headers, and body shape. Zero network.
#[derive(Debug, Default)]
pub struct FakeTransport {
    responses: Mutex<VecDeque<HttpResponse>>,
    recorded: Mutex<Vec<HttpRequest>>,
}

impl FakeTransport {
    /// A fake serving `responses` in order (200 OK each).
    pub fn new(responses: Vec<Value>) -> Self {
        Self::with_statuses(responses.into_iter().map(|v| (200, v)).collect())
    }

    /// A fake with explicit statuses (tests pin non-2xx handling and
    /// fallback-on-error behavior).
    pub fn with_statuses(responses: Vec<(u16, Value)>) -> Self {
        Self {
            responses: Mutex::new(
                responses
                    .into_iter()
                    .map(|(status, value)| HttpResponse {
                        status,
                        body: value.to_string(),
                    })
                    .collect(),
            ),
            recorded: Mutex::new(Vec::new()),
        }
    }

    /// Every request seen so far, in order (test assertions).
    pub fn requests(&self) -> Vec<HttpRequest> {
        self.recorded.lock().expect("record poisoned").clone()
    }
}

impl Transport for FakeTransport {
    fn post(&self, req: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, LlmError>> {
        Box::pin(async move {
            self.recorded
                .lock()
                .expect("record poisoned")
                .push(req.clone());
            match self.responses.lock().expect("queue poisoned").pop_front() {
                Some(response) => Ok(response),
                None => Err(LlmError::Transport(std::io::Error::other(
                    "fake transport exhausted",
                ))),
            }
        })
    }
}

/// Real HTTP transport over reqwest (D6): JSON bodies, rustls TLS.
/// Never constructed in tests (zero-network rule) — only the smoke
/// example and live wiring use it. `Client::new` panics only if the
/// TLS backend fails to initialize, which is a startup bug, not a
/// runtime condition.
#[derive(Debug, Default)]
pub struct HttpTransport {
    client: reqwest::Client,
}

impl HttpTransport {
    /// No request timeout by default (reqwest's default): acceptable
    /// for the manual smoke path. Timeout/retry policy is deferred to
    /// the live endpoint wiring ticket — see `docs/architecture.md`
    /// Decisions log, 2026-12-14 (no live `HttpTransport`
    /// instantiation exists in `src` yet).
    pub fn new() -> Self {
        Self {
            client: reqwest::Client::new(),
        }
    }
}

impl Transport for HttpTransport {
    fn post(&self, req: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, LlmError>> {
        Box::pin(async move {
            let HttpRequest { url, headers, body } = req;
            let mut builder = self.client.post(&url);
            for (name, value) in &headers {
                builder = builder.header(name.as_str(), value.as_str());
            }
            let resp = builder
                .body(body)
                .send()
                .await
                .map_err(|err| LlmError::Transport(std::io::Error::other(err)))?;
            let status = resp.status().as_u16();
            let body = resp
                .text()
                .await
                .map_err(|err| LlmError::Transport(std::io::Error::other(err)))?;
            Ok(HttpResponse { status, body })
        })
    }
}
