//! Controller side: the one subscriber. Telemetry samples become minute
//! rows; every heartbeat's container snapshot is diffed against the last
//! known state and each transition becomes a `container_state_changes` row.
//!
//! The ingest is a process-wide singleton (like `edge_health`), so the
//! heartbeat handler in `controller.rs` can hand it every heartbeat with one
//! call and an agent, which runs no ingest, pays nothing.

use super::store::{self, ContainerMinuteRow, NodeMinuteRow, StateChange};
use super::{ContainerState, TelemetrySample, SUBJECT_TELEMETRY};
use crate::services::energy::store::{tenant_containers_on_node, TenantContainer};
use crate::services::nats_service::NodeMetrics;
use chrono::{DateTime, Duration, Utc};
use futures::StreamExt;
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use tokio::sync::Mutex;
use tracing::{debug, info, warn};

const TENANTS_CACHE_S: i64 = 60;

/// What the controller last saw of one container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Known {
    pub state: String,
    pub pid: Option<i32>,
    /// When the container entered this state (the agent's clock).
    pub since: DateTime<Utc>,
    pub node_id: String,
    pub name: String,
    pub auto_managed: bool,
}

struct Cached<T> {
    at: DateTime<Utc>,
    value: T,
}

pub struct Ingest {
    pool: PgPool,
    known: Mutex<HashMap<String, Known>>,
    last_heartbeat: Mutex<HashMap<String, DateTime<Utc>>>,
    tenants: Mutex<HashMap<String, Cached<HashMap<String, TenantContainer>>>>,
}

static INGEST: OnceLock<Arc<Ingest>> = OnceLock::new();

/// The controller's ingest, if this process runs one.
pub fn get() -> Option<Arc<Ingest>> {
    INGEST.get().cloned()
}

/// Called from the heartbeat handler with every heartbeat that carries
/// metrics. No-op on an agent.
pub fn on_heartbeat(node_id: &str, ts: DateTime<Utc>, metrics: &NodeMetrics) {
    let Some(ingest) = INGEST.get() else { return };
    let ingest = Arc::clone(ingest);
    let node_id = node_id.to_string();
    let metrics = metrics.clone();
    tokio::spawn(async move { ingest.heartbeat(&node_id, ts, metrics).await });
}

impl Ingest {
    /// Build, seed the known states from the database, and install as the
    /// process's ingest. Returns the same Arc that `get` will.
    pub async fn install(pool: PgPool) -> Arc<Self> {
        let known = match store::last_states(&pool).await {
            Ok(m) => m
                .into_iter()
                .map(|(id, (state, pid, ts))| {
                    (
                        id,
                        Known {
                            state,
                            pid,
                            since: ts,
                            node_id: String::new(),
                            name: String::new(),
                            auto_managed: false,
                        },
                    )
                })
                .collect(),
            Err(e) => {
                warn!("Monitoring: cannot load last states: {e}");
                HashMap::new()
            }
        };
        let me = Arc::new(Self {
            pool,
            known: Mutex::new(known),
            last_heartbeat: Mutex::new(HashMap::new()),
            tenants: Mutex::new(HashMap::new()),
        });
        if INGEST.set(Arc::clone(&me)).is_err() {
            warn!("Monitoring ingest installed twice; keeping the first");
        }
        me
    }

    pub async fn start(self: Arc<Self>, client: async_nats::Client) {
        match client.subscribe(SUBJECT_TELEMETRY).await {
            Ok(mut sub) => {
                let me = Arc::clone(&self);
                tokio::spawn(async move {
                    while let Some(msg) = sub.next().await {
                        match serde_json::from_slice::<TelemetrySample>(&msg.payload) {
                            Ok(s) => me.on_sample(s).await,
                            Err(e) => warn!("Monitoring: bad telemetry sample: {e}"),
                        }
                    }
                });
                info!("📥 Subscribed to: {SUBJECT_TELEMETRY}");
            }
            Err(e) => warn!("Monitoring: cannot subscribe to {SUBJECT_TELEMETRY}: {e}"),
        }
    }

    /// Per node: when its last heartbeat with metrics arrived.
    pub async fn last_heartbeats(&self) -> HashMap<String, DateTime<Utc>> {
        self.last_heartbeat.lock().await.clone()
    }

    /// Everything the controller knows about container states right now.
    pub async fn known_states(&self) -> HashMap<String, Known> {
        self.known.lock().await.clone()
    }

    async fn on_sample(&self, s: TelemetrySample) {
        if s.interval_s <= 0.0 || s.interval_s > 600.0 {
            return;
        }
        let tenants = self.tenants(&s.node_id).await;
        let to_i64 = |v: Option<u64>| v.map(|x| x.min(i64::MAX as u64) as i64);
        let rows: Vec<ContainerMinuteRow> = s
            .containers
            .iter()
            .filter_map(|c| {
                // Unknown to the controller (a registry, a leftover): platform
                // overhead, nobody's row.
                let t = tenants.get(&c.name)?;
                Some(ContainerMinuteRow {
                    container_id: t.container_id.clone(),
                    ts: s.ts,
                    user_id: t.user_id.clone(),
                    node_id: s.node_id.clone(),
                    container_name: c.name.clone(),
                    state: c.state.clone(),
                    interval_s: s.interval_s,
                    cpu_usec: to_i64(c.cpu_usec),
                    mem_bytes: to_i64(c.mem_bytes),
                    mem_limit_bytes: to_i64(c.mem_limit_bytes),
                    pids: c.pids.map(|p| p.min(i32::MAX as u64) as i32),
                    rx_bytes: to_i64(c.rx_bytes),
                    tx_bytes: to_i64(c.tx_bytes),
                    host_mem_bytes: to_i64(c.host_mem_bytes),
                    host_cpu_usec: to_i64(c.host_cpu_usec),
                })
            })
            .collect();
        if rows.is_empty() {
            return;
        }
        match store::insert_container_minutes(&self.pool, &rows).await {
            Ok(()) => debug!("Monitoring: {} → {} container rows", s.node_id, rows.len()),
            Err(e) => warn!(
                "Monitoring: cannot store {} rows for {}: {e}",
                rows.len(),
                s.node_id
            ),
        }
    }

    async fn heartbeat(&self, node_id: &str, ts: DateTime<Utc>, m: NodeMetrics) {
        self.last_heartbeat
            .lock()
            .await
            .insert(node_id.to_string(), ts);

        let running = m
            .containers
            .as_ref()
            .map(|c| c.iter().filter(|s| s.state == "running").count() as i32);
        let total = m.containers.as_ref().map(|c| c.len() as i32);
        let row = NodeMinuteRow {
            node_id: node_id.to_string(),
            ts,
            load_1: m.load_1,
            load_5: m.load_5,
            load_15: m.load_15,
            mem_total_mb: m.mem_total_mb.map(|v| v as i64),
            mem_available_mb: m.mem_available_mb.map(|v| v as i64),
            disk_total_mb: m.disk_total_mb.map(|v| v as i64),
            disk_free_mb: m.disk_free_mb.map(|v| v as i64),
            rootfs_total_mb: m.rootfs_total_mb.map(|v| v as i64),
            rootfs_free_mb: m.rootfs_free_mb.map(|v| v as i64),
            uplink_rx_bytes: m.uplink_rx_bytes.map(|v| v as i64),
            uplink_tx_bytes: m.uplink_tx_bytes.map(|v| v as i64),
            containers_running: running,
            containers_total: total,
            agent_version: m.agent_version.clone(),
            containerd_ok: m.containerd_ok,
        };
        if let Err(e) = store::upsert_node_minute(&self.pool, &row).await {
            warn!("Monitoring: cannot store node row for {node_id}: {e}");
        }

        if let Some(snapshot) = m.containers {
            self.diff_states(node_id, ts, snapshot).await;
        }
    }

    async fn diff_states(&self, node_id: &str, ts: DateTime<Utc>, snapshot: Vec<ContainerState>) {
        let tenants = self.tenants(node_id).await;
        let mut known = self.known.lock().await;
        for c in snapshot {
            // Everything the controller stores is keyed by the database's
            // container_id (the `app-<uuid>` name today), not containerd's hex
            // id, so rows join `containers` and the alarms can compare them.
            // A container the database does not know (a registry, a leftover)
            // keeps the agent's id and matches nobody, which is right.
            let id = tenants
                .get(&c.name)
                .map(|t| t.container_id.clone())
                .unwrap_or_else(|| c.container_id.clone());
            let pid = c.pid.map(|p| p.min(i32::MAX as u32) as i32);
            let change = transition(known.get(&id), &c.state, pid);
            if let Some(from_state) = &change {
                let user_id = tenants.get(&c.name).map(|t| t.user_id.clone());
                let row = StateChange {
                    container_id: id.clone(),
                    user_id,
                    node_id: node_id.to_string(),
                    container_name: c.name.clone(),
                    ts,
                    from_state: from_state.clone(),
                    to_state: c.state.clone(),
                    exit_code: c
                        .exit_code
                        .map(|e| e.clamp(i32::MIN as i64, i32::MAX as i64) as i32),
                    pid,
                };
                if let Err(e) = store::insert_state_change(&self.pool, &row).await {
                    warn!("Monitoring: cannot store state change for {}: {e}", c.name);
                } else {
                    info!(
                        "🔁 {} on {}: {} → {}{}",
                        c.name,
                        node_id,
                        from_state.as_deref().unwrap_or("(new)"),
                        c.state,
                        c.exit_code
                            .map(|e| format!(" (exit {e})"))
                            .unwrap_or_default()
                    );
                }
            }
            let since = match (change, known.get(&id)) {
                (None, Some(k)) => k.since,
                _ => ts,
            };
            known.insert(
                id,
                Known {
                    state: c.state,
                    pid,
                    since,
                    node_id: node_id.to_string(),
                    name: c.name,
                    auto_managed: c.auto_managed,
                },
            );
        }
    }

    async fn tenants(&self, node_id: &str) -> HashMap<String, TenantContainer> {
        let now = Utc::now();
        let mut cache = self.tenants.lock().await;
        if let Some(c) = cache.get(node_id) {
            if now - c.at < Duration::seconds(TENANTS_CACHE_S) {
                return c.value.clone();
            }
        }
        let value = match tenant_containers_on_node(&self.pool, node_id).await {
            Ok(m) => m,
            Err(e) => {
                warn!("Monitoring: container lookup failed for {node_id}: {e}");
                HashMap::new()
            }
        };
        cache.insert(
            node_id.to_string(),
            Cached {
                at: now,
                value: value.clone(),
            },
        );
        value
    }
}

/// Whether a snapshot entry is a transition worth a row, and from what.
/// `Some(None)`: first sighting. `Some(Some(from))`: state changed, or the
/// task pid changed while running (a restart). `None`: nothing new.
pub fn transition(known: Option<&Known>, state: &str, pid: Option<i32>) -> Option<Option<String>> {
    match known {
        None => Some(None),
        Some(k) if k.state != state => Some(Some(k.state.clone())),
        Some(k) if state == "running" && k.pid.is_some() && pid.is_some() && k.pid != pid => {
            Some(Some(k.state.clone()))
        }
        Some(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known(state: &str, pid: Option<i32>) -> Known {
        Known {
            state: state.into(),
            pid,
            since: Utc::now(),
            node_id: "n".into(),
            name: "c".into(),
            auto_managed: false,
        }
    }

    #[test]
    fn first_sighting_is_a_row_with_no_from_state() {
        assert_eq!(transition(None, "running", Some(1)), Some(None));
    }

    #[test]
    fn same_state_same_pid_is_quiet() {
        assert_eq!(
            transition(Some(&known("running", Some(1))), "running", Some(1)),
            None
        );
        assert_eq!(
            transition(Some(&known("stopped", None)), "stopped", None),
            None
        );
    }

    #[test]
    fn state_change_records_where_it_came_from() {
        assert_eq!(
            transition(Some(&known("running", Some(1))), "stopped", None),
            Some(Some("running".into()))
        );
        assert_eq!(
            transition(Some(&known("stopped", None)), "running", Some(7)),
            Some(Some("stopped".into()))
        );
    }

    #[test]
    fn restart_is_running_to_running_with_a_new_pid() {
        assert_eq!(
            transition(Some(&known("running", Some(1))), "running", Some(2)),
            Some(Some("running".into()))
        );
        // A controller that only knew the state (seeded from the database
        // without a pid) does not invent a restart.
        assert_eq!(
            transition(Some(&known("running", None)), "running", Some(2)),
            None
        );
    }
}
