// routes/health.rs — "is the controller itself alive?", for something outside it.
//
// The controller cannot alarm about its own death, so a cron on another
// WireGuard peer curls this once a minute and pushes to ntfy when it fails
// (see setup/MONITORING.md). 200 when the database answers, 503 when it
// does not. An agent has no database and is alive if it answers at all.
// Unauthenticated: it says nothing a peer on the VPN could not infer.

use crate::config::OperationMode;
use crate::controller::OrchestratorService;
use crate::services::monitoring::{ingest, store};
use chrono::{Duration, Utc};
use rocket::http::Status;
use rocket::serde::json::Json;

/// A heartbeat this recent means the node is online (same as /api/nodes).
const ONLINE_WITHIN_S: i64 = 180;

#[get("/health")]
pub async fn health(
    orchestrator: &rocket::State<OrchestratorService>,
    pool: &rocket::State<sqlx::PgPool>,
) -> (Status, Json<serde_json::Value>) {
    let version = env!("CARGO_PKG_VERSION");
    let mode = format!("{:?}", orchestrator.mode).to_lowercase();
    if matches!(orchestrator.mode, OperationMode::Agent) {
        return (
            Status::Ok,
            Json(serde_json::json!({ "status": "ok", "version": version, "mode": mode })),
        );
    }
    let nodes = match store::active_nodes(pool.inner()).await {
        Ok(n) => n,
        Err(e) => {
            return (
                Status::ServiceUnavailable,
                Json(serde_json::json!({
                    "status": "degraded", "version": version, "mode": mode,
                    "error": format!("database: {e}"),
                })),
            );
        }
    };
    let now = Utc::now();
    let seen = match ingest::get() {
        Some(i) => i.last_heartbeats().await,
        None => orchestrator
            .get_nodes()
            .await
            .into_iter()
            .map(|n| (n.id, n.last_heartbeat))
            .collect(),
    };
    // A hybrid node is the process answering: online by definition, like /api/nodes.
    let local =
        matches!(orchestrator.mode, OperationMode::Hybrid).then_some(orchestrator.node_id.as_str());
    let online = nodes
        .iter()
        .filter(|n| {
            local == Some(n.as_str())
                || seen
                    .get(*n)
                    .is_some_and(|t| now - *t < Duration::seconds(ONLINE_WITHIN_S))
        })
        .count();
    let open_alarms = store::count_open_alarms(pool.inner()).await.unwrap_or(-1);
    (
        Status::Ok,
        Json(serde_json::json!({
            "status": "ok",
            "version": version,
            "mode": mode,
            "nodes_total": nodes.len(),
            "nodes_online": online,
            "open_alarms": open_alarms,
            "timestamp": now,
        })),
    )
}
