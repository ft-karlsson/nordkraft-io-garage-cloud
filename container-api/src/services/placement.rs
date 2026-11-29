// src/services/placement.rs — which node gets a container.
//
// Candidates come from the database (garage, hardware, architecture, least
// loaded first); the disk check uses the nodes' latest heartbeats held by the
// orchestrator and the volume sizes already promised on each node. A node
// that has not reported its disks yet is taken as it comes, with a warning:
// an older agent must not stop deploys.

use crate::config::AppConfig;
use crate::controller::OrchestratorService;
use crate::services::node_capacity::{why_not_fit, Need, NodeCapacity, Policy};
use crate::storage::{allocated_volume_mb, candidate_nodes};
use sqlx::PgPool;
use tracing::{info, warn};

fn policy(config: &AppConfig) -> Policy {
    Policy {
        reserve_percent: config.node_disk_reserve_percent,
    }
}

/// The first candidate node with room for `need`, or why none has.
pub async fn pick_node(
    pool: &PgPool,
    orchestrator: &OrchestratorService,
    config: &AppConfig,
    garage_id: &str,
    hardware_preference: &Option<String>,
    architecture: &Option<String>,
    need: &Need,
) -> Result<String, String> {
    let candidates = candidate_nodes(pool, garage_id, hardware_preference, architecture)
        .await
        .map_err(|e| format!("Failed to select node: {e}"))?;
    if candidates.is_empty() {
        return Err(format!("No suitable node found in garage {garage_id}"));
    }
    let policy = policy(config);
    let mut refused = Vec::new();
    for node_id in candidates {
        let cap = orchestrator.node_capacity(&node_id).await;
        let allocated = allocated_volume_mb(pool, &node_id).await.unwrap_or(0);
        match why_not_fit(cap.as_ref(), allocated, need, &policy) {
            None => {
                if cap.is_none() {
                    warn!(
                        "placement: {node_id} has not reported its disks since start, placing blind"
                    );
                }
                return Ok(node_id);
            }
            Some(why) => {
                info!("placement: skipping {node_id}: {why}");
                refused.push(format!("{node_id}: {why}"));
            }
        }
    }
    Err(format!(
        "No node in garage {garage_id} has room for this container ({} MB volume, {} MB rootfs). {}",
        need.volume_mb,
        need.rootfs_mb,
        refused.join(" | ")
    ))
}

/// Whether `node_id` can take `extra_volume_mb` more of promised volume
/// space. Only the volumes filesystem counts: growing a volume does not
/// touch the containers' own filesystems.
pub async fn room_for_growth(
    pool: &PgPool,
    orchestrator: &OrchestratorService,
    config: &AppConfig,
    node_id: &str,
    extra_volume_mb: u64,
) -> Result<(), String> {
    let cap = orchestrator
        .node_capacity(node_id)
        .await
        .map(|c| NodeCapacity {
            rootfs_total_mb: None,
            rootfs_free_mb: None,
            ..c
        });
    let allocated = allocated_volume_mb(pool, node_id).await.unwrap_or(0);
    let need = Need {
        volume_mb: extra_volume_mb,
        rootfs_mb: 0,
    };
    match why_not_fit(cap.as_ref(), allocated, &need, &policy(config)) {
        None => Ok(()),
        Some(why) => Err(format!(
            "Node {node_id} has no room for {extra_volume_mb} MB more volume: {why}"
        )),
    }
}
