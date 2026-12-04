// storage.rs
// Storage layer to persist any necessary data for container-api to function.

// TODO:  I need a abstraction layer here to make sure upper levels does not need to
// moving to another storage layer here.
// for now i will throw any functions data related to postgres here.

use crate::services::route_manager::StaticRouteManager;
use sqlx::{PgPool, Row};

/// Build IPv6 URL for a port
pub fn build_ipv6_url(ipv6_address: &str, port: u16) -> String {
    match port {
        80 => format!("http://[{}]/", ipv6_address),
        443 => format!("https://[{}]/", ipv6_address),
        _ => format!("[{}]:{}", ipv6_address, port),
    }
}

// ============= INGRESS DB CALLS =============

#[derive(Debug)]
pub struct ContainerDb {
    pub(crate) container_id: String,
    pub(crate) container_name: String,
    #[allow(dead_code)]
    node_id: String,
}

#[derive(Debug)]
pub struct IngressRouteDb {
    pub(crate) id: i32,
    pub(crate) container_id: String,
    pub(crate) subdomain: String,
    pub(crate) mode: String,
    pub(crate) target_ip: String,
    pub(crate) target_port: i32,
    pub(crate) public_port: Option<i32>,
    pub(crate) haproxy_backend_name: Option<String>,
    pub(crate) haproxy_frontend_name: Option<String>,
    pub(crate) haproxy_acl_name: Option<String>,
    #[allow(dead_code)]
    haproxy_server_name: Option<String>,
    pub(crate) pfsense_rule_id: Option<String>,
    pub(crate) pfsense_static_route_id: Option<String>,
    pub(crate) ip_version: String,
    pub(crate) firewall_open: bool,
    pub(crate) is_active: bool,
    pub(crate) created_at: String,
}

pub async fn is_subdomain_available(
    pool: &PgPool,
    subdomain: &str,
) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM ingress_routes WHERE subdomain = $1 AND is_active = true",
    )
    .bind(subdomain)
    .fetch_one(pool)
    .await?;

    Ok(count == 0)
}

pub async fn get_container_info(
    pool: &PgPool,
    container_id: &str,
    user_id: &str,
) -> Result<Option<ContainerDb>, Box<dyn std::error::Error + Send + Sync>> {
    let row = sqlx::query(
        "SELECT container_id, container_name, node_id FROM containers 
         WHERE container_id = $1 AND user_id = $2 AND status != 'deleted'",
    )
    .bind(container_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?;

    Ok(row.map(|r| ContainerDb {
        container_id: r.get("container_id"),
        container_name: r.get("container_name"),
        node_id: r.get("node_id"),
    }))
}

pub async fn get_container_ipv4(
    pool: &PgPool,
    container_id: &str,
    user_id: &str,
) -> Result<Option<String>, Box<dyn std::error::Error + Send + Sync>> {
    let ip: Option<String> = sqlx::query_scalar(
        "SELECT internal_ip FROM containers WHERE container_id = $1 AND user_id = $2",
    )
    .bind(container_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?
    .flatten();

    Ok(ip)
}

pub async fn get_container_node_info(
    pool: &PgPool,
    container_id: &str,
    user_id: &str,
) -> Result<Option<(String, String)>, Box<dyn std::error::Error + Send + Sync>> {
    let row = sqlx::query(
        r#"
        SELECT c.node_id, n.lan_ip
        FROM containers c
        JOIN nodes n ON c.node_id = n.node_id
        WHERE c.container_id = $1 AND c.user_id = $2
        "#,
    )
    .bind(container_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?;

    Ok(row.map(|r| (r.get("node_id"), r.get("lan_ip"))))
}

pub async fn get_ingress_by_container(
    pool: &PgPool,
    container_id: &str,
) -> Result<Option<IngressRouteDb>, Box<dyn std::error::Error + Send + Sync>> {
    let row = sqlx::query(
        r#"
        SELECT id, container_id, subdomain, mode, target_ip, target_port,
               public_port, haproxy_backend_name, haproxy_frontend_name,
               haproxy_acl_name, haproxy_server_name, pfsense_rule_id, 
               pfsense_static_route_id, ip_version, firewall_open, is_active,
               created_at::TEXT
        FROM ingress_routes
        WHERE container_id = $1
        "#,
    )
    .bind(container_id)
    .fetch_optional(pool)
    .await?;

    Ok(row.map(|r| IngressRouteDb {
        id: r.get("id"),
        container_id: r.get("container_id"),
        subdomain: r.get("subdomain"),
        mode: r.get("mode"),
        target_ip: r.get("target_ip"),
        target_port: r.get("target_port"),
        public_port: r.get("public_port"),
        haproxy_backend_name: r.get("haproxy_backend_name"),
        haproxy_frontend_name: r.get("haproxy_frontend_name"),
        haproxy_acl_name: r.get("haproxy_acl_name"),
        haproxy_server_name: r.get("haproxy_server_name"),
        pfsense_rule_id: r.get("pfsense_rule_id"),
        pfsense_static_route_id: r.get("pfsense_static_route_id"),
        ip_version: r.get("ip_version"),
        firewall_open: r.get("firewall_open"),
        is_active: r.get("is_active"),
        created_at: r.get("created_at"),
    }))
}

pub async fn get_ingress_by_container_with_owner(
    pool: &PgPool,
    container_id: &str,
    user_id: &str,
) -> Result<Option<IngressRouteDb>, Box<dyn std::error::Error + Send + Sync>> {
    let row = sqlx::query(
        r#"
        SELECT id, container_id, subdomain, mode, target_ip, target_port,
               public_port, haproxy_backend_name, haproxy_frontend_name,
               haproxy_acl_name, haproxy_server_name, pfsense_rule_id, 
               pfsense_static_route_id, ip_version, firewall_open, is_active,
               created_at::TEXT
        FROM ingress_routes
        WHERE container_id = $1 AND user_id = $2
        "#,
    )
    .bind(container_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?;

    Ok(row.map(|r| IngressRouteDb {
        id: r.get("id"),
        container_id: r.get("container_id"),
        subdomain: r.get("subdomain"),
        mode: r.get("mode"),
        target_ip: r.get("target_ip"),
        target_port: r.get("target_port"),
        public_port: r.get("public_port"),
        haproxy_backend_name: r.get("haproxy_backend_name"),
        haproxy_frontend_name: r.get("haproxy_frontend_name"),
        haproxy_acl_name: r.get("haproxy_acl_name"),
        haproxy_server_name: r.get("haproxy_server_name"),
        pfsense_rule_id: r.get("pfsense_rule_id"),
        pfsense_static_route_id: r.get("pfsense_static_route_id"),
        ip_version: r.get("ip_version"),
        firewall_open: r.get("firewall_open"),
        is_active: r.get("is_active"),
        created_at: r.get("created_at"),
    }))
}

pub async fn get_user_ingress_routes(
    pool: &PgPool,
    user_id: &str,
) -> Result<Vec<IngressRouteDb>, Box<dyn std::error::Error + Send + Sync>> {
    let rows = sqlx::query(
        r#"
        SELECT id, container_id, subdomain, mode, target_ip, target_port,
               public_port, haproxy_backend_name, haproxy_frontend_name,
               haproxy_acl_name, haproxy_server_name, pfsense_rule_id,
               pfsense_static_route_id, ip_version, firewall_open, is_active,
               created_at::TEXT
        FROM ingress_routes
        WHERE user_id = $1 AND is_active = true
        ORDER BY created_at DESC
        "#,
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|r| IngressRouteDb {
            id: r.get("id"),
            container_id: r.get("container_id"),
            subdomain: r.get("subdomain"),
            mode: r.get("mode"),
            target_ip: r.get("target_ip"),
            target_port: r.get("target_port"),
            public_port: r.get("public_port"),
            haproxy_backend_name: r.get("haproxy_backend_name"),
            haproxy_frontend_name: r.get("haproxy_frontend_name"),
            haproxy_acl_name: r.get("haproxy_acl_name"),
            haproxy_server_name: r.get("haproxy_server_name"),
            pfsense_rule_id: r.get("pfsense_rule_id"),
            pfsense_static_route_id: r.get("pfsense_static_route_id"),
            ip_version: r.get("ip_version"),
            firewall_open: r.get("firewall_open"),
            is_active: r.get("is_active"),
            created_at: r.get("created_at"),
        })
        .collect())
}

#[allow(clippy::too_many_arguments)]
pub async fn insert_ingress_route(
    pool: &PgPool,
    user_id: &str,
    container_id: &str,
    subdomain: &str,
    full_domain: &str,
    mode: &str,
    target_ip: &str,
    target_port: i32,
    public_port: Option<i32>,
    haproxy_backend_name: Option<&str>,
    haproxy_frontend_name: Option<&str>,
    haproxy_acl_name: Option<&str>,
    haproxy_server_name: Option<&str>,
    pfsense_rule_id: Option<&str>,
    firewall_open: bool,
    pfsense_static_route_id: Option<&str>,
    ip_version: &str,
) -> Result<i32, Box<dyn std::error::Error + Send + Sync>> {
    let id: i32 = sqlx::query_scalar(
        r#"
        INSERT INTO ingress_routes (
            user_id, container_id, subdomain, full_domain, mode,
            target_ip, target_port, public_port,
            haproxy_backend_name, haproxy_frontend_name, haproxy_acl_name, haproxy_server_name,
            pfsense_rule_id, firewall_open, pfsense_static_route_id, ip_version, is_active
        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, true)
        RETURNING id
        "#,
    )
    .bind(user_id)
    .bind(container_id)
    .bind(subdomain)
    .bind(full_domain)
    .bind(mode)
    .bind(target_ip)
    .bind(target_port)
    .bind(public_port)
    .bind(haproxy_backend_name)
    .bind(haproxy_frontend_name)
    .bind(haproxy_acl_name)
    .bind(haproxy_server_name)
    .bind(pfsense_rule_id)
    .bind(firewall_open)
    .bind(pfsense_static_route_id)
    .bind(ip_version)
    .fetch_one(pool)
    .await?;

    Ok(id)
}

pub async fn delete_ingress_route(
    pool: &PgPool,
    id: i32,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    sqlx::query("DELETE FROM ingress_routes WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn release_tcp_port(
    pool: &PgPool,
    port: i32,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    // Directly: the SQL function release_ingress_port() still points at a
    // table that no longer exists.
    sqlx::query(
        "UPDATE ingress_port_pool SET is_allocated = false, allocated_at = NULL WHERE port = $1",
    )
    .bind(port)
    .execute(pool)
    .await?;
    Ok(())
}

// ============= CUSTOM DOMAINS (BYO domain) =============

/// One row per verified customer hostname. Mirrors the custom_domains table
/// (see setup/migration_custom_domains.sql). Driven by the domain_reconciler.
#[derive(Debug, Clone)]
pub struct CustomDomainDb {
    pub id: i32,
    pub user_id: String,
    pub container_id: String,
    pub domain: String,
    pub target_port: i32,
    pub status: String,
    pub verification_token: String,
    pub dns_check_successes: i32,
    pub verified_at: Option<chrono::DateTime<chrono::Utc>>,
    pub degraded_since: Option<chrono::DateTime<chrono::Utc>>,
    pub cert_refid: Option<String>,
    pub cert_expires_at: Option<chrono::DateTime<chrono::Utc>>,
    pub haproxy_backend_name: Option<String>,
    pub haproxy_acl_name: Option<String>,
    #[allow(dead_code)] // stored for operability/debugging; not read in code paths
    pub haproxy_server_name: Option<String>,
    pub static_route_created: bool,
    pub target_ip: Option<String>,
    pub last_checked_at: Option<chrono::DateTime<chrono::Utc>>,
    pub last_error: Option<String>,
    pub retry_count: i32,
    #[allow(dead_code)] // enforced in SQL (get_custom_domains_needing_work)
    pub next_retry_at: Option<chrono::DateTime<chrono::Utc>>,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

const CUSTOM_DOMAIN_COLUMNS: &str = r#"
    id, user_id, container_id, domain, target_port, status,
    verification_token, dns_check_successes, verified_at, degraded_since,
    cert_refid, cert_expires_at,
    haproxy_backend_name, haproxy_acl_name, haproxy_server_name,
    static_route_created, target_ip,
    last_checked_at, last_error, retry_count, next_retry_at, created_at
"#;

fn map_custom_domain(r: sqlx::postgres::PgRow) -> CustomDomainDb {
    CustomDomainDb {
        id: r.get("id"),
        user_id: r.get("user_id"),
        container_id: r.get("container_id"),
        domain: r.get("domain"),
        target_port: r.get("target_port"),
        status: r.get("status"),
        verification_token: r.get("verification_token"),
        dns_check_successes: r.get("dns_check_successes"),
        verified_at: r.get("verified_at"),
        degraded_since: r.get("degraded_since"),
        cert_refid: r.get("cert_refid"),
        cert_expires_at: r.get("cert_expires_at"),
        haproxy_backend_name: r.get("haproxy_backend_name"),
        haproxy_acl_name: r.get("haproxy_acl_name"),
        haproxy_server_name: r.get("haproxy_server_name"),
        static_route_created: r.get("static_route_created"),
        target_ip: r.get("target_ip"),
        last_checked_at: r.get("last_checked_at"),
        last_error: r.get("last_error"),
        retry_count: r.get("retry_count"),
        next_retry_at: r.get("next_retry_at"),
        created_at: r.get("created_at"),
    }
}

/// Insert a new custom domain in pending_dns. The UNIQUE(domain) constraint
/// is the hard isolation guarantee — a hostname can only ever belong to one
/// row, hence one user. A constraint violation surfaces as Err.
pub async fn insert_custom_domain(
    pool: &PgPool,
    user_id: &str,
    container_id: &str,
    domain: &str,
    target_port: i32,
    verification_token: &str,
) -> Result<i32, Box<dyn std::error::Error + Send + Sync>> {
    let id: i32 = sqlx::query_scalar(
        r#"
        INSERT INTO custom_domains (user_id, container_id, domain, target_port, verification_token, status)
        VALUES ($1, $2, $3, $4, $5, 'pending_dns')
        RETURNING id
        "#,
    )
    .bind(user_id)
    .bind(container_id)
    .bind(domain)
    .bind(target_port)
    .bind(verification_token)
    .fetch_one(pool)
    .await?;

    Ok(id)
}

pub async fn get_custom_domain_with_owner(
    pool: &PgPool,
    domain: &str,
    user_id: &str,
) -> Result<Option<CustomDomainDb>, Box<dyn std::error::Error + Send + Sync>> {
    let query = format!(
        "SELECT {} FROM custom_domains WHERE domain = $1 AND user_id = $2",
        CUSTOM_DOMAIN_COLUMNS
    );
    let row = sqlx::query(&query)
        .bind(domain)
        .bind(user_id)
        .fetch_optional(pool)
        .await?;

    Ok(row.map(map_custom_domain))
}

pub async fn custom_domain_exists(
    pool: &PgPool,
    domain: &str,
) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM custom_domains WHERE domain = $1")
        .bind(domain)
        .fetch_one(pool)
        .await?;
    Ok(count > 0)
}

pub async fn count_custom_domains_for_user(
    pool: &PgPool,
    user_id: &str,
) -> Result<i64, Box<dyn std::error::Error + Send + Sync>> {
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM custom_domains WHERE user_id = $1")
        .bind(user_id)
        .fetch_one(pool)
        .await?;
    Ok(count)
}

pub async fn list_custom_domains_for_user(
    pool: &PgPool,
    user_id: &str,
) -> Result<Vec<CustomDomainDb>, Box<dyn std::error::Error + Send + Sync>> {
    let query = format!(
        "SELECT {} FROM custom_domains WHERE user_id = $1 ORDER BY created_at DESC",
        CUSTOM_DOMAIN_COLUMNS
    );
    let rows = sqlx::query(&query).bind(user_id).fetch_all(pool).await?;
    Ok(rows.into_iter().map(map_custom_domain).collect())
}

/// Domains the reconciler should look at this pass:
/// - anything not disabled whose retry backoff has elapsed, AND
/// - either not yet active, or active/degraded and due for a periodic re-check.
pub async fn get_custom_domains_needing_work(
    pool: &PgPool,
    active_recheck_seconds: i64,
) -> Result<Vec<CustomDomainDb>, Box<dyn std::error::Error + Send + Sync>> {
    let query = format!(
        r#"
        SELECT {} FROM custom_domains
        WHERE status != 'disabled'
          AND (next_retry_at IS NULL OR next_retry_at <= NOW())
          AND (
            status NOT IN ('active')
            OR last_checked_at IS NULL
            OR last_checked_at < NOW() - ($1 * INTERVAL '1 second')
          )
        ORDER BY id
        LIMIT 20
        "#,
        CUSTOM_DOMAIN_COLUMNS
    );
    let rows = sqlx::query(&query)
        .bind(active_recheck_seconds)
        .fetch_all(pool)
        .await?;
    Ok(rows.into_iter().map(map_custom_domain).collect())
}

pub async fn update_custom_domain_status(
    pool: &PgPool,
    id: i32,
    status: &str,
    last_error: Option<&str>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    sqlx::query(
        "UPDATE custom_domains SET status = $2, last_error = $3, last_checked_at = NOW() WHERE id = $1",
    )
    .bind(id)
    .bind(status)
    .bind(last_error)
    .execute(pool)
    .await?;
    Ok(())
}

/// Record a DNS check outcome. On the 2nd consecutive success the caller
/// advances the status; on failure the counter resets to zero.
pub async fn update_custom_domain_dns_progress(
    pool: &PgPool,
    id: i32,
    successes: i32,
    verified: bool,
    detail: &str,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    if verified {
        sqlx::query(
            r#"UPDATE custom_domains
               SET dns_check_successes = $2, status = 'dns_verified', verified_at = NOW(),
                   last_error = NULL, last_checked_at = NOW(), retry_count = 0, next_retry_at = NULL
               WHERE id = $1"#,
        )
        .bind(id)
        .bind(successes)
        .execute(pool)
        .await?;
    } else {
        sqlx::query(
            r#"UPDATE custom_domains
               SET dns_check_successes = $2, last_error = $3, last_checked_at = NOW()
               WHERE id = $1"#,
        )
        .bind(id)
        .bind(successes)
        .bind(detail)
        .execute(pool)
        .await?;
    }
    Ok(())
}

/// Push the next retry out with exponential backoff and record the error.
pub async fn schedule_custom_domain_retry(
    pool: &PgPool,
    id: i32,
    retry_count: i32,
    backoff_seconds: i64,
    last_error: &str,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    sqlx::query(
        r#"UPDATE custom_domains
           SET retry_count = $2, next_retry_at = NOW() + ($3 * INTERVAL '1 second'),
               last_error = $4, last_checked_at = NOW()
           WHERE id = $1"#,
    )
    .bind(id)
    .bind(retry_count)
    .bind(backoff_seconds)
    .bind(last_error)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn set_custom_domain_cert(
    pool: &PgPool,
    id: i32,
    cert_refid: &str,
    expires_at: chrono::DateTime<chrono::Utc>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    sqlx::query(
        r#"UPDATE custom_domains
           SET cert_refid = $2, cert_expires_at = $3, status = 'cert_ready',
               last_error = NULL, last_checked_at = NOW(), retry_count = 0, next_retry_at = NULL
           WHERE id = $1"#,
    )
    .bind(id)
    .bind(cert_refid)
    .bind(expires_at)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn set_custom_domain_routing(
    pool: &PgPool,
    id: i32,
    backend_name: &str,
    acl_name: &str,
    server_name: &str,
    target_ip: &str,
    static_route_created: bool,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    sqlx::query(
        r#"UPDATE custom_domains
           SET haproxy_backend_name = $2, haproxy_acl_name = $3, haproxy_server_name = $4,
               target_ip = $5, static_route_created = $6, last_checked_at = NOW()
           WHERE id = $1"#,
    )
    .bind(id)
    .bind(backend_name)
    .bind(acl_name)
    .bind(server_name)
    .bind(target_ip)
    .bind(static_route_created)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn mark_custom_domain_active(
    pool: &PgPool,
    id: i32,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    sqlx::query(
        r#"UPDATE custom_domains
           SET status = 'active', degraded_since = NULL, last_error = NULL,
               retry_count = 0, next_retry_at = NULL, last_checked_at = NOW()
           WHERE id = $1"#,
    )
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn mark_custom_domain_degraded(
    pool: &PgPool,
    id: i32,
    reason: &str,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    sqlx::query(
        r#"UPDATE custom_domains
           SET status = 'degraded',
               degraded_since = COALESCE(degraded_since, NOW()),
               last_error = $2, last_checked_at = NOW()
           WHERE id = $1"#,
    )
    .bind(id)
    .bind(reason)
    .execute(pool)
    .await?;
    Ok(())
}

/// Is a container-IP static route still needed by anything OTHER than the
/// given custom-domain row? Static routes are per-container-IP and shared
/// between platform ingress and custom domains — only remove one when no
/// sibling still references the same IP.
pub async fn ip_still_routed(
    pool: &PgPool,
    target_ip: &str,
    exclude_custom_domain_id: i32,
) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    let custom: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM custom_domains
           WHERE target_ip = $1 AND id != $2 AND status NOT IN ('disabled')"#,
    )
    .bind(target_ip)
    .bind(exclude_custom_domain_id)
    .fetch_one(pool)
    .await?;

    let ingress: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM ingress_routes WHERE target_ip = $1 AND is_active = true",
    )
    .bind(target_ip)
    .fetch_one(pool)
    .await?;

    let exposed: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM exposures WHERE target_ip = $1")
        .bind(target_ip)
        .fetch_one(pool)
        .await?;

    Ok(custom + ingress + exposed > 0)
}

/// Same question asked from an exposure's teardown: is this container
/// address still referenced by ingress, a custom domain, or ANOTHER exposure?
pub async fn ip_still_routed_excluding_exposure(
    pool: &PgPool,
    target_ip: &str,
    exclude_exposure_id: i64,
) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    let n: i64 = sqlx::query_scalar(
        r#"SELECT
             (SELECT COUNT(*) FROM custom_domains
               WHERE target_ip = $1 AND status NOT IN ('disabled'))
           + (SELECT COUNT(*) FROM ingress_routes WHERE target_ip = $1 AND is_active = true)
           + (SELECT COUNT(*) FROM exposures WHERE target_ip = $1 AND id != $2)"#,
    )
    .bind(target_ip)
    .bind(exclude_exposure_id)
    .fetch_one(pool)
    .await?;
    Ok(n > 0)
}

pub async fn delete_custom_domain(
    pool: &PgPool,
    id: i32,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    sqlx::query("DELETE FROM custom_domains WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Allocate next available container IP from user's subnet
pub async fn allocate_container_ip(
    pool: &PgPool,
    user_id: &str,
    subnet: &str, // e.g. "172.21.1.0/24"
) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    let base = subnet.split('/').next().ok_or("Invalid subnet")?;
    let parts: Vec<&str> = base.split('.').collect();
    if parts.len() != 4 {
        return Err("Invalid subnet format".into());
    }
    let prefix = format!("{}.{}.{}.", parts[0], parts[1], parts[2]);

    // Get IPs in use by this user's non-deleted containers
    let used_ips: Vec<String> = sqlx::query_scalar(
        "SELECT internal_ip FROM containers 
         WHERE user_id = $1 AND status != 'deleted' AND internal_ip IS NOT NULL",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?;

    let used: std::collections::HashSet<u8> = used_ips
        .iter()
        .filter_map(|ip| ip.split('.').next_back()?.parse().ok())
        .collect();

    // .0 = network, .1 = gateway, .255 = broadcast
    for i in 2..255u8 {
        if !used.contains(&i) {
            return Ok(format!("{}{}", prefix, i));
        }
    }

    Err("No available IPs in subnet".into())
}

/// Get container IP by name (regardless of status)
pub async fn get_container_ip(
    pool: &sqlx::PgPool,
    container_name: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT internal_ip FROM containers WHERE container_name = $1")
        .bind(container_name)
        .fetch_optional(pool)
        .await
}

/// Mark container as deleted
pub async fn mark_container_deleted(
    pool: &sqlx::PgPool,
    container_name: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE containers SET status = 'deleted', updated_at = NOW() WHERE container_name = $1",
    )
    .bind(container_name)
    .execute(pool)
    .await?;
    Ok(())
}

/// Get user's container subnet for specific garage
pub async fn get_user_garage_subnet(
    pool: &PgPool,
    user_id: &str,
    garage_id: &str,
) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    let subnet = sqlx::query_scalar::<_, String>(
        "SELECT container_subnet FROM garage_container_allocations 
         WHERE user_id = $1 AND garage_id = $2",
    )
    .bind(user_id)
    .bind(garage_id)
    .fetch_optional(pool)
    .await?;

    subnet.ok_or_else(|| "No container subnet allocated for user in garage".into())
}

/// Select best hardware node in garage
/// Active nodes of a garage that match the hardware and architecture asked
/// for, least loaded first. The placement (services/placement.rs) walks them
/// and takes the first with room on its disks.
pub async fn candidate_nodes(
    pool: &PgPool,
    garage_id: &str,
    hardware_preference: &Option<String>,
    architecture: &Option<String>,
) -> Result<Vec<String>, Box<dyn std::error::Error + Send + Sync>> {
    let rows = sqlx::query_scalar::<_, String>(
        "SELECT node_id FROM nodes
         WHERE garage_id = $1 AND status = 'active'
           AND ($2::text IS NULL OR hardware_type = $2)
           AND ($3::text IS NULL OR architecture = $3)
         ORDER BY current_users ASC, node_id ASC",
    )
    .bind(garage_id)
    .bind(hardware_preference.as_deref())
    .bind(architecture.as_deref())
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Sum of the volume sizes promised to containers on a node, in MB. Quotas
/// make this the node's real commitment, whatever is written today.
pub async fn allocated_volume_mb(
    pool: &PgPool,
    node_id: &str,
) -> Result<u64, Box<dyn std::error::Error + Send + Sync>> {
    let sum: Option<i64> = sqlx::query_scalar(
        "SELECT COALESCE(SUM(volume_size_mb), 0)::int8 FROM containers
         WHERE node_id = $1 AND status <> 'deleted'",
    )
    .bind(node_id)
    .fetch_one(pool)
    .await?;
    Ok(u64::try_from(sum.unwrap_or(0)).unwrap_or(0))
}

/// Track container deployment in database
#[allow(clippy::too_many_arguments)]
pub async fn track_container_deployment(
    pool: &PgPool,
    container_id: &str,
    container_name: &str,
    user_id: &str,
    node_id: &str,
    image: &str,
    internal_ip: Option<&str>,
    cpu_limit: Option<f32>,
    memory_limit: Option<&str>,
    volume_size: Option<&str>,
    enable_persistence: bool,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let cpu = cpu_limit.unwrap_or(0.5) as f64;
    let mem_mb = parse_memory_spec_mb(memory_limit.unwrap_or("512m"));
    let vol_mb = if enable_persistence {
        parse_memory_spec_mb(volume_size.unwrap_or("1g"))
    } else {
        0
    };

    sqlx::query(
        "INSERT INTO containers 
         (container_id, container_name, user_id, node_id, image, internal_ip, status, cpu_limit, memory_limit_mb, volume_size_mb, created_at) 
         VALUES ($1, $2, $3, $4, $5, $6, 'deploying', $7, $8, $9, NOW())",
    )
    .bind(container_id)
    .bind(container_name)
    .bind(user_id)
    .bind(node_id)
    .bind(image)
    .bind(internal_ip)
    .bind(cpu)
    .bind(mem_mb)
    .bind(vol_mb)
    .execute(pool)
    .await?;
    Ok(())
}

/// After an upgrade: bring the `containers` row in line with the merged
/// config. The plan-quota check sums cpu_limit, memory_limit_mb and
/// volume_size_mb from this table, so a size change made through upgrade
/// has to land here too, not only in container_config.
pub async fn update_container_resources(
    pool: &PgPool,
    container_name: &str,
    user_id: &str,
    config: &ContainerConfig,
    status: Option<&str>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let vol_mb = if config.enable_persistence {
        parse_memory_spec_mb(&config.volume_size)
    } else {
        0
    };
    sqlx::query(
        "UPDATE containers
         SET image = $1, cpu_limit = $2, memory_limit_mb = $3, volume_size_mb = $4,
             status = COALESCE($5, status), updated_at = NOW()
         WHERE container_name = $6 AND user_id = $7",
    )
    .bind(&config.image)
    .bind(config.cpu_limit as f64)
    .bind(parse_memory_spec_mb(&config.memory_limit))
    .bind(vol_mb)
    .bind(status)
    .bind(container_name)
    .bind(user_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Allocated volume size (MB) per container name, for the containers of
/// one user that have a volume. The fallback for list/inspect when a node
/// cannot report size and usage itself.
pub async fn volume_sizes_by_name(
    pool: &PgPool,
    user_id: &str,
) -> Result<HashMap<String, i64>, Box<dyn std::error::Error + Send + Sync>> {
    let rows = sqlx::query(
        "SELECT container_name, volume_size_mb FROM containers
         WHERE user_id = $1 AND volume_size_mb > 0 AND status <> 'deleted'",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| (r.get("container_name"), r.get("volume_size_mb")))
        .collect())
}

/// Update container status (called when agent reports deployment result)
pub async fn update_container_status(
    pool: &PgPool,
    container_name: &str,
    status: &str,
    status_message: Option<&str>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    sqlx::query(
        "UPDATE containers SET status = $1, status_message = $2, updated_at = NOW() 
         WHERE container_name = $3 AND status != 'deleted'",
    )
    .bind(status)
    .bind(status_message)
    .bind(container_name)
    .execute(pool)
    .await?;
    info!("📋 Container {} status → {}", container_name, status);
    Ok(())
}

/// Get containers in deploying/failed state from DB.
/// These don't exist in nerdctl runtime — only in our database.
/// Used by list endpoint to show the full picture.
pub async fn get_non_running_containers(
    pool: &PgPool,
    user_id: &str,
) -> Result<Vec<crate::models::ContainerInfo>, Box<dyn std::error::Error + Send + Sync>> {
    let rows = sqlx::query(
        "SELECT container_name, image, status, status_message, internal_ip, created_at::TEXT
         FROM containers
         WHERE user_id = $1 AND status IN ('deploying', 'failed')
         ORDER BY created_at DESC",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?;

    let containers = rows
        .iter()
        .map(|row| {
            let status: String = row.get("status");
            let status_message: Option<String> = row.get("status_message");

            // Build a display status string that includes the reason for failed
            let display_status = if status == "failed" {
                if let Some(msg) = &status_message {
                    // Extract clean error — find the fatal/error line from nerdctl output
                    let clean = msg
                        .lines()
                        .rfind(|l| {
                            l.contains("level=fatal")
                                || l.contains("level=error")
                                || l.contains("FATA")
                        })
                        .map(|l| {
                            // Strip nerdctl log prefix: time="..." level=fatal msg="..."
                            if let Some(msg_start) = l.find("msg=\"") {
                                l[msg_start + 5..].trim_end_matches('"').to_string()
                            } else {
                                l.to_string()
                            }
                        })
                        .unwrap_or_else(|| {
                            // Fallback: first non-empty line, truncated
                            msg.lines()
                                .find(|l| !l.trim().is_empty())
                                .unwrap_or("Unknown error")
                                .chars()
                                .take(80)
                                .collect()
                        });
                    format!("failed: {}", clean)
                } else {
                    "failed".to_string()
                }
            } else {
                status
            };

            crate::models::ContainerInfo {
                container_id: row.get::<String, _>("container_name").clone(),
                name: row.get("container_name"),
                image: row.get("image"),
                status: display_status,
                pod_id: None,
                created_at: row
                    .get::<Option<String>, _>("created_at")
                    .unwrap_or_default(),
                ports: vec![],
                container_ip: row.get("internal_ip"),
                ipv6_address: None,
                ipv6_enabled: false,
                labels: Default::default(),
                volume: None,
            }
        })
        .collect();

    Ok(containers)
}

/// Find which node has a container
pub async fn find_container_node(
    pool: &PgPool,
    container_id_or_name: &str,
) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    let node_id = sqlx::query_scalar::<_, String>(
        "SELECT node_id FROM containers 
         WHERE (container_id = $1 OR container_name = $1) 
           AND status != 'deleted'
         ORDER BY created_at DESC
         LIMIT 1",
    )
    .bind(container_id_or_name)
    .fetch_optional(pool)
    .await?;

    node_id.ok_or_else(|| "Container not found in database".into())
}

/// Get node's network configuration
pub async fn get_node_network_info(
    pool: &PgPool,
    node_id: &str,
) -> Result<(String, String), Box<dyn std::error::Error + Send + Sync>> {
    let row = sqlx::query(
        "SELECT internal_ip, COALESCE(network_interface, 'eth0') as interface
         FROM nodes 
         WHERE node_id = $1",
    )
    .bind(node_id)
    .fetch_one(pool)
    .await?;

    Ok((
        row.get::<String, _>("internal_ip"),
        row.get::<String, _>("interface"),
    ))
}

// route managemenet

// ============= DATABASE INTEGRATION =============

/// Startup: Sync routes from database (crash recovery)
pub async fn sync_routes_on_startup(
    route_manager: &StaticRouteManager,
    db: &PgPool,
) -> Result<SyncReport, Box<dyn std::error::Error + Send + Sync>> {
    info!("🔄 Syncing routes from database...");

    // Get all running containers with their node routing info
    let db_routes = sqlx::query(
        "SELECT c.internal_ip, c.container_name, n.internal_ip AS node_ip, n.network_interface
         FROM containers c
         JOIN nodes n ON c.node_id = n.node_id
         WHERE c.status = 'running' AND c.internal_ip IS NOT NULL",
    )
    .fetch_all(db)
    .await?;

    // Collect expected IPs so we can clean stale routes after
    let mut expected_ips: std::collections::HashSet<String> = std::collections::HashSet::new();

    let mut success = 0;
    let mut skipped = 0;
    let mut failed = 0;

    for row in &db_routes {
        let container_ip: String = row.get("internal_ip");
        let container_name: String = row.get("container_name");
        let node_ip: String = row.get("node_ip");
        let interface: String = row.get("network_interface");

        expected_ips.insert(container_ip.clone());

        match route_manager.route_exists(&container_ip).await {
            Ok(true) => {
                debug!(
                    "Route already exists: {} ({})",
                    container_name, container_ip
                );
                skipped += 1;
            }
            Ok(false) => {
                match route_manager
                    .add_container_route(&container_ip, &node_ip, &interface)
                    .await
                {
                    Ok(_) => {
                        info!("✅ Synced route: {} -> {}", container_name, container_ip);
                        success += 1;
                    }
                    Err(e) => {
                        error!(
                            "❌ Failed to sync route {} ({}): {}",
                            container_name, container_ip, e
                        );
                        failed += 1;
                    }
                }
            }
            Err(e) => {
                warn!(
                    "❌ Failed to check route {} ({}): {}",
                    container_name, container_ip, e
                );
                failed += 1;
            }
        }
    }

    // Clean stale routes: any 172.21.x.x route not in our expected set
    let stale = cleanup_stale_routes(route_manager, &expected_ips).await;
    info!(
        "🔄 Route sync complete: {} added, {} skipped, {} failed, {} stale removed",
        success, skipped, failed, stale
    );

    Ok(SyncReport {
        added: success,
        skipped,
        failed,
        stale_removed: stale,
    })
}

#[derive(Debug, Clone)]
pub struct SyncReport {
    pub added: u32,
    pub skipped: u32,
    pub failed: u32,
    pub stale_removed: u32,
}

/// Remove OS routes that don't match any running container
async fn cleanup_stale_routes(
    route_manager: &StaticRouteManager,
    expected_ips: &std::collections::HashSet<String>,
) -> u32 {
    // Get current container routes from OS (172.21.x.x)
    let os_routes = match list_container_routes().await {
        Ok(routes) => routes,
        Err(e) => {
            warn!("Could not list OS routes for cleanup: {}", e);
            return 0;
        }
    };

    let mut removed = 0;
    for route_ip in os_routes {
        if !expected_ips.contains(&route_ip) {
            match route_manager.remove_container_route(&route_ip).await {
                Ok(_) => {
                    info!("🧹 Removed stale route: {}", route_ip);
                    removed += 1;
                }
                Err(e) => {
                    warn!("Failed to remove stale route {}: {}", route_ip, e);
                }
            }
        }
    }

    removed
}

/// List all container routes currently in the OS routing table
pub async fn list_container_routes() -> Result<Vec<String>, Box<dyn std::error::Error + Send + Sync>>
{
    let output = if cfg!(target_os = "macos") {
        tokio::process::Command::new("netstat")
            .args(["-rn", "-f", "inet"])
            .output()
            .await?
    } else {
        tokio::process::Command::new("ip")
            .args(["route", "show"])
            .output()
            .await?
    };

    if !output.status.success() {
        return Err(format!(
            "Failed to list routes: {}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut ips = Vec::new();

    for line in stdout.lines() {
        let first = line.split_whitespace().next().unwrap_or("");
        if first.starts_with("172.21.") {
            let ip = first.split('/').next().unwrap_or(first);
            ips.push(ip.to_string());
        }
    }

    Ok(ips)
}

// ============= PLAN QUOTA ENFORCEMENT =============

/// Parsed plan resource limits
#[derive(Debug, Clone)]
pub struct PlanLimits {
    pub plan_id: String,
    pub display_name: String,
    pub max_vcpus: f32,      // e.g. 2.0 from "2 vCPU"
    pub max_memory_mb: i64,  // e.g. 4096 from "4GB RAM"
    pub max_storage_mb: i64, // e.g. 102400 from "100GB SSD"
}

/// Current resource usage for a user across all active containers
#[derive(Debug, Clone)]
pub struct ResourceUsage {
    pub total_cpu: f32,
    pub total_memory_mb: i64,
    pub total_disk_mb: i64,
    pub container_count: i64,
}

/// Result of a quota check
#[derive(Debug)]
pub struct QuotaCheckResult {
    pub allowed: bool,
    pub reason: Option<String>,
    pub plan: PlanLimits,
    pub current_usage: ResourceUsage,
}

/// Parse plan column "2 vCPU" → 2.0
fn parse_cpu_limit(raw: &str) -> f32 {
    raw.split_whitespace()
        .next()
        .and_then(|s| s.parse::<f32>().ok())
        .unwrap_or(1.0)
}

/// Parse plan column "4GB RAM" → 4096 (MB)
fn parse_memory_limit_mb(raw: &str) -> i64 {
    let token = raw.split_whitespace().next().unwrap_or("512MB");
    if let Some(gb) = token.strip_suffix("GB") {
        gb.parse::<i64>().unwrap_or(1) * 1024
    } else if let Some(mb) = token.strip_suffix("MB") {
        mb.parse::<i64>().unwrap_or(512)
    } else {
        token.parse::<i64>().unwrap_or(512)
    }
}

/// Parse container memory spec "512m" / "1g" → MB
fn parse_memory_spec_mb(spec: &str) -> i64 {
    let spec = spec.trim().to_lowercase();
    if let Some(g) = spec.strip_suffix('g') {
        g.parse::<i64>().unwrap_or(1) * 1024
    } else if let Some(m) = spec.strip_suffix('m') {
        m.parse::<i64>().unwrap_or(512)
    } else {
        spec.parse::<i64>().unwrap_or(512)
    }
}

/// Parse plan storage column "100GB SSD" → 102400 (MB)
fn parse_storage_limit_mb(raw: &str) -> i64 {
    let token = raw.split_whitespace().next().unwrap_or("100GB");
    if let Some(tb) = token.strip_suffix("TB") {
        tb.parse::<i64>().unwrap_or(1) * 1024 * 1024
    } else if let Some(gb) = token.strip_suffix("GB") {
        gb.parse::<i64>().unwrap_or(100) * 1024
    } else if let Some(mb) = token.strip_suffix("MB") {
        mb.parse::<i64>().unwrap_or(1024)
    } else {
        token.parse::<i64>().unwrap_or(102400)
    }
}

/// Get the plan limits for a user
pub async fn get_user_plan_limits(
    pool: &PgPool,
    user_id: &str,
) -> Result<PlanLimits, Box<dyn std::error::Error + Send + Sync>> {
    let row = sqlx::query(
        r#"
        SELECT p.id, p.display_name, p.cpu, p.memory, p.storage
        FROM users u
        JOIN plans p ON u.plan_id = p.id
        WHERE u.id = $1 AND p.is_active = true
        "#,
    )
    .bind(user_id)
    .fetch_one(pool)
    .await
    .map_err(|e| format!("Failed to fetch plan for user {}: {}", user_id, e))?;

    let cpu_raw: String = row.get("cpu");
    let memory_raw: String = row.get("memory");
    let storage_raw: String = row.get("storage");

    Ok(PlanLimits {
        plan_id: row.get("id"),
        display_name: row.get("display_name"),
        max_vcpus: parse_cpu_limit(&cpu_raw),
        max_memory_mb: parse_memory_limit_mb(&memory_raw),
        max_storage_mb: parse_storage_limit_mb(&storage_raw),
    })
}

/// Get current total resource usage for a user (active containers only)
pub async fn get_user_resource_usage(
    pool: &PgPool,
    user_id: &str,
) -> Result<ResourceUsage, Box<dyn std::error::Error + Send + Sync>> {
    let row = sqlx::query(
        r#"
        SELECT
            COALESCE(SUM(cpu_limit), 0)::FLOAT8 as total_cpu,
            COALESCE(SUM(memory_limit_mb), 0)::BIGINT as total_memory_mb,
            COALESCE(SUM(volume_size_mb), 0)::BIGINT as total_disk_mb,
            COUNT(*)::BIGINT as container_count
        FROM containers
        WHERE user_id = $1 AND status != 'deleted'
        "#,
    )
    .bind(user_id)
    .fetch_one(pool)
    .await?;

    Ok(ResourceUsage {
        total_cpu: row.get::<f64, _>("total_cpu") as f32,
        total_memory_mb: row.get::<i64, _>("total_memory_mb"),
        total_disk_mb: row.get::<i64, _>("total_disk_mb"),
        container_count: row.get::<i64, _>("container_count"),
    })
}

/// Check if deploying a new container would exceed the user's plan limits.
pub async fn check_plan_quota(
    pool: &PgPool,
    user_id: &str,
    requested_cpu: f32,
    requested_memory: &str,
    requested_disk: &str,
    enable_persistence: bool,
) -> Result<QuotaCheckResult, Box<dyn std::error::Error + Send + Sync>> {
    let plan = get_user_plan_limits(pool, user_id).await?;
    let usage = get_user_resource_usage(pool, user_id).await?;

    let req_memory_mb = parse_memory_spec_mb(requested_memory);
    let req_disk_mb = if enable_persistence {
        parse_memory_spec_mb(requested_disk)
    } else {
        0
    };
    let new_total_cpu = usage.total_cpu + requested_cpu;
    let new_total_memory = usage.total_memory_mb + req_memory_mb;
    let new_total_disk = usage.total_disk_mb + req_disk_mb;

    // Each axis is checked only when something is asked for on it: an
    // upgrade that adds disk alone must not fail on memory already in use.
    if requested_cpu > 0.0 && new_total_cpu > plan.max_vcpus {
        return Ok(QuotaCheckResult {
            allowed: false,
            reason: Some(format!(
                "CPU limit exceeded: requesting {:.1} vCPU, current usage {:.1}/{:.1} vCPU (plan: {})",
                requested_cpu, usage.total_cpu, plan.max_vcpus, plan.display_name
            )),
            plan,
            current_usage: usage,
        });
    }

    if req_memory_mb > 0 && new_total_memory > plan.max_memory_mb {
        return Ok(QuotaCheckResult {
            allowed: false,
            reason: Some(format!(
                "Memory limit exceeded: requesting {}MB, current usage {}MB/{}MB (plan: {})",
                req_memory_mb, usage.total_memory_mb, plan.max_memory_mb, plan.display_name
            )),
            plan,
            current_usage: usage,
        });
    }

    if req_disk_mb > 0 && new_total_disk > plan.max_storage_mb {
        return Ok(QuotaCheckResult {
            allowed: false,
            reason: Some(format!(
                "Storage limit exceeded: requesting {}MB, current usage {}MB/{}MB (plan: {})",
                req_disk_mb, usage.total_disk_mb, plan.max_storage_mb, plan.display_name
            )),
            plan,
            current_usage: usage,
        });
    }

    Ok(QuotaCheckResult {
        allowed: true,
        reason: None,
        plan,
        current_usage: usage,
    })
}

// ============= CONTAINER CONFIG PERSISTENCE =============
// Stores the full deploy parameters so `nordkraft upgrade` can
// merge partial changes against the last-known config.
//
// Migration SQL (run once):
//
//   CREATE TABLE IF NOT EXISTS container_config (
//       container_name TEXT PRIMARY KEY,
//       user_id        TEXT NOT NULL,
//       config         JSONB NOT NULL,
//       revision       INTEGER NOT NULL DEFAULT 1,
//       created_at     TIMESTAMPTZ NOT NULL DEFAULT NOW(),
//       updated_at     TIMESTAMPTZ NOT NULL DEFAULT NOW()
//   );
//
//   CREATE INDEX idx_container_config_user ON container_config(user_id);

use crate::models::{ContainerConfig, PortSpec, SandboxSpec, UpgradeRequest};
use std::collections::HashMap;

/// Store the full deploy config after a successful deployment.
/// Called from deploy_container route — insert or update on conflict.
pub async fn store_container_config(
    pool: &PgPool,
    user_id: &str,
    config: &ContainerConfig,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let config_json = serde_json::to_value(config)?;

    sqlx::query(
        "INSERT INTO container_config (container_name, user_id, config, revision, created_at, updated_at)
         VALUES ($1, $2, $3, 1, NOW(), NOW())
         ON CONFLICT (container_name) DO UPDATE SET
           config = $3,
           revision = container_config.revision + 1,
           updated_at = NOW()",
    )
    .bind(&config.container_name)
    .bind(user_id)
    .bind(&config_json)
    .execute(pool)
    .await?;

    Ok(())
}

/// Load stored deploy config for a container.
/// Returns None if the container was deployed before config tracking existed.
pub async fn get_container_config(
    pool: &PgPool,
    container_name: &str,
    user_id: &str,
) -> Result<Option<ContainerConfig>, Box<dyn std::error::Error + Send + Sync>> {
    let row = sqlx::query(
        "SELECT config FROM container_config
         WHERE container_name = $1 AND user_id = $2",
    )
    .bind(container_name)
    .bind(user_id)
    .fetch_optional(pool)
    .await?;

    match row {
        Some(row) => {
            let config_json: serde_json::Value = row.get("config");
            let config: ContainerConfig = serde_json::from_value(config_json)?;
            Ok(Some(config))
        }
        None => Ok(None),
    }
}

/// Credentials for the tenant's own private registry at `host` ("ip:port").
///
/// Looks for a non-deleted container owned by `user_id` whose IP matches the host and
/// reads REGISTRY_USERNAME / REGISTRY_PASSWORD from its stored deploy config (set by
/// `nordkraft registry init`). Returns None for registries without credentials
/// (0.1.0-era registries), and never for containers owned by someone else.
pub async fn find_registry_auth(
    pool: &PgPool,
    user_id: &str,
    host: &str,
) -> Result<Option<crate::models::RegistryAuth>, Box<dyn std::error::Error + Send + Sync>> {
    let ip = host.rsplit_once(':').map(|(ip, _)| ip).unwrap_or(host);

    let container_name: Option<String> = sqlx::query_scalar(
        "SELECT container_name FROM containers
         WHERE user_id = $1 AND internal_ip = $2 AND status != 'deleted'
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(user_id)
    .bind(ip)
    .fetch_optional(pool)
    .await?;

    let Some(container_name) = container_name else {
        return Ok(None);
    };

    let Some(config) = get_container_config(pool, &container_name, user_id).await? else {
        return Ok(None);
    };

    match (
        config.env_vars.get("REGISTRY_USERNAME"),
        config.env_vars.get("REGISTRY_PASSWORD"),
    ) {
        (Some(username), Some(password)) if !username.is_empty() && !password.is_empty() => {
            Ok(Some(crate::models::RegistryAuth {
                host: host.to_string(),
                username: username.clone(),
                password: password.clone(),
            }))
        }
        _ => Ok(None),
    }
}

/// Get the current revision number for a container config.
pub async fn get_container_config_revision(
    pool: &PgPool,
    container_name: &str,
) -> Result<i32, Box<dyn std::error::Error + Send + Sync>> {
    let revision: Option<i32> =
        sqlx::query_scalar("SELECT revision FROM container_config WHERE container_name = $1")
            .bind(container_name)
            .fetch_optional(pool)
            .await?;

    Ok(revision.unwrap_or(0))
}

/// Merge an UpgradeRequest over an existing ContainerConfig.
/// Only fields present in the upgrade override the stored values.
pub fn merge_upgrade(base: &ContainerConfig, upgrade: &UpgradeRequest) -> ContainerConfig {
    ContainerConfig {
        container_name: base.container_name.clone(),
        image: upgrade.image.clone().unwrap_or_else(|| base.image.clone()),
        ports: upgrade.ports.clone().unwrap_or_else(|| base.ports.clone()),
        command: if upgrade.command.is_some() {
            upgrade.command.clone()
        } else {
            base.command.clone()
        },
        env_vars: upgrade
            .env_vars
            .clone()
            .unwrap_or_else(|| base.env_vars.clone()),
        cpu_limit: upgrade.cpu_limit.unwrap_or(base.cpu_limit),
        memory_limit: upgrade
            .memory_limit
            .clone()
            .unwrap_or_else(|| base.memory_limit.clone()),
        // Off → on is an upgrade like any other (the node carries the data
        // over); on → off is refused by the route, since the volume holds data.
        enable_persistence: upgrade
            .enable_persistence
            .unwrap_or(base.enable_persistence),
        volume_path: if upgrade.volume_path.is_some() {
            upgrade.volume_path.clone()
        } else {
            base.volume_path.clone()
        },
        volume_size: upgrade
            .volume_size
            .clone()
            .unwrap_or_else(|| base.volume_size.clone()),
        enable_ipv6: base.enable_ipv6, // never changes on upgrade
        lifecycle: upgrade
            .lifecycle
            .clone()
            .unwrap_or_else(|| base.lifecycle.clone()),
        labels: upgrade
            .labels
            .clone()
            .unwrap_or_else(|| base.labels.clone()),
    }
}

/// Build a ContainerConfig from deploy parameters (called after deploy).
#[allow(clippy::too_many_arguments)]
pub fn build_container_config(
    container_name: &str,
    image: &str,
    ports: &Option<Vec<PortSpec>>,
    command: &Option<Vec<String>>,
    env_vars: &Option<HashMap<String, String>>,
    cpu_limit: Option<f32>,
    memory_limit: &Option<String>,
    enable_persistence: bool,
    volume_path: &Option<String>,
    volume_size: &Option<String>,
    enable_ipv6: bool,
    sandbox: &SandboxSpec,
) -> ContainerConfig {
    ContainerConfig {
        container_name: container_name.to_string(),
        image: image.to_string(),
        ports: ports.clone().unwrap_or_default(),
        command: command.clone(),
        env_vars: env_vars.clone().unwrap_or_default(),
        cpu_limit: cpu_limit.unwrap_or(0.5),
        memory_limit: memory_limit.clone().unwrap_or_else(|| "512m".to_string()),
        enable_persistence,
        volume_path: volume_path.clone(),
        volume_size: volume_size.clone().unwrap_or_else(|| "1g".to_string()),
        enable_ipv6,
        lifecycle: sandbox.lifecycle.clone(),
        labels: sandbox.labels.clone(),
    }
}

// ============= ADMIN LOOKUPS =============

/// A user row by id, whatever its account status. Admin tooling only: the
/// request guards resolve users from their tunnel address, never from an id.
pub async fn get_user_by_id(
    pool: &PgPool,
    user_id: &str,
) -> Result<Option<crate::models::User>, Box<dyn std::error::Error + Send + Sync>> {
    let row = sqlx::query(
        "SELECT id, email, full_name, wireguard_public_key, wireguard_ip,
                plan_id, account_status, primary_garage_id, user_slot
         FROM users WHERE id = $1",
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|row| crate::models::User {
        id: row.get("id"),
        email: row.get("email"),
        full_name: row.get("full_name"),
        wireguard_public_key: row.get("wireguard_public_key"),
        wireguard_ip: row.get("wireguard_ip"),
        plan_id: row.get("plan_id"),
        account_status: row.get("account_status"),
        allowed_actions: vec![
            "deploy".to_string(),
            "list".to_string(),
            "stop".to_string(),
            "delete".to_string(),
        ],
        primary_garage_id: row.get("primary_garage_id"),
        user_slot: row.get("user_slot"),
    }))
}

/// The columns of a `containers` row an admin redeploy needs, whoever owns it.
#[derive(Debug, Clone)]
pub struct ContainerRow {
    pub container_name: String,
    pub user_id: String,
    pub image: String,
    pub status: String,
    pub node_id: String,
    pub internal_ip: Option<String>,
    pub cpu_limit: Option<f64>,
    pub memory_limit_mb: Option<i64>,
    pub exposed_ports: serde_json::Value,
}

pub async fn get_container_row(
    pool: &PgPool,
    container_name: &str,
) -> Result<Option<ContainerRow>, Box<dyn std::error::Error + Send + Sync>> {
    let row = sqlx::query(
        "SELECT container_name, user_id, image, status, node_id, internal_ip,
                cpu_limit::float8 AS cpu_limit, memory_limit_mb::int8 AS memory_limit_mb,
                exposed_ports
         FROM containers WHERE container_name = $1 AND status <> 'deleted'",
    )
    .bind(container_name)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|row| ContainerRow {
        container_name: row.get("container_name"),
        user_id: row.get("user_id"),
        image: row.get("image"),
        status: row.get("status"),
        node_id: row.get("node_id"),
        internal_ip: row.get("internal_ip"),
        cpu_limit: row.get("cpu_limit"),
        memory_limit_mb: row.get("memory_limit_mb"),
        exposed_ports: row
            .try_get::<serde_json::Value, _>("exposed_ports")
            .unwrap_or(serde_json::Value::Array(vec![])),
    }))
}

// ============= EXPOSURES (public TCP ports) =============

/// One public TCP port (or SNI hostname) of one container. Mirrors the
/// `exposures` table (setup/migration_expose.sql).
#[derive(Debug, Clone)]
pub struct ExposureDb {
    pub id: i64,
    pub user_id: String,
    pub container_name: String,
    pub target_port: i32,
    pub mode: String,
    pub public_port: Option<i32>,
    pub hostname: Option<String>,
    pub allow_cidrs: Vec<String>,
    pub is_public: bool,
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
    pub status: String,
    pub target_ip: Option<String>,
    pub last_error: Option<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

const EXPOSURE_COLUMNS: &str = r#"
    id, user_id, container_name, target_port, mode, public_port, hostname,
    allow_cidrs, is_public, expires_at, status, target_ip, last_error, created_at
"#;

fn map_exposure(r: sqlx::postgres::PgRow) -> ExposureDb {
    ExposureDb {
        id: r.get("id"),
        user_id: r.get("user_id"),
        container_name: r.get("container_name"),
        target_port: r.get("target_port"),
        mode: r.get("mode"),
        public_port: r.get("public_port"),
        hostname: r.get("hostname"),
        allow_cidrs: r.get("allow_cidrs"),
        is_public: r.get("is_public"),
        expires_at: r.get("expires_at"),
        status: r.get("status"),
        target_ip: r.get("target_ip"),
        last_error: r.get("last_error"),
        created_at: r.get("created_at"),
    }
}

/// What an exposure needs to know about the container it points at.
#[derive(Debug, Clone)]
pub struct ExposeTarget {
    pub container_name: String,
    pub internal_ip: Option<String>,
    pub status: String,
    pub node_lan_ip: Option<String>,
}

/// Resolve a container by name or id FOR THIS USER. The address always comes
/// from here — never from a request — so an exposure can only ever point at
/// the caller's own container.
pub async fn get_expose_target(
    pool: &PgPool,
    name_or_id: &str,
    user_id: &str,
) -> Result<Option<ExposeTarget>, Box<dyn std::error::Error + Send + Sync>> {
    let row = sqlx::query(
        r#"SELECT c.container_name, c.internal_ip, c.status, n.lan_ip
           FROM containers c
           LEFT JOIN nodes n ON n.node_id = c.node_id
           WHERE (c.container_name = $1 OR c.container_id = $1)
             AND c.user_id = $2 AND c.status != 'deleted'
           ORDER BY c.created_at DESC
           LIMIT 1"#,
    )
    .bind(name_or_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?;

    Ok(row.map(|r| ExposeTarget {
        container_name: r.get("container_name"),
        internal_ip: r.get("internal_ip"),
        status: r
            .get::<Option<String>, _>("status")
            .unwrap_or_else(|| "created".to_string()),
        node_lan_ip: r.get("lan_ip"),
    }))
}

/// Plan limit on exposures. None = the plan row could not be read.
pub async fn max_public_ports(
    pool: &PgPool,
    user_id: &str,
) -> Result<Option<i64>, Box<dyn std::error::Error + Send + Sync>> {
    let n: Option<i32> = sqlx::query_scalar(
        "SELECT p.max_public_ports FROM users u JOIN plans p ON p.id = u.plan_id WHERE u.id = $1",
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await?;
    Ok(n.map(i64::from))
}

pub async fn count_exposures_for_user(
    pool: &PgPool,
    user_id: &str,
) -> Result<i64, Box<dyn std::error::Error + Send + Sync>> {
    Ok(
        sqlx::query_scalar("SELECT COUNT(*) FROM exposures WHERE user_id = $1")
            .bind(user_id)
            .fetch_one(pool)
            .await?,
    )
}

pub async fn exposure_hostname_taken(
    pool: &PgPool,
    hostname: &str,
) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    // A hostname may not collide with another exposure, nor with a custom
    // (HTTPS) domain: one name, one owner, one purpose.
    let n: i64 = sqlx::query_scalar(
        r#"SELECT (SELECT COUNT(*) FROM exposures WHERE hostname = $1)
                + (SELECT COUNT(*) FROM custom_domains WHERE domain = $1)"#,
    )
    .bind(hostname)
    .fetch_one(pool)
    .await?;
    Ok(n > 0)
}

/// Everything needed to write one exposure row.
pub struct NewExposure<'a> {
    pub user_id: &'a str,
    pub container_name: &'a str,
    pub target_port: i32,
    /// Some = SNI mode with this hostname. None = port mode (a free public
    /// port is picked from `port_range`).
    pub hostname: Option<&'a str>,
    pub allow_cidrs: &'a [String],
    pub is_public: bool,
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
    pub target_ip: &'a str,
    pub created_from: &'a str,
    pub port_range: (i32, i32),
}

/// Insert in status 'pending'. Port mode picks a RANDOM free port in the
/// range: a port that was just released is then unlikely to be handed
/// straight to another tenant while old clients still try it. The UNIQUE
/// constraints are the real guarantee; a race surfaces as Err and the caller
/// retries.
pub async fn insert_exposure(
    pool: &PgPool,
    n: &NewExposure<'_>,
) -> Result<ExposureDb, Box<dyn std::error::Error + Send + Sync>> {
    let mode = if n.hostname.is_some() { "sni" } else { "port" };
    let sql = format!(
        r#"INSERT INTO exposures
             (user_id, container_name, target_port, mode, public_port, hostname,
              allow_cidrs, is_public, expires_at, target_ip, created_from, status)
           VALUES ($1, $2, $3, $4::text,
             CASE WHEN $4::text = 'port' THEN (
               SELECT p FROM generate_series($10::int, $11::int) AS p
               WHERE NOT EXISTS (SELECT 1 FROM exposures e WHERE e.public_port = p)
                 AND NOT EXISTS (SELECT 1 FROM ingress_routes r WHERE r.public_port = p)
               ORDER BY random() LIMIT 1) END,
             $5, $6, $7, $8, $9, $12, 'pending')
           RETURNING {}"#,
        EXPOSURE_COLUMNS
    );
    let row = sqlx::query(&sql)
        .bind(n.user_id)
        .bind(n.container_name)
        .bind(n.target_port)
        .bind(mode)
        .bind(n.hostname)
        .bind(n.allow_cidrs)
        .bind(n.is_public)
        .bind(n.expires_at)
        .bind(n.target_ip)
        .bind(n.port_range.0)
        .bind(n.port_range.1)
        .bind(n.created_from)
        .fetch_one(pool)
        .await?;
    Ok(map_exposure(row))
}

pub async fn get_exposure(
    pool: &PgPool,
    user_id: &str,
    container_name: &str,
    target_port: i32,
) -> Result<Option<ExposureDb>, Box<dyn std::error::Error + Send + Sync>> {
    let sql = format!(
        "SELECT {} FROM exposures WHERE user_id = $1 AND container_name = $2 AND target_port = $3",
        EXPOSURE_COLUMNS
    );
    Ok(sqlx::query(&sql)
        .bind(user_id)
        .bind(container_name)
        .bind(target_port)
        .fetch_optional(pool)
        .await?
        .map(map_exposure))
}

pub async fn get_exposure_by_id(
    pool: &PgPool,
    id: i64,
) -> Result<Option<ExposureDb>, Box<dyn std::error::Error + Send + Sync>> {
    let sql = format!("SELECT {} FROM exposures WHERE id = $1", EXPOSURE_COLUMNS);
    Ok(sqlx::query(&sql)
        .bind(id)
        .fetch_optional(pool)
        .await?
        .map(map_exposure))
}

pub async fn list_exposures_for_user(
    pool: &PgPool,
    user_id: &str,
) -> Result<Vec<ExposureDb>, Box<dyn std::error::Error + Send + Sync>> {
    let sql = format!(
        "SELECT {} FROM exposures WHERE user_id = $1 ORDER BY container_name, target_port",
        EXPOSURE_COLUMNS
    );
    Ok(sqlx::query(&sql)
        .bind(user_id)
        .fetch_all(pool)
        .await?
        .into_iter()
        .map(map_exposure)
        .collect())
}

pub async fn list_exposures_for_container(
    pool: &PgPool,
    user_id: &str,
    container_name: &str,
) -> Result<Vec<ExposureDb>, Box<dyn std::error::Error + Send + Sync>> {
    let sql = format!(
        "SELECT {} FROM exposures WHERE user_id = $1 AND container_name = $2 ORDER BY target_port",
        EXPOSURE_COLUMNS
    );
    Ok(sqlx::query(&sql)
        .bind(user_id)
        .bind(container_name)
        .fetch_all(pool)
        .await?
        .into_iter()
        .map(map_exposure)
        .collect())
}

/// Every exposure on the platform, for the reconciler.
pub async fn list_all_exposures(
    pool: &PgPool,
) -> Result<Vec<ExposureDb>, Box<dyn std::error::Error + Send + Sync>> {
    let sql = format!("SELECT {} FROM exposures ORDER BY id", EXPOSURE_COLUMNS);
    Ok(sqlx::query(&sql)
        .fetch_all(pool)
        .await?
        .into_iter()
        .map(map_exposure)
        .collect())
}

pub async fn set_exposure_status(
    pool: &PgPool,
    id: i64,
    status: &str,
    last_error: Option<&str>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    sqlx::query(
        "UPDATE exposures SET status = $2, last_error = $3, updated_at = NOW() WHERE id = $1",
    )
    .bind(id)
    .bind(status)
    .bind(last_error)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn set_exposure_target_ip(
    pool: &PgPool,
    id: i64,
    target_ip: &str,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    sqlx::query("UPDATE exposures SET target_ip = $2, updated_at = NOW() WHERE id = $1")
        .bind(id)
        .bind(target_ip)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn set_exposure_allowlist(
    pool: &PgPool,
    id: i64,
    allow_cidrs: &[String],
    is_public: bool,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    sqlx::query(
        "UPDATE exposures SET allow_cidrs = $2, is_public = $3, updated_at = NOW() WHERE id = $1",
    )
    .bind(id)
    .bind(allow_cidrs)
    .bind(is_public)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn delete_exposure(
    pool: &PgPool,
    id: i64,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    sqlx::query("DELETE FROM exposures WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Audit trail for exposures, in the same stream `nordkraft events` reads.
pub async fn record_expose_event(
    pool: &PgPool,
    user_id: &str,
    container_name: &str,
    message: &str,
    success: bool,
) {
    if let Err(e) = sqlx::query(
        "INSERT INTO deploy_events (user_id, container_name, node_id, phase, message, success)
         VALUES ($1, $2, 'controller', 'expose', $3, $4)",
    )
    .bind(user_id)
    .bind(container_name)
    .bind(message)
    .bind(success)
    .execute(pool)
    .await
    {
        tracing::warn!("could not record expose event: {}", e);
    }
}
