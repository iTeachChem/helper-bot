use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Path, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{routing::get, Json, Router};
use serde_json::{json, Value};

use crate::mocks::Firestore;

/// How long a computed leaderboard is reused (Firestore reads cost quota).
const CACHE_FOR: Duration = Duration::from_secs(60);

#[derive(Clone, Default)]
struct AppState {
    firestore: Option<Arc<Firestore>>,
    cache: Arc<Mutex<HashMap<String, (Instant, Value)>>>,
}

async fn health() -> Json<Value> {
    Json(json!({ "status": "Working ok" }))
}

/// GET /mocks/<test> ("1", "test1", "sample" or "latest"): the test's one
/// leaderboard (everyone who has taken it) as JSON, names and marks only. Open to any site (CORS *).
async fn mocks_board(State(st): State<AppState>, Path(which): Path<String>) -> Response {
    let cors = [(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"), (header::CACHE_CONTROL, "public, max-age=60")];
    let Some(fs) = st.firestore.clone() else {
        return (StatusCode::SERVICE_UNAVAILABLE, cors, Json(json!({"error": "not set up"}))).into_response();
    };
    let key = which.to_lowercase();
    if let Some((at, v)) = st.cache.lock().unwrap().get(&key) {
        if at.elapsed() < CACHE_FOR {
            return (cors, Json(v.clone())).into_response();
        }
    }
    let now = chrono::Utc::now();
    let result = async {
        let tests = fs.tests().await?;
        let arg = if key == "latest" { None } else { Some(key.as_str()) };
        let Some(test) = crate::mocks::pick_test(&tests, arg, now).cloned() else { return anyhow::Ok(None) };
        let k = fs.key(&test.id).await?;
        let attempts = fs.attempts(&test.id).await?;
        anyhow::Ok(Some(crate::mocks::boards_json(&test, &k, &attempts, now)))
    }
    .await;
    match result {
        Ok(Some(v)) => {
            st.cache.lock().unwrap().insert(key, (Instant::now(), v.clone()));
            (cors, Json(v)).into_response()
        }
        Ok(None) => (StatusCode::NOT_FOUND, cors, Json(json!({"error": "no such test"}))).into_response(),
        Err(e) => {
            tracing::warn!("mocks board {which}: {e:#}");
            (StatusCode::BAD_GATEWAY, cors, Json(json!({"error": "could not read scores"}))).into_response()
        }
    }
}

fn router(state: AppState) -> Router {
    // anything else falls through to axum's 404
    Router::new()
        .route("/health", get(health))
        .route("/mocks/{test}", get(mocks_board))
        .with_state(state)
}

/// Port: PORT (set by zerops.yml, which also points the readiness check at it), then 8080.
pub async fn serve(firestore: Option<Arc<Firestore>>) {
    let port: u16 = std::env::var("PORT")
        .ok()
        .and_then(|p| p.trim().parse().ok())
        .unwrap_or(8080);
    let host = std::env::var("HOST").unwrap_or_else(|_| "0.0.0.0".into());

    let listener = match tokio::net::TcpListener::bind((host.as_str(), port)).await {
        Ok(l) => l,
        Err(e) => {
            tracing::error!("health: could not bind {host}:{port}: {e}");
            return;
        }
    };
    tracing::info!("health server listening on port {port}");
    let state = AppState { firestore, cache: Default::default() };
    if let Err(e) = axum::serve(listener, router(state)).await {
        tracing::error!("health: server stopped: {e}");
    }
}
