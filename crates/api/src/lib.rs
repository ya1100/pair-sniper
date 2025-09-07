use anyhow::Result;
use axum::{extract::State, response::IntoResponse, routing::get, Json, Router};
use sniper_state::SharedState;
use tracing::info;

#[derive(serde::Serialize)]
struct Status {
    candidates: usize,
    armed: usize,
}

async fn health() -> &'static str { "ok" }

async fn status(State(state): State<SharedState>) -> impl IntoResponse {
    Json(Status {
        candidates: state.list_candidates().len(),
        armed: state.list_armed().len(),
    })
}
async fn list_candidates(State(state): State<SharedState>) -> impl IntoResponse {
    Json(state.list_candidates())
}

async fn list_armed(State(state): State<SharedState>) -> impl IntoResponse {
    Json(state.list_armed())
}

pub async fn start_server(bind: String, state: SharedState) -> Result<()> {
    let app = Router::new()
        .route("/health", get(health))
        .route("/candidates", get(list_candidates))
        .route("/armed", get(list_armed))
        .route("/status", get(status))
        .with_state(state);

    info!("api listening on {}", bind);
    tokio::spawn(async move {
        let listener = tokio::net::TcpListener::bind(bind).await.unwrap();
        axum::serve(listener, app).await.unwrap();
    });
    Ok(())
}

// pub async fn start_server_old(bind: String) -> Result<()> {
//     let app = Router::new().route("/health", get(health));
//     info!("api listening on {}", bind);
//     tokio::spawn(async move {
//         let listener = tokio::net::TcpListener::bind(bind).await.unwrap();
//         axum::serve(listener, app).await.unwrap();
//     });
//     Ok(())
// }
