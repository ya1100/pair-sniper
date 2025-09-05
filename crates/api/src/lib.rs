use anyhow::Result;
use axum::{routing::get, Router};
use tracing::info;

async fn health() -> &'static str { "ok" }

pub async fn start_server(bind: String) -> Result<()> {
    let app = Router::new().route("/health", get(health));
    info!("api listening on {}", bind);
    tokio::spawn(async move {
        let listener = tokio::net::TcpListener::bind(bind).await.unwrap();
        axum::serve(listener, app).await.unwrap();
    });
    Ok(())
}
