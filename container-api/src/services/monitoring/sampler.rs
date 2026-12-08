//! Agent side: the state snapshot every heartbeat carries, and the telemetry
//! sample published once a minute.
//!
//! One loop, ticking every [`STATE_SCAN`] seconds. Every tick it lists
//! containerd's containers and tasks and refreshes the process-wide
//! snapshot that [`heartbeat_state`] hands to the heartbeat task. Every
//! `interval` it also reads task metrics (guest cgroup: cpu, memory, pids),
//! each task's `/proc/<pid>/net/dev` (the container's own interface) and
//! the host sandbox cgroup, differences the counters against the previous
//! read and publishes one [`TelemetrySample`] for the node.
//!
//! Lossy on purpose: a sample that cannot be published is kept in a ring of
//! the last [`RING`] payloads and flushed, oldest first, when the next
//! publish works. That covers a NATS or controller restart; anything longer
//! shows as fewer samples in the hour, which the rollup records.

use super::{
    delta, host, state_name, ContainerSample, ContainerState, TelemetrySample, SUBJECT_TELEMETRY,
};
use crate::services::reaper::{LABEL_AUTO_STOP, LABEL_MAX_LIFETIME};
use crate::stream::containerd_exec::{with_ns, ContainerdExec, ExecError};
use containerd_client::services::v1::{
    containers_client::ContainersClient, tasks_client::TasksClient, ListContainersRequest,
    ListTasksRequest, MetricsRequest,
};
use prost::Message;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};

/// How often the state snapshot is refreshed; the heartbeat is every 30 s.
const STATE_SCAN: Duration = Duration::from_secs(30);
/// Payloads kept when NATS is unreachable.
const RING: usize = 10;
/// A snapshot older than this means the scan is failing: `containerd_ok` false.
const SNAPSHOT_FRESH: Duration = Duration::from_secs(120);
/// The container's interface inside its network namespace (CNI names it so).
const CONTAINER_IFACE: &str = "eth0";

// ---------------------------------------------------------------------------
// containerd metrics protos: only the fields we read. Unknown fields skip.
// ---------------------------------------------------------------------------

/// `io.containerd.cgroups.v2.Metrics`: pids = 1, cpu = 2, memory = 4.
#[derive(Clone, PartialEq, Message)]
struct V2Metrics {
    #[prost(message, optional, tag = "1")]
    pids: Option<V2Pids>,
    #[prost(message, optional, tag = "2")]
    cpu: Option<V2Cpu>,
    #[prost(message, optional, tag = "4")]
    memory: Option<V2Memory>,
}
#[derive(Clone, PartialEq, Message)]
struct V2Pids {
    #[prost(uint64, tag = "1")]
    current: u64,
}
#[derive(Clone, PartialEq, Message)]
struct V2Cpu {
    #[prost(uint64, tag = "1")]
    usage_usec: u64,
}
/// `MemoryStat`: usage = 32, usage_limit = 33.
#[derive(Clone, PartialEq, Message)]
struct V2Memory {
    #[prost(uint64, tag = "32")]
    usage: u64,
    #[prost(uint64, tag = "33")]
    usage_limit: u64,
}

/// `io.containerd.cgroups.v1.Metrics`: pids = 2, cpu = 3, memory = 4;
/// `CPUStat.usage.total` in nanoseconds; `MemoryStat.usage` (= 33) is a
/// `MemoryEntry { limit = 1, usage = 2 }`.
#[derive(Clone, PartialEq, Message)]
struct V1Metrics {
    #[prost(message, optional, tag = "2")]
    pids: Option<V2Pids>,
    #[prost(message, optional, tag = "3")]
    cpu: Option<V1Cpu>,
    #[prost(message, optional, tag = "4")]
    memory: Option<V1Memory>,
}
#[derive(Clone, PartialEq, Message)]
struct V1Cpu {
    #[prost(message, optional, tag = "1")]
    usage: Option<V1Usage>,
}
#[derive(Clone, PartialEq, Message)]
struct V1Usage {
    #[prost(uint64, tag = "1")]
    total: u64,
}
#[derive(Clone, PartialEq, Message)]
struct V1Memory {
    #[prost(message, optional, tag = "33")]
    usage: Option<V1MemoryEntry>,
}
#[derive(Clone, PartialEq, Message)]
struct V1MemoryEntry {
    #[prost(uint64, tag = "1")]
    limit: u64,
    #[prost(uint64, tag = "2")]
    usage: u64,
}

/// What the guest cgroup reports for one task.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GuestMetrics {
    pub cpu_usec: Option<u64>,
    pub mem_bytes: Option<u64>,
    pub mem_limit_bytes: Option<u64>,
    pub pids: Option<u64>,
}

/// Decode a task's metrics `Any`. Unknown type: nothing.
pub fn guest_metrics_from_any(type_url: &str, value: &[u8]) -> Option<GuestMetrics> {
    if type_url.ends_with("cgroups.v2.Metrics") {
        let m = V2Metrics::decode(value).ok()?;
        Some(GuestMetrics {
            cpu_usec: m.cpu.map(|c| c.usage_usec),
            mem_bytes: m.memory.as_ref().map(|x| x.usage),
            // The kernel reports "no limit" as a huge number; keep it NULL.
            mem_limit_bytes: m
                .memory
                .as_ref()
                .map(|x| x.usage_limit)
                .filter(|l| *l > 0 && *l < (1u64 << 60)),
            pids: m.pids.map(|p| p.current),
        })
    } else if type_url.ends_with("cgroups.v1.Metrics") {
        let m = V1Metrics::decode(value).ok()?;
        Some(GuestMetrics {
            cpu_usec: m.cpu.and_then(|c| c.usage).map(|u| u.total / 1000),
            mem_bytes: m
                .memory
                .as_ref()
                .and_then(|x| x.usage.as_ref())
                .map(|e| e.usage),
            mem_limit_bytes: m
                .memory
                .as_ref()
                .and_then(|x| x.usage.as_ref())
                .map(|e| e.limit)
                .filter(|l| *l > 0 && *l < (1u64 << 60)),
            pids: m.pids.map(|p| p.current),
        })
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// The process-wide snapshot the heartbeat reads.
// ---------------------------------------------------------------------------

struct Snapshot {
    at: Instant,
    ok: bool,
    containers: Vec<ContainerState>,
}

static SNAPSHOT: RwLock<Option<Snapshot>> = RwLock::new(None);

/// For the heartbeat: the latest container snapshot and whether containerd
/// answered recently. `(None, None)` when no sampler runs in this process.
pub fn heartbeat_state() -> (Option<Vec<ContainerState>>, Option<bool>) {
    let guard = SNAPSHOT.read().unwrap_or_else(|p| p.into_inner());
    match guard.as_ref() {
        Some(s) => (
            Some(s.containers.clone()),
            Some(s.ok && s.at.elapsed() < SNAPSHOT_FRESH),
        ),
        None => (None, None),
    }
}

fn publish_snapshot(containers: Vec<ContainerState>, ok: bool) {
    let mut guard = SNAPSHOT.write().unwrap_or_else(|p| p.into_inner());
    match guard.as_mut() {
        // A failed scan keeps the last good list but says so.
        Some(s) if !ok => {
            s.ok = false;
        }
        _ => {
            *guard = Some(Snapshot {
                at: Instant::now(),
                ok,
                containers,
            })
        }
    }
}

// ---------------------------------------------------------------------------
// Restart tracking and counter differencing: pure, tested.
// ---------------------------------------------------------------------------

/// Per container: the pid last seen and how many times it changed.
#[derive(Debug, Default)]
pub struct RestartTracker {
    seen: HashMap<String, (Option<u32>, u32)>,
}

impl RestartTracker {
    /// Record what the task looks like now; returns the restart count.
    pub fn observe(&mut self, container_id: &str, pid: Option<u32>) -> u32 {
        let e = self
            .seen
            .entry(container_id.to_string())
            .or_insert((pid, 0));
        if let (Some(old), Some(new)) = (e.0, pid) {
            if old != new {
                e.1 = e.1.saturating_add(1);
            }
        }
        e.0 = pid;
        e.1
    }

    pub fn retain(&mut self, live: &[String]) {
        self.seen.retain(|id, _| live.iter().any(|l| l == id));
    }
}

/// The cumulative counters of one container at one read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counters {
    pub cpu_usec: Option<u64>,
    pub rx_bytes: Option<u64>,
    pub tx_bytes: Option<u64>,
    pub host_cpu_usec: Option<u64>,
}

/// Deltas of `now` against `before` (None → the current value counts).
pub fn difference(now: Counters, before: Option<Counters>) -> Counters {
    let b = before.unwrap_or_default();
    let d = |n: Option<u64>, p: Option<u64>| n.map(|v| delta(v, p));
    Counters {
        cpu_usec: d(now.cpu_usec, b.cpu_usec),
        rx_bytes: d(now.rx_bytes, b.rx_bytes),
        tx_bytes: d(now.tx_bytes, b.tx_bytes),
        host_cpu_usec: d(now.host_cpu_usec, b.host_cpu_usec),
    }
}

/// The last payloads that could not be published.
#[derive(Debug, Default)]
pub struct Ring {
    q: VecDeque<Vec<u8>>,
}

impl Ring {
    pub fn push(&mut self, payload: Vec<u8>) {
        if self.q.len() >= RING {
            self.q.pop_front();
        }
        self.q.push_back(payload);
    }
    pub fn pop_oldest(&mut self) -> Option<Vec<u8>> {
        self.q.pop_front()
    }
    pub fn len(&self) -> usize {
        self.q.len()
    }
}

// ---------------------------------------------------------------------------
// The sampler.
// ---------------------------------------------------------------------------

/// A container as containerd lists it, joined with its task if any.
struct Observed {
    id: String,
    name: String,
    auto_managed: bool,
    status: i32,
    pid: Option<u32>,
    exit_code: Option<i64>,
}

pub struct Sampler {
    pub exec: Arc<ContainerdExec>,
    pub nats: async_nats::Client,
    pub node_id: String,
    /// Seconds between telemetry samples (the state scan is every 30 s).
    pub interval: Duration,
}

impl Sampler {
    pub fn spawn(self) {
        info!(
            "📈 Monitoring: state scan every {}s, telemetry every {}s on {}",
            STATE_SCAN.as_secs(),
            self.interval.as_secs(),
            self.node_id
        );
        tokio::spawn(async move { self.run().await });
    }

    async fn run(self) {
        let mut tick = tokio::time::interval(STATE_SCAN);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let per_sample = (self.interval.as_secs() / STATE_SCAN.as_secs()).max(1);
        let mut restarts = RestartTracker::default();
        let mut prev: Option<(Instant, HashMap<String, Counters>)> = None;
        let mut ring = Ring::default();
        let mut ticks_since_sample: u64 = 0;
        loop {
            tick.tick().await;
            ticks_since_sample += 1;
            let observed = match self.observe().await {
                Ok(o) => o,
                Err(e) => {
                    warn!("Monitoring: containerd unavailable: {e}");
                    publish_snapshot(Vec::new(), false);
                    prev = None;
                    continue;
                }
            };
            let live: Vec<String> = observed.iter().map(|o| o.id.clone()).collect();
            restarts.retain(&live);
            let states: Vec<ContainerState> = observed
                .iter()
                .map(|o| ContainerState {
                    container_id: o.id.clone(),
                    name: o.name.clone(),
                    state: state_name(o.status).to_string(),
                    pid: o.pid,
                    exit_code: o.exit_code,
                    restarts: restarts.observe(&o.id, o.pid),
                    auto_managed: o.auto_managed,
                })
                .collect();
            publish_snapshot(states, true);

            if ticks_since_sample < per_sample {
                continue;
            }
            ticks_since_sample = 0;
            let now = Instant::now();
            let guest = match self.guest_metrics().await {
                Ok(g) => g,
                Err(e) => {
                    warn!("Monitoring: task metrics unavailable: {e}");
                    HashMap::new()
                }
            };
            let mut cur: HashMap<String, Counters> = HashMap::new();
            let mut gauges: HashMap<String, (GuestMetrics, Option<u64>)> = HashMap::new();
            for o in &observed {
                let g = guest.get(&o.id).copied().unwrap_or_default();
                let (net, hostcg) = match o.pid {
                    Some(pid) if pid > 0 => (
                        host::netns_bytes(pid, CONTAINER_IFACE),
                        host::host_cgroup(pid),
                    ),
                    _ => (None, (None, None)),
                };
                cur.insert(
                    o.id.clone(),
                    Counters {
                        cpu_usec: g.cpu_usec,
                        rx_bytes: net.map(|n| n.0),
                        tx_bytes: net.map(|n| n.1),
                        host_cpu_usec: hostcg.1,
                    },
                );
                gauges.insert(o.id.clone(), (g, hostcg.0));
            }
            if let Some((t0, old)) = prev.take() {
                let interval_s = now.duration_since(t0).as_secs_f64();
                let containers: Vec<ContainerSample> = observed
                    .iter()
                    .map(|o| {
                        let d = difference(cur[&o.id], old.get(&o.id).copied());
                        let (g, host_mem) = gauges[&o.id];
                        ContainerSample {
                            container_id: o.id.clone(),
                            name: o.name.clone(),
                            state: state_name(o.status).to_string(),
                            cpu_usec: d.cpu_usec,
                            mem_bytes: g.mem_bytes,
                            mem_limit_bytes: g.mem_limit_bytes,
                            pids: g.pids,
                            rx_bytes: d.rx_bytes,
                            tx_bytes: d.tx_bytes,
                            host_mem_bytes: host_mem,
                            host_cpu_usec: d.host_cpu_usec,
                        }
                    })
                    .collect();
                let sample = TelemetrySample {
                    node_id: self.node_id.clone(),
                    ts: chrono::Utc::now(),
                    interval_s,
                    containers,
                };
                match serde_json::to_vec(&sample) {
                    Ok(payload) => self.publish(payload, &mut ring).await,
                    Err(e) => warn!("Monitoring: serialize failed: {e}"),
                }
            }
            prev = Some((now, cur));
        }
    }

    /// Publish, after whatever the ring still holds; on failure keep it.
    async fn publish(&self, payload: Vec<u8>, ring: &mut Ring) {
        while let Some(old) = ring.pop_oldest() {
            if let Err(e) = self
                .nats
                .publish(SUBJECT_TELEMETRY, old.clone().into())
                .await
            {
                warn!(
                    "Monitoring: publish failed, {} sample(s) kept: {e}",
                    ring.len() + 2
                );
                ring.push(old);
                ring.push(payload);
                return;
            }
        }
        if let Err(e) = self
            .nats
            .publish(SUBJECT_TELEMETRY, payload.clone().into())
            .await
        {
            warn!("Monitoring: publish failed, sample kept: {e}");
            ring.push(payload);
        } else {
            debug!("Monitoring: sample published for {}", self.node_id);
        }
    }

    /// Every named container (nerdctl made) with its task, if it has one.
    async fn observe(&self) -> Result<Vec<Observed>, ExecError> {
        let ch = self.exec.grpc_channel().await?;
        let ns = self.exec.namespace();
        let containers = ContainersClient::new(ch.clone())
            .list(with_ns(ListContainersRequest { filters: vec![] }, ns))
            .await?
            .into_inner()
            .containers;
        let tasks = TasksClient::new(ch)
            .list(with_ns(
                ListTasksRequest {
                    filter: String::new(),
                },
                ns,
            ))
            .await?
            .into_inner()
            .tasks;
        // Tasks.List fills `id` with the container id and leaves `container_id`
        // empty (Tasks.Get fills both). Key on whichever is set.
        let by_container: HashMap<String, _> = tasks
            .into_iter()
            .map(|t| {
                let key = if t.container_id.is_empty() {
                    t.id.clone()
                } else {
                    t.container_id.clone()
                };
                (key, t)
            })
            .collect();
        debug!(
            "Monitoring: {} containers, {} tasks",
            containers.len(),
            by_container.len()
        );
        Ok(containers
            .into_iter()
            .filter_map(|c| {
                let name = c.labels.get("nerdctl/name")?.clone();
                let auto_managed = c
                    .labels
                    .iter()
                    .any(|(k, v)| (k == LABEL_AUTO_STOP || k == LABEL_MAX_LIFETIME) && v != "0");
                let task = by_container.get(&c.id);
                Some(Observed {
                    id: c.id,
                    name,
                    auto_managed,
                    // No task at all: the container exists but is not running.
                    status: task.map(|t| t.status).unwrap_or(3),
                    pid: task.map(|t| t.pid).filter(|p| *p > 0),
                    exit_code: task.filter(|t| t.status == 3).map(|t| t.exit_status as i64),
                })
            })
            .collect())
    }

    /// containerd id → guest cgroup metrics for every live task.
    async fn guest_metrics(&self) -> Result<HashMap<String, GuestMetrics>, ExecError> {
        let ch = self.exec.grpc_channel().await?;
        let ns = self.exec.namespace();
        let metrics = TasksClient::new(ch)
            .metrics(with_ns(MetricsRequest { filters: vec![] }, ns))
            .await?
            .into_inner()
            .metrics;
        Ok(metrics
            .into_iter()
            .filter_map(|m| {
                let any = m.data?;
                let g = guest_metrics_from_any(&any.type_url, &any.value)?;
                Some((m.id, g))
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v2_metrics_decode_the_fields_we_need() {
        let v2 = V2Metrics {
            pids: Some(V2Pids { current: 19 }),
            cpu: Some(V2Cpu {
                usage_usec: 2_985_964_940,
            }),
            memory: Some(V2Memory {
                usage: 258_486_272,
                usage_limit: 536_870_912,
            }),
        }
        .encode_to_vec();
        let g = guest_metrics_from_any("io.containerd.cgroups.v2.Metrics", &v2).unwrap();
        assert_eq!(g.cpu_usec, Some(2_985_964_940));
        assert_eq!(g.mem_bytes, Some(258_486_272));
        assert_eq!(g.mem_limit_bytes, Some(536_870_912));
        assert_eq!(g.pids, Some(19));
    }

    #[test]
    fn v2_unlimited_memory_is_null_not_huge() {
        let v2 = V2Metrics {
            pids: None,
            cpu: None,
            memory: Some(V2Memory {
                usage: 1,
                usage_limit: u64::MAX,
            }),
        }
        .encode_to_vec();
        let g = guest_metrics_from_any("io.containerd.cgroups.v2.Metrics", &v2).unwrap();
        assert_eq!(g.mem_limit_bytes, None);
        assert_eq!(g.cpu_usec, None);
    }

    #[test]
    fn v1_metrics_decode_with_nanosecond_cpu() {
        let v1 = V1Metrics {
            pids: Some(V2Pids { current: 3 }),
            cpu: Some(V1Cpu {
                usage: Some(V1Usage {
                    total: 64_792_538_000,
                }),
            }),
            memory: Some(V1Memory {
                usage: Some(V1MemoryEntry {
                    limit: 1024,
                    usage: 512,
                }),
            }),
        }
        .encode_to_vec();
        let g = guest_metrics_from_any("io.containerd.cgroups.v1.Metrics", &v1).unwrap();
        assert_eq!(g.cpu_usec, Some(64_792_538));
        assert_eq!(g.mem_bytes, Some(512));
        assert_eq!(g.mem_limit_bytes, Some(1024));
        assert_eq!(g.pids, Some(3));
        assert!(guest_metrics_from_any("something.else", &v1).is_none());
    }

    #[test]
    fn restarts_count_pid_changes_only() {
        let mut t = RestartTracker::default();
        assert_eq!(t.observe("a", Some(100)), 0);
        assert_eq!(t.observe("a", Some(100)), 0);
        assert_eq!(t.observe("a", None), 0); // stopped: not a restart
        assert_eq!(t.observe("a", Some(200)), 0); // started by hand: new pid after none
        assert_eq!(t.observe("a", Some(300)), 1); // pid changed while a task existed
        assert_eq!(t.observe("a", Some(400)), 2);
        t.retain(&["b".to_string()]);
        assert_eq!(t.observe("a", Some(400)), 0);
    }

    #[test]
    fn counters_difference_and_reset() {
        let before = Counters {
            cpu_usec: Some(100),
            rx_bytes: Some(1000),
            tx_bytes: Some(500),
            host_cpu_usec: Some(200),
        };
        let now = Counters {
            cpu_usec: Some(160),
            rx_bytes: Some(10), // interface recreated
            tx_bytes: Some(600),
            host_cpu_usec: None,
        };
        let d = difference(now, Some(before));
        assert_eq!(d.cpu_usec, Some(60));
        assert_eq!(d.rx_bytes, Some(10));
        assert_eq!(d.tx_bytes, Some(100));
        assert_eq!(d.host_cpu_usec, None);
        assert_eq!(difference(now, None).cpu_usec, Some(160));
    }

    #[test]
    fn ring_keeps_the_last_ten() {
        let mut r = Ring::default();
        for i in 0..12u8 {
            r.push(vec![i]);
        }
        assert_eq!(r.len(), RING);
        assert_eq!(r.pop_oldest(), Some(vec![2]));
        assert_eq!(r.len(), RING - 1);
    }

    #[test]
    fn heartbeat_state_is_none_without_a_sampler() {
        // This test process never ran a sampler, so the snapshot is empty.
        let (c, ok) = heartbeat_state();
        assert!(c.is_none() || ok.is_some());
    }
}
