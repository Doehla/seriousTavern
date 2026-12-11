//! Binary entry point: serve the app. The bind address comes from
//! `ST_SERVER_HOST` / `ST_SERVER_PORT` (default http://127.0.0.1:8000).

use serious_tavern::config::Settings;
use serious_tavern::create_app;

#[tokio::main]
async fn main() {
    let settings = Settings::from_env();
    let app = create_app(settings.clone());

    let addr = format!("{}:{}", settings.host, settings.port);
    let listener = match tokio::net::TcpListener::bind(&addr).await {
        Ok(listener) => listener,
        Err(err) => panic!("failed to bind {addr}: {err}"),
    };

    println!(
        "{} listening on http://{}",
        settings.app_name,
        listener.local_addr().expect("no local address")
    );

    axum::serve(listener, app).await.expect("server error");
}
