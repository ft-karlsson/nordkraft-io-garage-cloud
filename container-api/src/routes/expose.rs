// src/routes/expose.rs
//
// Public TCP ports: `nordkraft expose`.
//
// Makes one port of one container reachable from the internet for protocols
// that are not HTTP(S) — a database, a broker, a TLS endpoint with the
// tenant's own certificate. Rules live in services/expose.rs, the edge in
// services/expose_backend.rs, convergence in services/expose_reconciler.rs.
//
// Endpoints (all WireGuard-authenticated):
//   POST   /api/expose                      — open a port (allowlist required)
//   GET    /api/expose                      — all of the user's exposures
//   GET    /api/expose/<container>          — one container's exposures
//   PATCH  /api/expose/<container>/<port>   — change who may connect
//   DELETE /api/expose/<container>?<port>   — close one port, or all of them
//
// Unlike custom domains, opening runs inline: there is no DNS or ACME to wait
// for, and the caller wants "it is open" or "it is not". The reconciler is
// the safety net, not the mechanism.

use crate::guards::AuthenticatedUser;
use crate::services::dns_verifier::DnsVerifierTrait;
use crate::services::domain_validation::{
    challenge_record_name, challenge_record_value, normalize_and_validate,
};
use crate::services::expose::{
    confirmation_warnings, hostname_token, normalize_allowlist, object_name, public_address,
    sanitize_label, spec_for, teardown_edge, ttl_bounds_ok, validate_label, ExposeConfig, Family,
};
use crate::services::expose_backend::PublicPortBackend;
use crate::services::pfsense_client::PfSenseClientTrait;
use crate::storage::{self, ExposureDb, NewExposure};

use rocket::serde::json::Json;
use rocket::serde::Deserialize;
use rocket::State;
use std::sync::Arc;
use tracing::{info, warn};

// ============= REQUEST TYPES =============

#[derive(Debug, Deserialize)]
pub struct ExposeRequest {
    /// Container name (or id)
    pub container: String,
    /// The port inside the container
    pub port: u16,
    /// true = SNI mode: TLS passthrough on the shared port, routed by hostname
    #[serde(default)]
    pub sni: bool,
    /// SNI mode: the label in `<name>.<expose domain>` (default: generated)
    pub name: Option<String>,
    /// SNI mode: a hostname of the tenant's own (needs a DNS proof)
    pub hostname: Option<String>,
    /// Source addresses / CIDRs that may connect. Required unless `public`.
    #[serde(default)]
    pub allow: Vec<String>,
    /// Open to every source address. Never implied.
    #[serde(default)]
    pub public: bool,
    /// Close automatically after this many seconds
    pub ttl_seconds: Option<i64>,
    /// The caller has seen and accepted the warnings
    #[serde(default)]
    pub confirm: bool,
    /// Validate and describe, change nothing
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Deserialize)]
pub struct UpdateAllowRequest {
    /// Replace the whole list
    pub set: Option<Vec<String>>,
    #[serde(default)]
    pub add: Vec<String>,
    #[serde(default)]
    pub remove: Vec<String>,
    /// Some(true) = open to every address; Some(false) = back to the list
    pub public: Option<bool>,
    #[serde(default)]
    pub confirm: bool,
}

// ============= RESPONSE SHAPE =============

fn status_explanation(e: &ExposureDb) -> &'static str {
    match e.status.as_str() {
        "pending" => "Being opened.",
        "active" => "Open.",
        "disabled" => "Closed while the container is not running. Opens again, on the same address, when it starts.",
        "error" => "The last attempt to configure the edge failed; it is retried automatically. See last_error.",
        "removing" => "Being closed.",
        _ => "Unknown state.",
    }
}

fn exposure_json(cfg: &ExposeConfig, e: &ExposureDb) -> serde_json::Value {
    let (host, port) = public_address(cfg, e);
    serde_json::json!({
        "id": e.id,
        "container": e.container_name,
        "target_port": e.target_port,
        "mode": e.mode,
        "host": host,
        "port": port,
        "address": format!("{}:{}", host, port),
        "tls": if e.mode == "sni" {
            "passthrough: the connection must start with a TLS ClientHello carrying this hostname (SNI); your container holds the certificate"
        } else {
            "none added: bytes are forwarded as they are; use TLS in your service"
        },
        "public": e.is_public,
        "allow": e.allow_cidrs,
        "expires_at": e.expires_at.map(|t| t.to_rfc3339()),
        "status": e.status,
        "explanation": status_explanation(e),
        "last_error": e.last_error,
        "created_at": e.created_at.to_rfc3339(),
    })
}

fn err(msg: impl Into<String>) -> Json<serde_json::Value> {
    Json(serde_json::json!({ "error": msg.into() }))
}

fn not_enabled() -> Json<serde_json::Value> {
    err("Public ports are not enabled on this installation (needs INGRESS_ENABLED=true and the pfSense API)")
}

// ============= ROUTES =============

/// Open a public port for one container port.
#[post("/expose", data = "<request>")]
pub async fn create_exposure(
    request: Json<ExposeRequest>,
    user: AuthenticatedUser,
    cfg: &State<ExposeConfig>,
    backend: &State<Arc<dyn PublicPortBackend>>,
    pfsense: &State<Arc<dyn PfSenseClientTrait>>,
    dns: &State<Arc<dyn DnsVerifierTrait>>,
    pool: &State<sqlx::PgPool>,
) -> Json<serde_json::Value> {
    if !cfg.enabled {
        return not_enabled();
    }
    let req = request.into_inner();
    let user_id = user.0.id.clone();

    if req.port == 0 {
        return err("port must be 1-65535");
    }

    // 1. Who may connect. No allowlist never means "everyone".
    if req.public && !req.allow.is_empty() {
        return err("Give either an allowlist or --public, not both");
    }
    if req.public && !cfg.allow_public {
        return err("Opening a port to every address (--public) is not enabled on this installation. Use --allow.");
    }
    let allow = if req.public {
        Vec::new()
    } else {
        match normalize_allowlist(&req.allow, Family::V4) {
            Ok(a) => a,
            Err(e) => return err(e.to_string()),
        }
    };

    // 2. Expiry
    let expires_at = match req.ttl_seconds {
        Some(s) => {
            if let Err(e) = ttl_bounds_ok(s) {
                return err(e);
            }
            Some(chrono::Utc::now() + chrono::Duration::seconds(s))
        }
        None => None,
    };

    // 3. The container: must be the caller's own. Its address comes from the
    //    database, never from the request.
    let target = match storage::get_expose_target(pool.inner(), &req.container, &user_id).await {
        Ok(Some(t)) => t,
        Ok(None) => return err("Container not found or access denied"),
        Err(e) => return err(format!("Database error: {}", e)),
    };
    let Some(target_ip) = target.internal_ip.clone() else {
        return err("The container has no address yet. Try again when it is running.");
    };
    if target_ip.contains(':') {
        return err(
            "The container has no IPv4 address; use `nordkraft ipv6 open` for direct IPv6 access",
        );
    }

    // 4. One exposure per (container, port)
    match storage::get_exposure(
        pool.inner(),
        &user_id,
        &target.container_name,
        req.port as i32,
    )
    .await
    {
        Ok(Some(_)) => {
            return err(format!(
                "{}:{} is already exposed. Change who may connect with `nordkraft expose allow`, or close it with `nordkraft expose rm`.",
                target.container_name, req.port
            ))
        }
        Ok(None) => {}
        Err(e) => return err(format!("Database error: {}", e)),
    }

    // 5. Quota (plan). A plan that cannot be read never means "unlimited".
    let limit = match storage::max_public_ports(pool.inner(), &user_id).await {
        Ok(Some(n)) => n,
        Ok(None) => cfg.default_max_per_user,
        Err(e) => return err(format!("Quota check failed: {}", e)),
    };
    match storage::count_exposures_for_user(pool.inner(), &user_id).await {
        Ok(n) if n >= limit => {
            return err(format!(
                "Public port limit reached ({} of {}). Close one first (`nordkraft expose ls`).",
                n, limit
            ))
        }
        Ok(_) => {}
        Err(e) => return err(format!("Quota check failed: {}", e)),
    }

    // 6. SNI mode: which hostname, and is it the caller's to use?
    let sni = req.sni || req.hostname.is_some() || req.name.is_some();
    let hostname: Option<String> = if !sni {
        None
    } else if let Some(raw) = req.hostname.as_deref() {
        let host = match normalize_and_validate(raw, &cfg.base_domain) {
            Ok(h) => h,
            Err(e) => return err(e.to_string()),
        };
        // Proof of control: a TXT record whose value is bound to this
        // account, plus the name resolving to the platform's address.
        let token = hostname_token(&user_id, &host);
        let instructions = serde_json::json!({
            "txt_record_name": challenge_record_name(&host),
            "txt_record_value": challenge_record_value(&token),
            "a_record_name": host,
            "a_record_value": cfg.public_ip,
            "cname_alternative": format!("or a CNAME to {}", cfg.domain),
        });
        if req.dry_run {
            // fall through to the dry-run answer below, with the records
        } else {
            match dns.verify_domain(&host, &token, &cfg.public_ip).await {
                Ok(r) if r.passed() => {}
                Ok(r) => {
                    return Json(serde_json::json!({
                        "error": format!(
                            "'{}' is not verified yet: {}. Add both DNS records, wait for them to propagate, and run the command again.",
                            host, r.detail
                        ),
                        "dns_instructions": instructions,
                    }))
                }
                Err(e) => {
                    return Json(serde_json::json!({
                        "error": format!("DNS check could not run: {}", e),
                        "dns_instructions": instructions,
                    }))
                }
            }
        }
        Some(host)
    } else {
        let label = match req.name.as_deref() {
            Some(n) => match validate_label(n) {
                Ok(l) => l,
                Err(e) => return err(e),
            },
            None => format!(
                "{}-{}",
                sanitize_label(&target.container_name, 40),
                &uuid::Uuid::new_v4().simple().to_string()[..6]
            ),
        };
        Some(format!("{}.{}", label, cfg.domain))
    };
    if let Some(h) = &hostname {
        match storage::exposure_hostname_taken(pool.inner(), h).await {
            Ok(true) => return err(format!("'{}' is already in use on this platform", h)),
            Ok(false) => {}
            Err(e) => return err(format!("Database error: {}", e)),
        }
    }
    let mode = if hostname.is_some() { "sni" } else { "port" };

    // 7. Things the caller has to say yes to
    let warnings = confirmation_warnings(req.port, req.public, mode);
    if !warnings.is_empty() && !req.confirm && !req.dry_run {
        return Json(serde_json::json!({
            "error": "Confirmation required: read the warnings and repeat with confirm=true (CLI: answer the prompt, or pass -y)",
            "needs_confirmation": true,
            "warnings": warnings,
        }));
    }

    if req.dry_run {
        return Json(serde_json::json!({
            "dry_run": true,
            "container": target.container_name,
            "target_port": req.port,
            "mode": mode,
            "host": hostname.clone().unwrap_or_else(|| cfg.domain.clone()),
            "port": if mode == "sni" { serde_json::json!(cfg.sni_port) } else { serde_json::json!(format!("one of {}-{}", cfg.port_min, cfg.port_max)) },
            "public": req.public,
            "allow": allow,
            "expires_at": expires_at.map(|t| t.to_rfc3339()),
            "warnings": warnings,
            "needs_confirmation": !warnings.is_empty(),
            "dns_proof_for_own_hostname": req.hostname.as_deref().and_then(|raw| normalize_and_validate(raw, &cfg.base_domain).ok()).map(|h| serde_json::json!({
                "txt_record_name": challenge_record_name(&h),
                "txt_record_value": challenge_record_value(&hostname_token(&user_id, &h)),
            })),
        }));
    }

    // 8. Write the row first (it reserves the port / hostname), then the edge.
    let new = NewExposure {
        user_id: &user_id,
        container_name: &target.container_name,
        target_port: req.port as i32,
        hostname: hostname.as_deref(),
        allow_cidrs: &allow,
        is_public: req.public,
        expires_at,
        target_ip: &target_ip,
        created_from: &user.0.wireguard_ip,
        port_range: (cfg.port_min, cfg.port_max),
    };
    let mut row = None;
    let mut last_err = String::new();
    for _ in 0..3 {
        match storage::insert_exposure(pool.inner(), &new).await {
            Ok(r) => {
                row = Some(r);
                break;
            }
            Err(e) => last_err = e.to_string(),
        }
    }
    let Some(e) = row else {
        return err(if last_err.contains("exposures_mode_fields") {
            format!(
                "No free public port left in {}-{}",
                cfg.port_min, cfg.port_max
            )
        } else {
            format!("Could not reserve the exposure: {}", last_err)
        });
    };

    if target.status != "running" {
        // Reserved, but nothing is opened for a container that is not up.
        let _ = storage::set_exposure_status(pool.inner(), e.id, "disabled", None).await;
        let e = storage::get_exposure_by_id(pool.inner(), e.id)
            .await
            .ok()
            .flatten()
            .unwrap_or(e);
        return Json(serde_json::json!({
            "status": "reserved",
            "exposure": exposure_json(cfg, &e),
            "note": format!(
                "The container is {}; the port opens when it is running.",
                target.status
            ),
        }));
    }

    let spec = spec_for(&e, &target_ip, target.node_lan_ip.clone());
    if let Err(edge_err) = backend.ensure(&spec).await {
        warn!("{}: could not be opened: {}", object_name(e.id), edge_err);
        // Leave nothing half-open behind.
        let leftovers = teardown_edge(pool.inner(), backend.inner(), pfsense.inner(), &e).await;
        if leftovers.is_empty() {
            let _ = storage::delete_exposure(pool.inner(), e.id).await;
        } else {
            let _ = storage::set_exposure_status(
                pool.inner(),
                e.id,
                "removing",
                Some(&leftovers.join("; ")),
            )
            .await;
        }
        storage::record_expose_event(
            pool.inner(),
            &user_id,
            &target.container_name,
            &format!(
                "Opening a public port for {}:{} failed: {}",
                target.container_name, req.port, edge_err
            ),
            false,
        )
        .await;
        return err(format!(
            "The port could not be opened ({}). Nothing was left open.",
            edge_err
        ));
    }
    let _ = storage::set_exposure_status(pool.inner(), e.id, "active", None).await;
    let e = storage::get_exposure_by_id(pool.inner(), e.id)
        .await
        .ok()
        .flatten()
        .unwrap_or(e);

    let (host, port) = public_address(cfg, &e);
    info!(
        "🔌 Exposed {}:{} as {}:{} ({}, user {}, from {})",
        e.container_name,
        e.target_port,
        host,
        port,
        if e.is_public {
            "PUBLIC".to_string()
        } else {
            format!("allow {}", e.allow_cidrs.join(","))
        },
        user_id,
        user.0.wireguard_ip
    );
    storage::record_expose_event(
        pool.inner(),
        &user_id,
        &e.container_name,
        &format!(
            "Public port opened: {}:{} → {}:{} ({})",
            host,
            port,
            e.container_name,
            e.target_port,
            if e.is_public {
                "open to every address".to_string()
            } else {
                format!("allowed: {}", e.allow_cidrs.join(", "))
            }
        ),
        true,
    )
    .await;

    Json(serde_json::json!({
        "status": "exposed",
        "exposure": exposure_json(cfg, &e),
        "simulated": cfg.simulated,
        "warnings": warnings,
        "notes": [
            "Your container sees the connection coming from the platform's edge, not from the client's address.",
            "A stopped container's port is closed; it opens again on the same address when the container starts.",
        ],
    }))
}

async fn list_json(
    cfg: &ExposeConfig,
    pool: &sqlx::PgPool,
    user_id: &str,
    rows: Vec<ExposureDb>,
) -> Json<serde_json::Value> {
    let limit = storage::max_public_ports(pool, user_id)
        .await
        .ok()
        .flatten()
        .unwrap_or(cfg.default_max_per_user);
    let used = storage::count_exposures_for_user(pool, user_id)
        .await
        .unwrap_or(rows.len() as i64);
    let list: Vec<serde_json::Value> = rows.iter().map(|e| exposure_json(cfg, e)).collect();
    Json(serde_json::json!({
        "exposures": list,
        "count": list.len(),
        "used": used,
        "limit": limit,
        "domain": cfg.domain,
        "sni_port": cfg.sni_port,
    }))
}

/// All of the caller's exposures.
#[get("/expose")]
pub async fn list_exposures(
    user: AuthenticatedUser,
    cfg: &State<ExposeConfig>,
    pool: &State<sqlx::PgPool>,
) -> Json<serde_json::Value> {
    match storage::list_exposures_for_user(pool.inner(), &user.0.id).await {
        Ok(rows) => list_json(cfg, pool.inner(), &user.0.id, rows).await,
        Err(e) => err(format!("Database error: {}", e)),
    }
}

/// One container's exposures.
#[get("/expose/<container>")]
pub async fn container_exposures(
    container: String,
    user: AuthenticatedUser,
    cfg: &State<ExposeConfig>,
    pool: &State<sqlx::PgPool>,
) -> Json<serde_json::Value> {
    let name = resolve_name(pool.inner(), &container, &user.0.id).await;
    match storage::list_exposures_for_container(pool.inner(), &user.0.id, &name).await {
        Ok(rows) => list_json(cfg, pool.inner(), &user.0.id, rows).await,
        Err(e) => err(format!("Database error: {}", e)),
    }
}

/// Exposures are keyed by container NAME. Accept an id too, and fall back to
/// the given text so an exposure of an already-removed container can still
/// be listed and closed.
async fn resolve_name(pool: &sqlx::PgPool, name_or_id: &str, user_id: &str) -> String {
    match storage::get_expose_target(pool, name_or_id, user_id).await {
        Ok(Some(t)) => t.container_name,
        _ => name_or_id.to_string(),
    }
}

/// Change who may connect.
#[patch("/expose/<container>/<port>", data = "<request>")]
pub async fn update_exposure(
    container: String,
    port: u16,
    request: Json<UpdateAllowRequest>,
    user: AuthenticatedUser,
    cfg: &State<ExposeConfig>,
    backend: &State<Arc<dyn PublicPortBackend>>,
    pool: &State<sqlx::PgPool>,
) -> Json<serde_json::Value> {
    if !cfg.enabled {
        return not_enabled();
    }
    let req = request.into_inner();
    let user_id = user.0.id.clone();
    let name = resolve_name(pool.inner(), &container, &user_id).await;

    let e = match storage::get_exposure(pool.inner(), &user_id, &name, port as i32).await {
        Ok(Some(e)) => e,
        Ok(None) => return err(format!("{}:{} is not exposed", name, port)),
        Err(e) => return err(format!("Database error: {}", e)),
    };
    if e.status == "removing" {
        return err("This exposure is being closed");
    }

    // Work out the new state.
    let to_public = req.public == Some(true);
    let listed_change = req.set.is_some() || !req.add.is_empty() || !req.remove.is_empty();
    if to_public && listed_change {
        return err("Give either allowlist changes or public=true, not both");
    }
    if !to_public && !listed_change && req.public.is_none() {
        return err("Nothing to change: give add, remove, set or public");
    }

    let (new_allow, new_public) = if to_public {
        if !cfg.allow_public {
            return err(
                "Opening a port to every address (--public) is not enabled on this installation",
            );
        }
        (Vec::new(), true)
    } else {
        let mut list: Vec<String> = match &req.set {
            Some(set) => set.clone(),
            None => e.allow_cidrs.clone(),
        };
        list.extend(req.add.iter().cloned());
        let mut normalized = if list.iter().all(|s| s.trim().is_empty()) {
            Vec::new()
        } else {
            match normalize_allowlist(&list, Family::V4) {
                Ok(a) => a,
                Err(e) => return err(e.to_string()),
            }
        };
        if !req.remove.is_empty() {
            let gone = match normalize_allowlist(&req.remove, Family::V4) {
                Ok(a) => a,
                Err(e) => return err(e.to_string()),
            };
            normalized.retain(|c| !gone.contains(c));
        }
        if normalized.is_empty() {
            return err(
                "That would leave no address allowed. Close the port with `nordkraft expose rm`, \
                 or open it to everyone with --public.",
            );
        }
        (normalized, false)
    };

    if new_public && !e.is_public {
        let warnings = confirmation_warnings(e.target_port as u16, true, &e.mode);
        if !req.confirm {
            return Json(serde_json::json!({
                "error": "Confirmation required: read the warnings and repeat with confirm=true (CLI: answer the prompt, or pass -y)",
                "needs_confirmation": true,
                "warnings": warnings,
            }));
        }
    }

    if new_public == e.is_public && new_allow == e.allow_cidrs {
        return Json(serde_json::json!({
            "status": "unchanged",
            "exposure": exposure_json(cfg, &e),
        }));
    }

    // Database first: if the edge step fails the row is marked 'error' and
    // the reconciler drives the edge to what the row says. The other order
    // could leave the edge wider than the record after a failed narrowing.
    if let Err(db) =
        storage::set_exposure_allowlist(pool.inner(), e.id, &new_allow, new_public).await
    {
        return err(format!("Database error: {}", db));
    }
    let updated = match storage::get_exposure_by_id(pool.inner(), e.id).await {
        Ok(Some(u)) => u,
        _ => return err("The exposure disappeared while it was being changed"),
    };

    let mut edge_error = None;
    if updated.status == "active" {
        if let Some(ip) = updated.target_ip.clone() {
            let spec = spec_for(&updated, &ip, None);
            if let Err(edge) = backend.set_allowlist(&spec).await {
                warn!("{}: allowlist not applied: {}", object_name(e.id), edge);
                let _ = storage::set_exposure_status(
                    pool.inner(),
                    e.id,
                    "error",
                    Some(&edge.to_string()),
                )
                .await;
                edge_error = Some(edge.to_string());
            }
        }
    }

    let summary = if new_public {
        "open to every address".to_string()
    } else {
        format!("allowed: {}", new_allow.join(", "))
    };
    info!(
        "🔌 {} allowlist changed by user {} from {}: {}",
        object_name(e.id),
        user_id,
        user.0.wireguard_ip,
        summary
    );
    storage::record_expose_event(
        pool.inner(),
        &user_id,
        &e.container_name,
        &format!(
            "Public port for {}:{} changed: {}",
            e.container_name, e.target_port, summary
        ),
        edge_error.is_none(),
    )
    .await;

    let current = storage::get_exposure_by_id(pool.inner(), e.id)
        .await
        .ok()
        .flatten()
        .unwrap_or(updated);
    match edge_error {
        None => Json(serde_json::json!({
            "status": "updated",
            "exposure": exposure_json(cfg, &current),
        })),
        Some(edge) => Json(serde_json::json!({
            "error": format!(
                "The change is recorded but could not be applied at the edge yet ({}). It is retried automatically within a minute; check `nordkraft expose show`.",
                edge
            ),
            "exposure": exposure_json(cfg, &current),
        })),
    }
}

/// Close one port (`?port=`), or every port of the container.
#[delete("/expose/<container>?<port>")]
pub async fn remove_exposure(
    container: String,
    port: Option<u16>,
    user: AuthenticatedUser,
    cfg: &State<ExposeConfig>,
    backend: &State<Arc<dyn PublicPortBackend>>,
    pfsense: &State<Arc<dyn PfSenseClientTrait>>,
    pool: &State<sqlx::PgPool>,
) -> Json<serde_json::Value> {
    if !cfg.enabled {
        return not_enabled();
    }
    let user_id = user.0.id.clone();
    let name = resolve_name(pool.inner(), &container, &user_id).await;

    let rows = match port {
        Some(p) => match storage::get_exposure(pool.inner(), &user_id, &name, p as i32).await {
            Ok(Some(e)) => vec![e],
            Ok(None) => return err(format!("{}:{} is not exposed", name, p)),
            Err(e) => return err(format!("Database error: {}", e)),
        },
        None => match storage::list_exposures_for_container(pool.inner(), &user_id, &name).await {
            Ok(rows) if rows.is_empty() => return err(format!("{} has no public ports", name)),
            Ok(rows) => rows,
            Err(e) => return err(format!("Database error: {}", e)),
        },
    };

    let mut closed = Vec::new();
    let mut pending = Vec::new();
    for e in rows {
        let (host, public_port) = public_address(cfg, &e);
        let address = format!("{}:{}", host, public_port);
        let warnings = teardown_edge(pool.inner(), backend.inner(), pfsense.inner(), &e).await;
        if warnings.is_empty() {
            if let Err(db) = storage::delete_exposure(pool.inner(), e.id).await {
                pending.push(serde_json::json!({ "address": address, "problem": db.to_string() }));
                continue;
            }
            storage::record_expose_event(
                pool.inner(),
                &user_id,
                &e.container_name,
                &format!(
                    "Public port closed: {} → {}:{}",
                    address, e.container_name, e.target_port
                ),
                true,
            )
            .await;
            info!("🔒 {} closed by user {}", object_name(e.id), user_id);
            closed.push(address);
        } else {
            // Keep the row so the port stays visible; the reconciler retries.
            let _ = storage::set_exposure_status(
                pool.inner(),
                e.id,
                "removing",
                Some(&warnings.join("; ")),
            )
            .await;
            pending.push(serde_json::json!({ "address": address, "problem": warnings }));
        }
    }

    if pending.is_empty() {
        Json(serde_json::json!({ "status": "closed", "closed": closed }))
    } else {
        Json(serde_json::json!({
            "error": "Not everything could be removed at the edge. It is retried automatically; `nordkraft expose ls` shows it as 'removing' until it is gone.",
            "closed": closed,
            "still_closing": pending,
        }))
    }
}
