//! Integration tests for the health endpoint.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::Value;
use serious_tavern::config::Settings;
use serious_tavern::create_app;
use tower::ServiceExt;

#[tokio::test]
async fn health_returns_ok() {
    let app = create_app(Settings::default());

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();

    assert_eq!(body["status"], "ok");
    assert!(!body["version"].as_str().unwrap().is_empty());
}
