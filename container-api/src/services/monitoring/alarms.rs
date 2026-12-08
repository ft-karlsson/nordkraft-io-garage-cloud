//! The one alarm evaluator. Every minute on the controller it works out
//! which conditions hold right now, compares that with the open rows in
//! `alarms`, opens what is new and closes what has stopped being true, and
//! pushes each transition to the owner through the signup backend's notify
//! route (ntfy), the way account deletion and edge health already do.
//!
//! Rules are constants here. Every rule we would write today is global; a
//! rules table arrives with the first per-customer threshold. Messages
//! carry node ids, container ids and numbers, never a customer's name.

use super::ingest::Ingest;
use super::store::{self, OpenAlarm};
use crate::services::mail_client::MailClient;
use chrono::{DateTime, Duration, Utc};
use sqlx::PgPool;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;
use tracing::{debug, info, warn};

pub const NODE_SILENT: &str = "node_silent";
pub const NODE_DISK_HIGH: &str = "node_disk_high";
pub const NODE_MEMORY_LOW: &str = "node_memory_low";
pub const CONTAINER_CRASH_LOOP: &str = "container_crash_loop";
pub const CONTAINER_DOWN: &str = "container_down";
pub const CONTAINER_STOPPED_LONG: &str = "container_stopped_long";
pub const CONTAINER_CPU_PINNED: &str = "container_cpu_pinned";

/// No heartbeat for this long from an active node.
pub const NODE_SILENT_AFTER_S: i64 = 300;
/// The controller does not judge silence until it has run this long.
pub const WARMUP_S: u64 = 300;
/// Disk: open at or above, close below.
pub const DISK_OPEN_PCT: f64 = 90.0;
pub const DISK_CLOSE_PCT: f64 = 85.0;
/// Memory available as percent of total, held for 5 minutes.
pub const MEM_OPEN_PCT: f64 = 5.0;
pub const MEM_CLOSE_PCT: f64 = 10.0;
pub const MEM_WINDOW_MIN: i64 = 5;
/// Restarts within the window.
pub const CRASH_LOOP_RESTARTS: i64 = 3;
pub const CRASH_LOOP_WINDOW_MIN: i64 = 10;
/// Not running while the database says running, for this long.
pub const DOWN_AFTER_S: i64 = 120;
/// Stopped for this long.
pub const STOPPED_LONG_DAYS: i64 = 30;
/// CPU at or above this share of the allocation for every hour of the window.
pub const CPU_PINNED_RATIO: f64 = 0.95;
pub const CPU_PINNED_HOURS: i64 = 48;

/// A condition that holds right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Active {
    pub kind: &'static str,
    pub subject: String,
    pub node_id: Option<String>,
    pub user_id: Option<String>,
    pub details: String,
}

/// Which active conditions have no open row (open them) and which open rows
/// have no active condition (close them). Pure.
pub fn reconcile<'a>(
    open: &'a [OpenAlarm],
    active: &'a [Active],
) -> (Vec<&'a Active>, Vec<&'a OpenAlarm>) {
    let open_keys: HashSet<(&str, &str)> = open
        .iter()
        .map(|o| (o.kind.as_str(), o.subject.as_str()))
        .collect();
    let active_keys: HashSet<(&str, &str)> = active
        .iter()
        .map(|a| (a.kind, a.subject.as_str()))
        .collect();
    let to_open = active
        .iter()
        .filter(|a| !open_keys.contains(&(a.kind, a.subject.as_str())))
        .collect();
    let to_close = open
        .iter()
        .filter(|o| !active_keys.contains(&(o.kind.as_str(), o.subject.as_str())))
        .collect();
    (to_open, to_close)
}

fn is_open(open: &[OpenAlarm], kind: &str, subject: &str) -> bool {
    open.iter().any(|o| o.kind == kind && o.subject == subject)
}

fn pct_used(total: Option<i64>, free: Option<i64>) -> Option<f64> {
    match (total, free) {
        (Some(t), Some(f)) if t > 0 => Some((t - f) as f64 * 100.0 / t as f64),
        _ => None,
    }
}

/// Human duration for messages.
pub fn human(d: Duration) -> String {
    let m = d.num_minutes();
    if m >= 48 * 60 {
        format!("{} d", m / (24 * 60))
    } else if m >= 60 {
        format!("{} h {} min", m / 60, m % 60)
    } else {
        format!("{} min", m)
    }
}

/// Everything that holds right now. `open` is passed for hysteresis: a disk
/// at 87 % stays an alarm if it already is one.
pub async fn evaluate(
    pool: &PgPool,
    ingest: &Ingest,
    started: Instant,
    open: &[OpenAlarm],
) -> Vec<Active> {
    let mut out = Vec::new();
    let now = Utc::now();

    // Nodes: silence.
    if started.elapsed().as_secs() >= WARMUP_S {
        match store::active_nodes(pool).await {
            Ok(nodes) => {
                let seen = ingest.last_heartbeats().await;
                for n in nodes {
                    let last = seen.get(&n).copied();
                    let silent_for = match last {
                        Some(t) => now - t,
                        None => Duration::seconds(started.elapsed().as_secs() as i64),
                    };
                    if silent_for.num_seconds() >= NODE_SILENT_AFTER_S {
                        out.push(Active {
                            kind: NODE_SILENT,
                            subject: n.clone(),
                            node_id: Some(n.clone()),
                            user_id: None,
                            details: match last {
                                Some(t) => format!(
                                    "No heartbeat from {n} for {}. Last seen {}.",
                                    human(silent_for),
                                    t.format("%Y-%m-%d %H:%M UTC")
                                ),
                                None => format!(
                                    "No heartbeat from {n} since the controller started {} ago.",
                                    human(silent_for)
                                ),
                            },
                        });
                    }
                }
            }
            Err(e) => warn!("Monitoring: node list failed: {e}"),
        }
    }

    // Nodes: disk, from the latest heartbeat row.
    match store::latest_node_rows(pool).await {
        Ok(rows) => {
            for r in rows {
                // A node that stopped reporting is the silence alarm's job.
                if now - r.ts > Duration::seconds(NODE_SILENT_AFTER_S) {
                    continue;
                }
                let threshold = if is_open(open, NODE_DISK_HIGH, &r.node_id) {
                    DISK_CLOSE_PCT
                } else {
                    DISK_OPEN_PCT
                };
                let vol = pct_used(r.disk_total_mb, r.disk_free_mb);
                let root = pct_used(r.rootfs_total_mb, r.rootfs_free_mb);
                let worst = [vol, root]
                    .into_iter()
                    .flatten()
                    .fold(None, |m: Option<f64>, v| Some(m.map_or(v, |m| m.max(v))));
                if let Some(w) = worst {
                    if w >= threshold {
                        out.push(Active {
                            kind: NODE_DISK_HIGH,
                            subject: r.node_id.clone(),
                            node_id: Some(r.node_id.clone()),
                            user_id: None,
                            details: format!(
                                "Disk on {}: volumes {} used, rootfs {} used.",
                                r.node_id,
                                vol.map(|v| format!("{v:.0} %"))
                                    .unwrap_or_else(|| "n/a".into()),
                                root.map(|v| format!("{v:.0} %"))
                                    .unwrap_or_else(|| "n/a".into()),
                            ),
                        });
                    }
                }
            }
        }
        Err(e) => warn!("Monitoring: node rows failed: {e}"),
    }

    // Nodes: memory, held for the window.
    for threshold in [MEM_OPEN_PCT, MEM_CLOSE_PCT] {
        match store::memory_low_nodes(pool, MEM_WINDOW_MIN, threshold).await {
            Ok(rows) => {
                for (node, worst) in rows {
                    let already = is_open(open, NODE_MEMORY_LOW, &node);
                    let fires = if threshold == MEM_OPEN_PCT {
                        true
                    } else {
                        already
                    };
                    if fires
                        && !out
                            .iter()
                            .any(|a| a.kind == NODE_MEMORY_LOW && a.subject == node)
                    {
                        out.push(Active {
                            kind: NODE_MEMORY_LOW,
                            subject: node.clone(),
                            node_id: Some(node.clone()),
                            user_id: None,
                            details: format!(
                                "Memory on {node}: at most {worst:.1} % available over the last {MEM_WINDOW_MIN} min."
                            ),
                        });
                    }
                }
            }
            Err(e) => warn!("Monitoring: memory query failed: {e}"),
        }
    }

    // Containers: crash loops, from the state change rows.
    match store::crash_loops(pool, CRASH_LOOP_WINDOW_MIN, CRASH_LOOP_RESTARTS).await {
        Ok(rows) => {
            for (id, node, user, name, n) in rows {
                out.push(Active {
                    kind: CONTAINER_CRASH_LOOP,
                    subject: id.clone(),
                    node_id: Some(node.clone()),
                    user_id: user,
                    details: format!(
                        "{name} on {node} came back to running {n} times in {CRASH_LOOP_WINDOW_MIN} min."
                    ),
                });
            }
        }
        Err(e) => warn!("Monitoring: crash loop query failed: {e}"),
    }

    // Containers: down while wanted, and stopped for long.
    let known = ingest.known_states().await;
    let desired = store::desired_running(pool).await.unwrap_or_else(|e| {
        warn!("Monitoring: desired state query failed: {e}");
        Default::default()
    });
    let existing = store::existing_containers(pool).await.unwrap_or_else(|e| {
        warn!("Monitoring: container query failed: {e}");
        Default::default()
    });
    for (id, k) in &known {
        if k.state == "running" {
            continue;
        }
        let not_running_for = now - k.since;
        if let Some((user, name, node)) = desired.get(id) {
            if !k.auto_managed && not_running_for.num_seconds() >= DOWN_AFTER_S {
                out.push(Active {
                    kind: CONTAINER_DOWN,
                    subject: id.clone(),
                    node_id: Some(node.clone()),
                    user_id: Some(user.clone()),
                    details: format!(
                        "{name} on {node} is {} ({}) but should be running.",
                        k.state,
                        human(not_running_for)
                    ),
                });
            }
        }
        if let Some((user, name, node)) = existing.get(id) {
            if not_running_for >= Duration::days(STOPPED_LONG_DAYS) {
                out.push(Active {
                    kind: CONTAINER_STOPPED_LONG,
                    subject: id.clone(),
                    node_id: Some(node.clone()),
                    user_id: Some(user.clone()),
                    details: format!(
                        "{name} on {node} has been {} for {}; its volume and IP are still held.",
                        k.state,
                        human(not_running_for)
                    ),
                });
            }
        }
    }

    // Containers: CPU pinned for days.
    match store::cpu_pinned(pool, CPU_PINNED_HOURS, CPU_PINNED_RATIO).await {
        Ok(rows) => {
            for (id, node, user, name, worst) in rows {
                out.push(Active {
                    kind: CONTAINER_CPU_PINNED,
                    subject: id,
                    node_id: Some(node.clone()),
                    user_id: Some(user),
                    details: format!(
                        "{name} on {node} used at least {:.0} % of its CPU allocation in every hour of the last {CPU_PINNED_HOURS} h.",
                        worst * 100.0
                    ),
                });
            }
        }
        Err(e) => warn!("Monitoring: cpu pinned query failed: {e}"),
    }

    out
}

/// Title and body of the push for an alarm opening.
pub fn open_message(a: &Active) -> (String, String) {
    let title = match a.kind {
        NODE_SILENT => "Node silent",
        NODE_DISK_HIGH => "Node disk filling up",
        NODE_MEMORY_LOW => "Node low on memory",
        CONTAINER_CRASH_LOOP => "Container crash loop",
        CONTAINER_DOWN => "Container down",
        CONTAINER_STOPPED_LONG => "Container stopped for a month",
        CONTAINER_CPU_PINNED => "Container CPU pinned for days",
        other => other,
    };
    let hint = match a.kind {
        NODE_SILENT => " Check the host and `systemctl status nordkraft-agent`.",
        NODE_DISK_HIGH => " Prune images and orphan volumes, or move containers.",
        CONTAINER_CRASH_LOOP => " Read its logs; a restart policy is hiding a crash.",
        CONTAINER_DOWN => " Check its logs and the agent's journal.",
        _ => "",
    };
    (title.to_string(), format!("{}{}", a.details, hint))
}

/// Title and body of the push for an alarm closing.
pub fn close_message(o: &OpenAlarm, now: DateTime<Utc>) -> (String, String) {
    let what = match o.kind.as_str() {
        NODE_SILENT => "Node back",
        NODE_DISK_HIGH => "Node disk ok again",
        NODE_MEMORY_LOW => "Node memory ok again",
        CONTAINER_CRASH_LOOP => "Crash loop over",
        CONTAINER_DOWN => "Container running again",
        CONTAINER_STOPPED_LONG => "Long-stopped container moved",
        CONTAINER_CPU_PINNED => "Container CPU no longer pinned",
        other => other,
    };
    (
        what.to_string(),
        format!(
            "{} ({}) cleared after {}.",
            o.kind,
            o.subject,
            human(now - o.opened_at)
        ),
    )
}

/// Controller only. One pass every `every`; nothing is pushed on a pass that
/// changes nothing.
pub fn spawn(
    pool: PgPool,
    ingest: Arc<Ingest>,
    mail: MailClient,
    every: std::time::Duration,
    push: bool,
) {
    let started = Instant::now();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(every);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let open = match store::open_alarms(&pool).await {
                Ok(o) => o,
                Err(e) => {
                    warn!("Monitoring: cannot read open alarms: {e}");
                    continue;
                }
            };
            let active = evaluate(&pool, &ingest, started, &open).await;
            let (to_open, to_close) = reconcile(&open, &active);
            if to_open.is_empty() && to_close.is_empty() {
                debug!("Monitoring: {} alarm(s) open, nothing new", open.len());
                continue;
            }
            for a in to_open {
                match store::open_alarm(
                    &pool,
                    a.kind,
                    &a.subject,
                    a.node_id.as_deref(),
                    a.user_id.as_deref(),
                    &a.details,
                )
                .await
                {
                    Ok(_) => {
                        warn!("🚨 Alarm {} ({}): {}", a.kind, a.subject, a.details);
                        if push {
                            let (t, b) = open_message(a);
                            mail.notify(&t, &b).await;
                        }
                    }
                    Err(e) => warn!(
                        "Monitoring: cannot open alarm {} ({}): {e}",
                        a.kind, a.subject
                    ),
                }
            }
            let now = Utc::now();
            for o in to_close {
                match store::close_alarm(&pool, o.id).await {
                    Ok(()) => {
                        info!(
                            "✅ Alarm {} ({}) cleared after {}",
                            o.kind,
                            o.subject,
                            human(now - o.opened_at)
                        );
                        if push {
                            let (t, b) = close_message(o, now);
                            mail.notify(&t, &b).await;
                        }
                    }
                    Err(e) => warn!("Monitoring: cannot close alarm {}: {e}", o.id),
                }
            }
        }
    });
    info!(
        "🚨 Alarm evaluator started (every {}s, push {})",
        every.as_secs(),
        if push { "on" } else { "off" }
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(kind: &str, subject: &str) -> OpenAlarm {
        OpenAlarm {
            id: 1,
            kind: kind.into(),
            subject: subject.into(),
            node_id: None,
            user_id: None,
            opened_at: Utc::now() - Duration::minutes(90),
            details: None,
        }
    }

    fn active(kind: &'static str, subject: &str) -> Active {
        Active {
            kind,
            subject: subject.into(),
            node_id: None,
            user_id: None,
            details: String::new(),
        }
    }

    #[test]
    fn reconcile_opens_new_and_closes_gone() {
        let open = vec![open(NODE_SILENT, "a"), open(NODE_DISK_HIGH, "b")];
        let act = vec![active(NODE_SILENT, "a"), active(CONTAINER_DOWN, "c")];
        let (to_open, to_close) = reconcile(&open, &act);
        assert_eq!(to_open.len(), 1);
        assert_eq!(to_open[0].subject, "c");
        assert_eq!(to_close.len(), 1);
        assert_eq!(to_close[0].subject, "b");
    }

    #[test]
    fn reconcile_is_quiet_when_nothing_changed() {
        let open = vec![open(NODE_SILENT, "a")];
        let act = vec![active(NODE_SILENT, "a")];
        let (to_open, to_close) = reconcile(&open, &act);
        assert!(to_open.is_empty() && to_close.is_empty());
    }

    #[test]
    fn same_subject_different_kind_is_a_different_alarm() {
        let open = vec![open(NODE_SILENT, "a")];
        let act = vec![active(NODE_DISK_HIGH, "a")];
        let (to_open, to_close) = reconcile(&open, &act);
        assert_eq!(to_open.len(), 1);
        assert_eq!(to_close.len(), 1);
    }

    #[test]
    fn percent_used_and_human_durations() {
        assert_eq!(pct_used(Some(1000), Some(100)), Some(90.0));
        assert_eq!(pct_used(Some(0), Some(0)), None);
        assert_eq!(pct_used(None, Some(1)), None);
        assert_eq!(human(Duration::minutes(7)), "7 min");
        assert_eq!(human(Duration::minutes(130)), "2 h 10 min");
        assert_eq!(human(Duration::days(31)), "31 d");
    }

    #[test]
    fn messages_carry_ids_and_numbers_not_names() {
        let a = Active {
            kind: NODE_SILENT,
            subject: "ry-optiplex-1".into(),
            node_id: Some("ry-optiplex-1".into()),
            user_id: None,
            details: "No heartbeat from ry-optiplex-1 for 6 min.".into(),
        };
        let (t, b) = open_message(&a);
        assert_eq!(t, "Node silent");
        assert!(b.contains("6 min") && b.contains("nordkraft-agent"));
        let (t, b) = close_message(&open(NODE_SILENT, "ry-optiplex-1"), Utc::now());
        assert_eq!(t, "Node back");
        assert!(b.contains("1 h 30 min"));
    }
}
