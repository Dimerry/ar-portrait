use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use serde_json::json;

use crate::{db, AppState};

const VERSION: &str = env!("CARGO_PKG_VERSION");

pub async fn healthz() -> impl IntoResponse {
    Json(json!({ "status": "ok", "version": VERSION }))
}

/// 就绪探针：数据库可读、数据目录可写。
pub async fn readyz(State(st): State<AppState>) -> impl IntoResponse {
    let mut checks = serde_json::Map::new();
    let mut ready = true;

    match tokio::time::timeout(Duration::from_secs(2), db::ping(&st.pool)).await {
        Ok(Ok(())) => {
            checks.insert("database".into(), json!({ "ok": true }));
        }
        Ok(Err(e)) => {
            ready = false;
            tracing::warn!(error = %e, "readyz: database ping failed");
            checks.insert(
                "database".into(),
                json!({ "ok": false, "error": "unavailable" }),
            );
        }
        Err(_) => {
            ready = false;
            checks.insert(
                "database".into(),
                json!({ "ok": false, "error": "timeout" }),
            );
        }
    }

    let probe = st.cfg.tmp_dir().join(".ready-probe");
    match tokio::fs::write(&probe, b"ok").await {
        Ok(()) => {
            let _ = tokio::fs::remove_file(&probe).await;
            checks.insert("data_dir".into(), json!({ "ok": true }));
        }
        Err(e) => {
            ready = false;
            tracing::warn!(error = %e, "readyz: data dir is not writable");
            checks.insert(
                "data_dir".into(),
                json!({ "ok": false, "error": "unavailable" }),
            );
        }
    }

    let body = json!({
        "status": if ready { "ready" } else { "not_ready" },
        "version": VERSION,
        "uptimeSeconds": st.started.elapsed().as_secs(),
        "checks": checks,
    });

    if ready {
        (StatusCode::OK, Json(body))
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, Json(body))
    }
}
