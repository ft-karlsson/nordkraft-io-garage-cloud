// src/services/expose_reconciler.rs
//
// Keeps the edge equal to the `exposures` table. Runs on the controller.
//
// Every pass, per exposure:
//   expired                      → close it, delete the row
//   status 'removing'            → finish closing it, delete the row
//   container gone               → close it, delete the row
//   container stopped/failed     → close the port, keep the reservation ('disabled')
//   container running and
//     pending / disabled / error → open it
//     container address changed  → re-point it
//
// Every `verify_interval_seconds`, with one inventory of the edge:
//   an active exposure whose objects are incomplete → `ensure` again
//     (this is what repairs things after a pfSense config restore)
//   edge objects named nk_exp_<id> with no row      → removed
//
// DESIGN RULES
// - The database is the desired state. Nothing is learned from the edge
//   except "does it still match".
// - Closing always wins over opening. A port that cannot be closed keeps its
//   row (status 'removing') so it stays visible and is retried.
// - Sequential, like the domain reconciler: the pfSense API is slow and its
//   config is one file.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use sqlx::PgPool;
use tokio::sync::Mutex;
use tracing::{error, info, warn};

use crate::services::expose::{object_name, spec_for, teardown_edge, ExposeConfig};
use crate::services::expose_backend::{EdgeInventory, PublicPortBackend};
use crate::services::pfsense_client::PfSenseClientTrait;
use crate::storage::{self, ExposureDb};

type ReconcileError = Box<dyn std::error::Error + Send + Sync>;

/// A 'pending' row this young belongs to a request that is still creating
/// it; the reconciler leaves it alone.
const PENDING_GRACE_SECONDS: i64 = 120;

pub struct ExposeReconciler {
    pool: PgPool,
    backend: Arc<dyn PublicPortBackend>,
    pfsense: Arc<dyn PfSenseClientTrait>,
    cfg: ExposeConfig,
    last_verify: Mutex<Option<Instant>>,
}

/// What one pass did (returned for tests and the log line).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct PassReport {
    pub opened: Vec<i64>,
    pub closed: Vec<i64>,
    pub disabled: Vec<i64>,
    pub orphans_removed: Vec<i64>,
    pub failed: Vec<i64>,
}

impl PassReport {
    fn is_quiet(&self) -> bool {
        self == &PassReport::default()
    }
}

impl ExposeReconciler {
    pub fn new(
        pool: PgPool,
        backend: Arc<dyn PublicPortBackend>,
        pfsense: Arc<dyn PfSenseClientTrait>,
        cfg: ExposeConfig,
    ) -> Self {
        Self {
            pool,
            backend,
            pfsense,
            cfg,
            last_verify: Mutex::new(None),
        }
    }

    pub fn start(self: Arc<Self>) {
        let interval = self.cfg.reconcile_interval_seconds;
        info!(
            "🔌 Expose reconciler started (interval {}s, verify every {}s, edge: {})",
            interval,
            self.cfg.verify_interval_seconds,
            self.backend.kind()
        );
        tokio::spawn(async move {
            loop {
                match self.pass(false).await {
                    Ok(report) if !report.is_quiet() => info!("🔌 Expose pass: {:?}", report),
                    Ok(_) => {}
                    Err(e) => error!("Expose reconciler pass failed: {}", e),
                }
                tokio::time::sleep(Duration::from_secs(interval)).await;
            }
        });
    }

    async fn verify_due(&self) -> bool {
        let mut last = self.last_verify.lock().await;
        let due = last
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(self.cfg.verify_interval_seconds));
        if due {
            *last = Some(Instant::now());
        }
        due
    }

    /// One pass. `force_verify` takes the edge inventory regardless of the
    /// verify interval (tests, and the first pass after start).
    pub async fn pass(&self, force_verify: bool) -> Result<PassReport, ReconcileError> {
        let mut report = PassReport::default();
        let rows = storage::list_all_exposures(&self.pool).await?;

        let inventory: Option<EdgeInventory> = if force_verify || self.verify_due().await {
            match self.backend.inventory().await {
                Ok(inv) => Some(inv),
                Err(e) => {
                    // Without an inventory nothing is assumed missing or
                    // orphaned; the row-driven part below still runs.
                    warn!("Expose reconciler: edge inventory failed: {}", e);
                    None
                }
            }
        } else {
            None
        };

        let known: BTreeSet<i64> = rows.iter().map(|e| e.id).collect();
        let now = chrono::Utc::now();

        for e in rows {
            // 1. Things that close.
            if e.status == "removing" {
                self.close(&e, "removal finished", &mut report).await;
                continue;
            }
            if e.expires_at.is_some_and(|t| t <= now) {
                self.close(&e, "expired", &mut report).await;
                continue;
            }
            let target =
                match storage::get_expose_target(&self.pool, &e.container_name, &e.user_id).await {
                    Ok(Some(t)) => t,
                    Ok(None) => {
                        self.close(&e, "container removed", &mut report).await;
                        continue;
                    }
                    Err(err) => {
                        warn!("{}: container lookup failed: {}", object_name(e.id), err);
                        continue;
                    }
                };

            if matches!(target.status.as_str(), "stopped" | "failed" | "error") {
                if e.status != "disabled" {
                    self.disable(&e, &target.status, &mut report).await;
                }
                continue;
            }
            // 'created' / 'deploying' (an upgrade in flight): leave as is.
            if target.status != "running" {
                continue;
            }
            let Some(ip) = target.internal_ip.clone() else {
                continue;
            };

            // 2. Things that open or repair.
            let young_pending =
                e.status == "pending" && (now - e.created_at).num_seconds() < PENDING_GRACE_SECONDS;
            if young_pending {
                continue;
            }
            let moved = e.target_ip.as_deref() != Some(ip.as_str());
            let spec = spec_for(&e, &ip, target.node_lan_ip.clone());
            let incomplete = inventory.as_ref().is_some_and(|inv| {
                !inv.objects
                    .get(&e.id)
                    .is_some_and(|o| o.satisfies(&spec, inv.sni_frontend_present))
            });
            if e.status == "active" && !moved && !incomplete {
                continue;
            }

            if moved {
                self.drop_old_route(&e).await;
            }
            match self.backend.ensure(&spec).await {
                Ok(()) => {
                    let _ = storage::set_exposure_target_ip(&self.pool, e.id, &ip).await;
                    let _ = storage::set_exposure_status(&self.pool, e.id, "active", None).await;
                    if e.status != "active" || moved {
                        storage::record_expose_event(
                            &self.pool,
                            &e.user_id,
                            &e.container_name,
                            &format!(
                                "Public port for {}:{} is open{}",
                                e.container_name,
                                e.target_port,
                                if moved {
                                    " (re-pointed at the container's new address)"
                                } else {
                                    ""
                                }
                            ),
                            true,
                        )
                        .await;
                    }
                    report.opened.push(e.id);
                }
                Err(err) => {
                    warn!("{}: could not be opened: {}", object_name(e.id), err);
                    let _ = storage::set_exposure_status(
                        &self.pool,
                        e.id,
                        "error",
                        Some(&err.to_string()),
                    )
                    .await;
                    report.failed.push(e.id);
                }
            }
        }

        // 3. Edge objects nobody owns.
        if let Some(inv) = inventory {
            for id in inv.objects.keys().copied() {
                if known.contains(&id) {
                    continue;
                }
                // Re-check: a row may have been written since the list above.
                match storage::get_exposure_by_id(&self.pool, id).await {
                    Ok(None) => {}
                    _ => continue,
                }
                warn!(
                    "🧹 {} exists on the edge but has no row: removing",
                    object_name(id)
                );
                match self.backend.remove(id).await {
                    Ok(w) if w.is_empty() => report.orphans_removed.push(id),
                    Ok(w) => warn!("{}: orphan cleanup incomplete: {:?}", object_name(id), w),
                    Err(err) => warn!("{}: orphan cleanup failed: {}", object_name(id), err),
                }
            }
        }

        Ok(report)
    }

    /// Close the port and delete the row. If the edge cannot be cleaned the
    /// row stays as 'removing' and the next pass tries again.
    async fn close(&self, e: &ExposureDb, reason: &str, report: &mut PassReport) {
        let warnings = teardown_edge(&self.pool, &self.backend, &self.pfsense, e).await;
        if !warnings.is_empty() {
            let _ = storage::set_exposure_status(
                &self.pool,
                e.id,
                "removing",
                Some(&warnings.join("; ")),
            )
            .await;
            report.failed.push(e.id);
            return;
        }
        if let Err(err) = storage::delete_exposure(&self.pool, e.id).await {
            warn!("{}: row not deleted: {}", object_name(e.id), err);
            report.failed.push(e.id);
            return;
        }
        info!("🔒 {} closed ({})", object_name(e.id), reason);
        storage::record_expose_event(
            &self.pool,
            &e.user_id,
            &e.container_name,
            &format!(
                "Public port for {}:{} closed: {}",
                e.container_name, e.target_port, reason
            ),
            true,
        )
        .await;
        report.closed.push(e.id);
    }

    /// The container is not running: close the port, keep the reservation.
    async fn disable(&self, e: &ExposureDb, container_status: &str, report: &mut PassReport) {
        let warnings = match self.backend.remove(e.id).await {
            Ok(w) => w,
            Err(err) => vec![err.to_string()],
        };
        if !warnings.is_empty() {
            let _ =
                storage::set_exposure_status(&self.pool, e.id, "error", Some(&warnings.join("; ")))
                    .await;
            report.failed.push(e.id);
            return;
        }
        let _ = storage::set_exposure_status(&self.pool, e.id, "disabled", None).await;
        storage::record_expose_event(
            &self.pool,
            &e.user_id,
            &e.container_name,
            &format!(
                "Public port for {}:{} closed while the container is {} (address is kept)",
                e.container_name, e.target_port, container_status
            ),
            true,
        )
        .await;
        report.disabled.push(e.id);
    }

    /// The container got a new address: the /32 route for the old one goes,
    /// unless something else still uses it.
    async fn drop_old_route(&self, e: &ExposureDb) {
        let Some(old) = e.target_ip.as_deref().filter(|ip| !ip.contains(':')) else {
            return;
        };
        if let Ok(false) = storage::ip_still_routed_excluding_exposure(&self.pool, old, e.id).await
        {
            if let Err(err) = self
                .pfsense
                .remove_static_route_by_destination(&format!("{}/32", old))
                .await
            {
                warn!(
                    "{}: old route {} not removed: {}",
                    object_name(e.id),
                    old,
                    err
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::expose_backend::{ExposureSpec, SimulatedExposeBackend};
    use crate::services::pfsense_client::DummyPfSenseClient;
    use crate::storage::NewExposure;

    // Live DB test: needs a scratch Postgres database (the schema is applied
    // by the test). Never point it at a real database.
    //   EXPOSE_TEST_DATABASE_URL=postgres://... cargo test live_expose -- --ignored
    #[tokio::test]
    #[ignore]
    async fn live_expose_reconciler_converges() {
        let url = std::env::var("EXPOSE_TEST_DATABASE_URL").expect("EXPOSE_TEST_DATABASE_URL");
        let pool = sqlx::PgPool::connect(&url).await.unwrap();
        crate::bootstrap::ensure_schema(&pool).await.unwrap();
        crate::bootstrap::ensure_migrations(&pool).await.unwrap();

        for sql in [
            "DELETE FROM exposures WHERE user_id IN ('rec-a', 'rec-b')",
            "DELETE FROM containers WHERE user_id IN ('rec-a', 'rec-b')",
            "DELETE FROM users WHERE id IN ('rec-a', 'rec-b')",
            "INSERT INTO plans (id, name, display_name, cpu, memory, storage, price)
                VALUES ('rec-plan', 'rec-plan', 'p', '1', '1', '1', '0') ON CONFLICT (id) DO NOTHING",
            "INSERT INTO garages (garage_id, name, location, vpn_endpoint, container_subnet_base)
                VALUES ('rec-g', 'g', 'g', 'x', '172.21.0.0/16') ON CONFLICT (garage_id) DO NOTHING",
            "INSERT INTO nodes (node_id, name, location, ip_range, garage_id)
                VALUES ('rec-n', 'n', 'g', '10.0.0.0/24', 'rec-g') ON CONFLICT (node_id) DO NOTHING",
            "INSERT INTO users (id, email, full_name, address, wireguard_public_key, client_ip, plan_id)
                VALUES ('rec-a', 'a@rec.test', 'A', 'x', 'rec-key-a', '127.0.0.1', 'rec-plan'),
                       ('rec-b', 'b@rec.test', 'B', 'x', 'rec-key-b', '127.0.0.1', 'rec-plan')",
            "INSERT INTO containers (container_id, user_id, node_id, container_name, image, internal_ip, status)
                VALUES ('rec-a-pg', 'rec-a', 'rec-n', 'pg', 'i', '172.21.7.10', 'running'),
                       ('rec-a-old', 'rec-a', 'rec-n', 'old', 'i', '172.21.7.11', 'deleted'),
                       ('rec-a-off', 'rec-a', 'rec-n', 'off', 'i', '172.21.7.12', 'stopped'),
                       ('rec-b-pg', 'rec-b', 'rec-n', 'pg', 'i', '172.21.8.10', 'running')",
        ] {
            sqlx::query(sql).execute(&pool).await.unwrap();
        }

        let allow = vec!["8.8.8.8/32".to_string()];
        let new =
            |user: &'static str, name: &'static str, port: i32, ip: &'static str| NewExposure {
                user_id: user,
                container_name: name,
                target_port: port,
                hostname: None,
                allow_cidrs: &allow,
                is_public: false,
                expires_at: None,
                target_ip: ip,
                created_from: "172.20.0.7",
                port_range: (20000, 20999),
            };
        let a_pg = storage::insert_exposure(&pool, &new("rec-a", "pg", 5432, "172.21.7.10"))
            .await
            .unwrap();
        let a_old = storage::insert_exposure(&pool, &new("rec-a", "old", 5432, "172.21.7.11"))
            .await
            .unwrap();
        let a_off = storage::insert_exposure(&pool, &new("rec-a", "off", 5432, "172.21.7.12"))
            .await
            .unwrap();
        let a_exp = storage::insert_exposure(&pool, &new("rec-a", "pg", 6000, "172.21.7.10"))
            .await
            .unwrap();
        let b_pg = storage::insert_exposure(&pool, &new("rec-b", "pg", 5432, "172.21.8.10"))
            .await
            .unwrap();
        // Same container name, two tenants: two rows, two different ports.
        assert_ne!(a_pg.public_port, b_pg.public_port);

        // Make them old enough to be the reconciler's business; one expired;
        // the stopped one was open before.
        sqlx::query("UPDATE exposures SET created_at = now() - interval '10 minutes' WHERE user_id IN ('rec-a','rec-b')")
            .execute(&pool).await.unwrap();
        sqlx::query("UPDATE exposures SET expires_at = now() - interval '1 minute' WHERE id = $1")
            .bind(a_exp.id)
            .execute(&pool)
            .await
            .unwrap();
        storage::set_exposure_status(&pool, a_off.id, "active", None)
            .await
            .unwrap();

        let backend = Arc::new(SimulatedExposeBackend::new());
        // On the edge already: the stopped container's port, and an orphan
        // that no row knows about.
        let orphan_id = 9_000_000_000_i64;
        for (id, ip) in [(a_off.id, "172.21.7.12"), (orphan_id, "172.21.9.9")] {
            backend
                .ensure(&ExposureSpec {
                    id,
                    sni_hostname: None,
                    public_port: Some(20999),
                    target_ip: ip.into(),
                    target_port: 5432,
                    node_lan_ip: None,
                    allow: allow.clone(),
                    label: "x".into(),
                })
                .await
                .unwrap();
        }

        let rec = ExposeReconciler::new(
            pool.clone(),
            backend.clone() as Arc<dyn PublicPortBackend>,
            Arc::new(DummyPfSenseClient::new()),
            ExposeConfig::from_env(true),
        );
        let mut report = rec.pass(true).await.unwrap();
        report.opened.retain(|id| [a_pg.id, b_pg.id].contains(id));
        report.opened.sort();
        report.closed.sort();
        let mut want_closed = vec![a_old.id, a_exp.id];
        want_closed.sort();
        assert_eq!(report.opened, vec![a_pg.id, b_pg.id]);
        assert_eq!(report.closed, want_closed);
        assert_eq!(report.disabled, vec![a_off.id]);
        assert_eq!(report.orphans_removed, vec![orphan_id]);

        let status = |id: i64| {
            let pool = pool.clone();
            async move {
                storage::get_exposure_by_id(&pool, id)
                    .await
                    .unwrap()
                    .map(|e| e.status)
            }
        };
        assert_eq!(status(a_pg.id).await.as_deref(), Some("active"));
        assert_eq!(status(b_pg.id).await.as_deref(), Some("active"));
        assert_eq!(status(a_off.id).await.as_deref(), Some("disabled"));
        assert_eq!(status(a_old.id).await, None);
        assert_eq!(status(a_exp.id).await, None);

        // The edge holds exactly the two open ones.
        let inv = backend.inventory().await.unwrap();
        let mut on_edge: Vec<i64> = inv.objects.keys().copied().collect();
        on_edge.sort();
        let mut want = vec![a_pg.id, b_pg.id];
        want.sort();
        assert_eq!(on_edge, want);

        // A second pass has nothing to do.
        let again = rec.pass(true).await.unwrap();
        assert!(again.opened.is_empty() && again.closed.is_empty() && again.failed.is_empty());

        // The edge loses an object (firewall restore): verify puts it back.
        backend.remove(a_pg.id).await.unwrap();
        let repaired = rec.pass(true).await.unwrap();
        assert_eq!(repaired.opened, vec![a_pg.id]);

        // Deleting tenant A's rows never touches tenant B's.
        sqlx::query("DELETE FROM exposures WHERE user_id = 'rec-a'")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(status(b_pg.id).await.as_deref(), Some("active"));
        sqlx::query("DELETE FROM exposures WHERE user_id = 'rec-b'")
            .execute(&pool)
            .await
            .unwrap();
        let cleanup = rec.pass(true).await.unwrap();
        let mut removed = cleanup.orphans_removed.clone();
        removed.sort();
        assert_eq!(removed, want);
    }
}
