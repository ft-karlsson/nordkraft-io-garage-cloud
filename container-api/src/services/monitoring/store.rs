//! Postgres side of the monitoring tables (setup/migration_monitoring.sql).

use chrono::{DateTime, Utc};
use sqlx::{PgPool, Row};
use std::collections::HashMap;

// ---------------------------------------------------------------------------
// Minute rows
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ContainerMinuteRow {
    pub container_id: String,
    pub ts: DateTime<Utc>,
    pub user_id: String,
    pub node_id: String,
    pub container_name: String,
    pub state: String,
    pub interval_s: f64,
    pub cpu_usec: Option<i64>,
    pub mem_bytes: Option<i64>,
    pub mem_limit_bytes: Option<i64>,
    pub pids: Option<i32>,
    pub rx_bytes: Option<i64>,
    pub tx_bytes: Option<i64>,
    pub host_mem_bytes: Option<i64>,
    pub host_cpu_usec: Option<i64>,
}

pub async fn insert_container_minutes(
    pool: &PgPool,
    rows: &[ContainerMinuteRow],
) -> sqlx::Result<()> {
    let mut tx = pool.begin().await?;
    for r in rows {
        sqlx::query(
            "INSERT INTO container_samples_minute
             (container_id, ts, user_id, node_id, container_name, state, interval_s,
              cpu_usec, mem_bytes, mem_limit_bytes, pids, rx_bytes, tx_bytes, host_mem_bytes, host_cpu_usec)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
             ON CONFLICT DO NOTHING",
        )
        .bind(&r.container_id)
        .bind(r.ts)
        .bind(&r.user_id)
        .bind(&r.node_id)
        .bind(&r.container_name)
        .bind(&r.state)
        .bind(r.interval_s)
        .bind(r.cpu_usec)
        .bind(r.mem_bytes)
        .bind(r.mem_limit_bytes)
        .bind(r.pids)
        .bind(r.rx_bytes)
        .bind(r.tx_bytes)
        .bind(r.host_mem_bytes)
        .bind(r.host_cpu_usec)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

#[derive(Debug, Clone, Default)]
pub struct NodeMinuteRow {
    pub node_id: String,
    pub ts: DateTime<Utc>,
    pub load_1: Option<f64>,
    pub load_5: Option<f64>,
    pub load_15: Option<f64>,
    pub mem_total_mb: Option<i64>,
    pub mem_available_mb: Option<i64>,
    pub disk_total_mb: Option<i64>,
    pub disk_free_mb: Option<i64>,
    pub rootfs_total_mb: Option<i64>,
    pub rootfs_free_mb: Option<i64>,
    pub uplink_rx_bytes: Option<i64>,
    pub uplink_tx_bytes: Option<i64>,
    pub containers_running: Option<i32>,
    pub containers_total: Option<i32>,
    pub agent_version: Option<String>,
    pub containerd_ok: Option<bool>,
}

/// The latest heartbeat of the minute wins.
pub async fn upsert_node_minute(pool: &PgPool, r: &NodeMinuteRow) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO node_samples_minute
         (node_id, ts, load_1, load_5, load_15, mem_total_mb, mem_available_mb,
          disk_total_mb, disk_free_mb, rootfs_total_mb, rootfs_free_mb,
          uplink_rx_bytes, uplink_tx_bytes, containers_running, containers_total,
          agent_version, containerd_ok)
         VALUES ($1, date_trunc('minute', $2::timestamptz), $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17)
         ON CONFLICT (node_id, ts) DO UPDATE SET
            load_1 = EXCLUDED.load_1, load_5 = EXCLUDED.load_5, load_15 = EXCLUDED.load_15,
            mem_total_mb = EXCLUDED.mem_total_mb, mem_available_mb = EXCLUDED.mem_available_mb,
            disk_total_mb = EXCLUDED.disk_total_mb, disk_free_mb = EXCLUDED.disk_free_mb,
            rootfs_total_mb = EXCLUDED.rootfs_total_mb, rootfs_free_mb = EXCLUDED.rootfs_free_mb,
            uplink_rx_bytes = EXCLUDED.uplink_rx_bytes, uplink_tx_bytes = EXCLUDED.uplink_tx_bytes,
            containers_running = EXCLUDED.containers_running, containers_total = EXCLUDED.containers_total,
            agent_version = EXCLUDED.agent_version, containerd_ok = EXCLUDED.containerd_ok",
    )
    .bind(&r.node_id)
    .bind(r.ts)
    .bind(r.load_1)
    .bind(r.load_5)
    .bind(r.load_15)
    .bind(r.mem_total_mb)
    .bind(r.mem_available_mb)
    .bind(r.disk_total_mb)
    .bind(r.disk_free_mb)
    .bind(r.rootfs_total_mb)
    .bind(r.rootfs_free_mb)
    .bind(r.uplink_rx_bytes)
    .bind(r.uplink_tx_bytes)
    .bind(r.containers_running)
    .bind(r.containers_total)
    .bind(&r.agent_version)
    .bind(r.containerd_ok)
    .execute(pool)
    .await?;
    Ok(())
}

/// The newest row per node.
pub async fn latest_node_rows(pool: &PgPool) -> sqlx::Result<Vec<NodeMinuteRow>> {
    let rows = sqlx::query(
        "SELECT DISTINCT ON (node_id) * FROM node_samples_minute
         ORDER BY node_id, ts DESC",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| NodeMinuteRow {
            node_id: r.get("node_id"),
            ts: r.get("ts"),
            load_1: r.get("load_1"),
            load_5: r.get("load_5"),
            load_15: r.get("load_15"),
            mem_total_mb: r.get("mem_total_mb"),
            mem_available_mb: r.get("mem_available_mb"),
            disk_total_mb: r.get("disk_total_mb"),
            disk_free_mb: r.get("disk_free_mb"),
            rootfs_total_mb: r.get("rootfs_total_mb"),
            rootfs_free_mb: r.get("rootfs_free_mb"),
            uplink_rx_bytes: r.get("uplink_rx_bytes"),
            uplink_tx_bytes: r.get("uplink_tx_bytes"),
            containers_running: r.get("containers_running"),
            containers_total: r.get("containers_total"),
            agent_version: r.get("agent_version"),
            containerd_ok: r.get("containerd_ok"),
        })
        .collect())
}

/// Nodes whose available memory stayed under `pct` percent of total for
/// every heartbeat of the last `minutes` (and had at least 4 of them).
pub async fn memory_low_nodes(
    pool: &PgPool,
    minutes: i64,
    pct: f64,
) -> sqlx::Result<Vec<(String, f64)>> {
    let rows = sqlx::query(
        "SELECT node_id, max(mem_available_mb * 100.0 / nullif(mem_total_mb, 0)) AS worst
         FROM node_samples_minute
         WHERE ts > now() - make_interval(mins => $1::int) AND mem_total_mb IS NOT NULL
         GROUP BY node_id
         HAVING count(*) >= 4 AND max(mem_available_mb * 100.0 / nullif(mem_total_mb, 0)) < $2",
    )
    .bind(minutes as i32)
    .bind(pct)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            (
                r.get("node_id"),
                r.get::<Option<f64>, _>("worst").unwrap_or(0.0),
            )
        })
        .collect())
}

// ---------------------------------------------------------------------------
// State changes
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct StateChange {
    pub container_id: String,
    pub user_id: Option<String>,
    pub node_id: String,
    pub container_name: String,
    pub ts: DateTime<Utc>,
    pub from_state: Option<String>,
    pub to_state: String,
    pub exit_code: Option<i32>,
    pub pid: Option<i32>,
}

pub async fn insert_state_change(pool: &PgPool, c: &StateChange) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO container_state_changes
         (container_id, user_id, node_id, container_name, ts, from_state, to_state, exit_code, pid)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(&c.container_id)
    .bind(&c.user_id)
    .bind(&c.node_id)
    .bind(&c.container_name)
    .bind(c.ts)
    .bind(&c.from_state)
    .bind(&c.to_state)
    .bind(c.exit_code)
    .bind(c.pid)
    .execute(pool)
    .await?;
    Ok(())
}

/// What the controller last recorded per container: (state, pid, when).
pub async fn last_states(
    pool: &PgPool,
) -> sqlx::Result<HashMap<String, (String, Option<i32>, DateTime<Utc>)>> {
    let rows = sqlx::query(
        "SELECT DISTINCT ON (container_id) container_id, to_state, pid, ts
         FROM container_state_changes ORDER BY container_id, ts DESC",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            (
                r.get("container_id"),
                (r.get("to_state"), r.get("pid"), r.get("ts")),
            )
        })
        .collect())
}

/// Containers that came (back) to running at least `min_restarts` times in
/// the last `minutes`, not counting the first time the controller saw them.
pub async fn crash_loops(
    pool: &PgPool,
    minutes: i64,
    min_restarts: i64,
) -> sqlx::Result<Vec<(String, String, Option<String>, String, i64)>> {
    let rows = sqlx::query(
        "SELECT container_id, max(node_id) AS node_id, max(user_id) AS user_id,
                max(container_name) AS name, count(*) AS n
         FROM container_state_changes
         WHERE ts > now() - make_interval(mins => $1::int)
           AND to_state = 'running' AND from_state IS NOT NULL
         GROUP BY container_id HAVING count(*) >= $2",
    )
    .bind(minutes as i32)
    .bind(min_restarts)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            (
                r.get("container_id"),
                r.get("node_id"),
                r.get("user_id"),
                r.get("name"),
                r.get("n"),
            )
        })
        .collect())
}

/// Containers the database says should be running: id → (user_id, name, node_id).
pub async fn desired_running(
    pool: &PgPool,
) -> sqlx::Result<HashMap<String, (String, String, String)>> {
    let rows = sqlx::query(
        "SELECT container_id, user_id, container_name, node_id FROM containers WHERE status = 'running'",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            (
                r.get("container_id"),
                (r.get("user_id"), r.get("container_name"), r.get("node_id")),
            )
        })
        .collect())
}

/// Every container the database still has (not deleted): id → (user_id, name, node_id).
pub async fn existing_containers(
    pool: &PgPool,
) -> sqlx::Result<HashMap<String, (String, String, String)>> {
    let rows = sqlx::query(
        "SELECT container_id, user_id, container_name, node_id FROM containers WHERE status <> 'deleted'",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            (
                r.get("container_id"),
                (r.get("user_id"), r.get("container_name"), r.get("node_id")),
            )
        })
        .collect())
}

/// Containers whose guest CPU was at or above `ratio` of their allocation in
/// every one of the last `hours` complete hours.
pub async fn cpu_pinned(
    pool: &PgPool,
    hours: i64,
    ratio: f64,
) -> sqlx::Result<Vec<(String, String, String, String, f64)>> {
    let rows = sqlx::query(
        "SELECT container_id, max(node_id) AS node_id, max(user_id) AS user_id,
                max(container_name) AS name,
                min(cpu_avg_cores / nullif(vcpu_alloc, 0)) AS worst
         FROM container_samples_hourly
         WHERE hour >= date_trunc('hour', now()) - make_interval(hours => $1::int)
           AND hour < date_trunc('hour', now())
           AND vcpu_alloc IS NOT NULL AND cpu_avg_cores IS NOT NULL
         GROUP BY container_id
         HAVING count(*) >= $1 AND min(cpu_avg_cores / nullif(vcpu_alloc, 0)) >= $2",
    )
    .bind(hours as i32)
    .bind(ratio)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            (
                r.get("container_id"),
                r.get("node_id"),
                r.get("user_id"),
                r.get("name"),
                r.get::<Option<f64>, _>("worst").unwrap_or(0.0),
            )
        })
        .collect())
}

pub async fn active_nodes(pool: &PgPool) -> sqlx::Result<Vec<String>> {
    let rows = sqlx::query("SELECT node_id FROM nodes WHERE status = 'active' ORDER BY node_id")
        .fetch_all(pool)
        .await?;
    Ok(rows.iter().map(|r| r.get("node_id")).collect())
}

// ---------------------------------------------------------------------------
// Rollup and prune
// ---------------------------------------------------------------------------

/// Rebuild the hourly rows for the last 26 hours (the current hour included,
/// so it is overwritten as it fills), then prune minute rows after 7 days.
/// Returns (container hour rows written, minute rows pruned).
pub async fn rollup_and_prune(pool: &PgPool) -> sqlx::Result<(u64, u64)> {
    let hours = sqlx::query(
        "INSERT INTO container_samples_hourly
            (container_id, hour, user_id, node_id, container_name, samples, running_minutes,
             cpu_usec, cpu_avg_cores, mem_avg_bytes, mem_max_bytes, mem_limit_bytes, pids_max,
             rx_bytes, tx_bytes, host_mem_avg_bytes, host_cpu_usec,
             vcpu_alloc, mem_alloc_mb, volume_alloc_mb)
         SELECT m.container_id, date_trunc('hour', m.ts), m.user_id, m.node_id,
                max(m.container_name), count(*),
                count(*) FILTER (WHERE m.state = 'running'),
                coalesce(sum(m.cpu_usec), 0),
                sum(m.cpu_usec) / 1e6 / nullif(sum(m.interval_s) FILTER (WHERE m.cpu_usec IS NOT NULL), 0),
                avg(m.mem_bytes), max(m.mem_bytes), max(m.mem_limit_bytes), max(m.pids),
                coalesce(sum(m.rx_bytes), 0), coalesce(sum(m.tx_bytes), 0),
                avg(m.host_mem_bytes), coalesce(sum(m.host_cpu_usec), 0),
                max(c.cpu_limit), max(c.memory_limit_mb), max(c.volume_size_mb)
         FROM container_samples_minute m
         LEFT JOIN containers c ON c.container_id = m.container_id
         WHERE m.ts >= now() - interval '26 hours'
         GROUP BY m.container_id, date_trunc('hour', m.ts), m.user_id, m.node_id
         ON CONFLICT (container_id, hour) DO UPDATE SET
            container_name = EXCLUDED.container_name, samples = EXCLUDED.samples,
            running_minutes = EXCLUDED.running_minutes, cpu_usec = EXCLUDED.cpu_usec,
            cpu_avg_cores = EXCLUDED.cpu_avg_cores, mem_avg_bytes = EXCLUDED.mem_avg_bytes,
            mem_max_bytes = EXCLUDED.mem_max_bytes, mem_limit_bytes = EXCLUDED.mem_limit_bytes,
            pids_max = EXCLUDED.pids_max, rx_bytes = EXCLUDED.rx_bytes, tx_bytes = EXCLUDED.tx_bytes,
            host_mem_avg_bytes = EXCLUDED.host_mem_avg_bytes, host_cpu_usec = EXCLUDED.host_cpu_usec,
            vcpu_alloc = coalesce(EXCLUDED.vcpu_alloc, container_samples_hourly.vcpu_alloc),
            mem_alloc_mb = coalesce(EXCLUDED.mem_alloc_mb, container_samples_hourly.mem_alloc_mb),
            volume_alloc_mb = coalesce(EXCLUDED.volume_alloc_mb, container_samples_hourly.volume_alloc_mb)",
    )
    .execute(pool)
    .await?
    .rows_affected();

    sqlx::query(
        "INSERT INTO node_samples_hourly
            (node_id, hour, samples, load_1_avg, load_1_max, mem_available_min_mb,
             disk_free_min_mb, rootfs_free_min_mb, uplink_rx_bytes, uplink_tx_bytes, containers_running_avg)
         SELECT node_id, date_trunc('hour', ts), count(*), avg(load_1), max(load_1),
                min(mem_available_mb), min(disk_free_mb), min(rootfs_free_mb),
                -- uplink counters are cumulative: the hour's traffic is last minus first,
                -- unless the counter reset, then what we can see
                greatest(max(uplink_rx_bytes) - min(uplink_rx_bytes), 0),
                greatest(max(uplink_tx_bytes) - min(uplink_tx_bytes), 0),
                avg(containers_running)
         FROM node_samples_minute
         WHERE ts >= now() - interval '26 hours'
         GROUP BY node_id, date_trunc('hour', ts)
         ON CONFLICT (node_id, hour) DO UPDATE SET
            samples = EXCLUDED.samples, load_1_avg = EXCLUDED.load_1_avg, load_1_max = EXCLUDED.load_1_max,
            mem_available_min_mb = EXCLUDED.mem_available_min_mb, disk_free_min_mb = EXCLUDED.disk_free_min_mb,
            rootfs_free_min_mb = EXCLUDED.rootfs_free_min_mb, uplink_rx_bytes = EXCLUDED.uplink_rx_bytes,
            uplink_tx_bytes = EXCLUDED.uplink_tx_bytes, containers_running_avg = EXCLUDED.containers_running_avg",
    )
    .execute(pool)
    .await?;

    let pruned =
        sqlx::query("DELETE FROM container_samples_minute WHERE ts < now() - interval '7 days'")
            .execute(pool)
            .await?
            .rows_affected();
    sqlx::query("DELETE FROM node_samples_minute WHERE ts < now() - interval '7 days'")
        .execute(pool)
        .await?;
    Ok((hours, pruned))
}

// ---------------------------------------------------------------------------
// Alarms
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenAlarm {
    pub id: i64,
    pub kind: String,
    pub subject: String,
    pub node_id: Option<String>,
    pub user_id: Option<String>,
    pub opened_at: DateTime<Utc>,
    pub details: Option<String>,
}

pub async fn open_alarms(pool: &PgPool) -> sqlx::Result<Vec<OpenAlarm>> {
    let rows = sqlx::query(
        "SELECT id, kind, subject, node_id, user_id, opened_at, details
         FROM alarms WHERE closed_at IS NULL ORDER BY opened_at",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| OpenAlarm {
            id: r.get("id"),
            kind: r.get("kind"),
            subject: r.get("subject"),
            node_id: r.get("node_id"),
            user_id: r.get("user_id"),
            opened_at: r.get("opened_at"),
            details: r.get("details"),
        })
        .collect())
}

pub async fn open_alarm(
    pool: &PgPool,
    kind: &str,
    subject: &str,
    node_id: Option<&str>,
    user_id: Option<&str>,
    details: &str,
) -> sqlx::Result<i64> {
    sqlx::query_scalar(
        "INSERT INTO alarms (kind, subject, node_id, user_id, details)
         VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (kind, subject) WHERE closed_at IS NULL DO UPDATE SET details = EXCLUDED.details
         RETURNING id",
    )
    .bind(kind)
    .bind(subject)
    .bind(node_id)
    .bind(user_id)
    .bind(details)
    .fetch_one(pool)
    .await
}

pub async fn close_alarm(pool: &PgPool, id: i64) -> sqlx::Result<()> {
    sqlx::query("UPDATE alarms SET closed_at = now() WHERE id = $1 AND closed_at IS NULL")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn count_open_alarms(pool: &PgPool) -> sqlx::Result<i64> {
    sqlx::query_scalar("SELECT count(*) FROM alarms WHERE closed_at IS NULL")
        .fetch_one(pool)
        .await
}
